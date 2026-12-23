// SPDX-License-Identifier: GPL-3.0-or-later
//! x64 entry detours.
//!
//! A hook replaces the first instructions of a title function with
//! `jmp rel32` to a thunk next to the image. The thunk
//! 1. saves rax, rcx, rdx, r8-r11 and xmm0-5 into a [`Regs`] block,
//! 2. calls the Rust callback with a pointer to it (the callback may change
//!    the argument registers),
//! 3. restores every register, runs the stolen prologue instructions and
//!    jumps back behind them.
//!
//! The thunk never changes the return address or the stack layout seen by
//! the original function, so the hook does not depend on the function's
//! signature. Its prologue is described by registered unwind data
//! (`RtlAddFunctionTable`): stack walks and SEH dispatch from inside a
//! callback reach the title's caller correctly.
//!
//! Safety rules: only the exact, verified prologue is stolen, and only if it
//! consists of position-independent instructions known to the decoder;
//! foreign patches (`jmp`, `call`, `int3`, ...) are reported and never
//! chained; the 5-byte patch is written while every other thread is
//! suspended and none of them executes inside the patched bytes. Hooks are
//! never removed: the module is pinned, so thunk and callbacks stay valid
//! until the process exits.

use std::fmt;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    STILL_ACTIVE,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, FlushInstructionCache, GetThreadContext, IMAGE_RUNTIME_FUNCTION_ENTRY,
    IMAGE_RUNTIME_FUNCTION_ENTRY_0, RtlAddFunctionTable, RtlDeleteFunctionTable,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualAlloc,
    VirtualFree, VirtualProtect,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetExitCodeThread, OpenThread, ResumeThread, Sleep,
    SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};

use crate::mem;

/// Registers at the hooked function's entry, as saved by the thunk.
#[repr(C)]
#[derive(Debug)]
pub struct Regs {
    /// xmm0..xmm5 (low and high quadword).
    pub xmm: [[u64; 2]; 6],
    /// Return address of the hooked call (read only).
    pub ret: u64,
    /// `rsp` at the function entry: `[entry_rsp]` is the return address,
    /// stack arguments start at `entry_rsp + 0x28`.
    pub entry_rsp: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rax: u64,
}

const _: () = assert!(size_of::<Regs>() == 0xA8);

/// Hook callback; runs on the title thread that called the function.
pub type Callback = unsafe extern "system" fn(*mut Regs);

/// A foreign patch found at a function entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Collision {
    JmpRel32 { target: usize },
    CallRel32 { target: usize },
    JmpRel8,
    JmpIndirect { slot: usize },
    MovRaxJmp { target: usize },
    MovR11Jmp { target: usize },
    PushRet { target: usize },
    Int3,
    Unknown,
}

impl fmt::Display for Collision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::JmpRel32 { target } => write!(f, "jmp rel32 -> {target:#x}"),
            Self::CallRel32 { target } => write!(f, "call rel32 -> {target:#x}"),
            Self::JmpRel8 => write!(f, "jmp rel8"),
            Self::JmpIndirect { slot } => write!(f, "jmp [rip] via {slot:#x}"),
            Self::MovRaxJmp { target } => write!(f, "mov rax; jmp rax -> {target:#x}"),
            Self::MovR11Jmp { target } => write!(f, "mov r11; jmp r11 -> {target:#x}"),
            Self::PushRet { target } => write!(f, "push; ret -> {target:#x}"),
            Self::Int3 => write!(f, "int3 breakpoint"),
            Self::Unknown => write!(f, "unknown bytes"),
        }
    }
}

/// Recognizes the patch styles of common hooking libraries and debuggers.
pub fn classify(at: usize, b: &[u8]) -> Collision {
    let rel32 = |o: usize| i64::from(i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]));
    let abs64 = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default()) as usize;
    let after = |len: usize, rel: i64| (at as i64).wrapping_add(len as i64).wrapping_add(rel) as usize;
    match b {
        [0xE9, _, _, _, _, ..] => Collision::JmpRel32 { target: after(5, rel32(1)) },
        [0xE8, _, _, _, _, ..] => Collision::CallRel32 { target: after(5, rel32(1)) },
        [0xEB, ..] => Collision::JmpRel8,
        [0xFF, 0x25, _, _, _, _, ..] => Collision::JmpIndirect { slot: after(6, rel32(2)) },
        [0x48, 0xB8, _, _, _, _, _, _, _, _, 0xFF, 0xE0, ..] => Collision::MovRaxJmp { target: abs64(2) },
        [0x49, 0xBB, _, _, _, _, _, _, _, _, 0x41, 0xFF, 0xE3, ..] => Collision::MovR11Jmp { target: abs64(2) },
        [0x68, a, b1, c, d, 0xC3, ..] => Collision::PushRet {
            target: u32::from_le_bytes([*a, *b1, *c, *d]) as usize,
        },
        [0xCC, ..] => Collision::Int3,
        _ => Collision::Unknown,
    }
}

/// Length of one prologue instruction that may be relocated unchanged
/// (no RIP-relative operand, no branch). `None` for anything else.
pub fn decode_len(b: &[u8]) -> Option<usize> {
    match b {
        [0x50..=0x57, ..] => Some(1),                                  // push r64
        [0x40..=0x4F, 0x50..=0x57, ..] => Some(2),                     // push r8..r15 (REX)
        [0x48, 0x83, 0xEC, _, ..] => Some(4),                          // sub rsp, imm8
        [0x48, 0x81, 0xEC, _, _, _, _, ..] => Some(7),                 // sub rsp, imm32
        [0x48 | 0x4C, 0x89, m, 0x24, _, ..] if m & 0xC7 == 0x44 => Some(5), // mov [rsp+d8], r64
        [0x48, 0x8B, 0xEC, ..] | [0x48, 0x89, 0xE5, ..] => Some(3),   // mov rbp, rsp
        _ => None,
    }
}

/// Bytes to steal: whole instructions covering at least `min` bytes.
pub fn steal_len(b: &[u8], min: usize) -> Option<usize> {
    let mut n = 0;
    while n < min {
        n += decode_len(b.get(n..)?)?;
    }
    (n <= b.len()).then_some(n)
}

/// End of the thunk prologue (pushes + `sub rsp, 0x90`).
const PROLOG_LEN: u8 = 18;
/// Thunk bytes before the stolen instructions.
const THUNK_HEAD: usize = 157;
/// Layout of one hook block: 2 function table entries (`0x00..0x18`),
/// primary unwind info (`0x20..0x38`), stolen-prologue unwind info
/// (`0x40..0x7C`), thunk code (`0x80..`).
const BLOCK_SIZE: usize = 0x1_0000;
const UNWIND_OFF: usize = 0x20;
const STOLEN_UNWIND_OFF: usize = 0x40;
const THUNK_OFF: usize = 0x80;

/// Machine code of a thunk calling `callback`, then running `stolen` and
/// jumping to `resume`.
pub fn build_thunk(callback: usize, stolen: &[u8], resume: usize) -> Vec<u8> {
    let mut c = Vec::with_capacity(THUNK_HEAD + stolen.len() + 14);
    // push rax, rcx, rdx, r8, r9, r10, r11; sub rsp, 0x90
    c.extend_from_slice(&[0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53]);
    c.extend_from_slice(&[0x48, 0x81, 0xEC, 0x90, 0x00, 0x00, 0x00]);
    debug_assert_eq!(c.len(), PROLOG_LEN as usize);
    // movdqu [rsp+0x20+16*i], xmm_i
    for modrm in [0x44u8, 0x4C, 0x54, 0x5C, 0x64, 0x6C] {
        let disp = 0x20 + ((modrm - 0x44) / 8) * 0x10;
        c.extend_from_slice(&[0xF3, 0x0F, 0x7F, modrm, 0x24, disp]);
    }
    c.extend_from_slice(&[0x48, 0x8B, 0x84, 0x24, 0xC8, 0x00, 0x00, 0x00]); // mov rax, [rsp+0xC8]
    c.extend_from_slice(&[0x48, 0x89, 0x84, 0x24, 0x80, 0x00, 0x00, 0x00]); // mov [rsp+0x80], rax (ret)
    c.extend_from_slice(&[0x48, 0x8D, 0x84, 0x24, 0xC8, 0x00, 0x00, 0x00]); // lea rax, [rsp+0xC8]
    c.extend_from_slice(&[0x48, 0x89, 0x84, 0x24, 0x88, 0x00, 0x00, 0x00]); // mov [rsp+0x88], rax (entry_rsp)
    c.extend_from_slice(&[0x48, 0x8D, 0x4C, 0x24, 0x20]); // lea rcx, [rsp+0x20] (&Regs)
    c.extend_from_slice(&[0x48, 0xB8]); // mov rax, imm64
    c.extend_from_slice(&(callback as u64).to_le_bytes());
    c.extend_from_slice(&[0xFF, 0xD0]); // call rax
    for modrm in [0x44u8, 0x4C, 0x54, 0x5C, 0x64, 0x6C] {
        let disp = 0x20 + ((modrm - 0x44) / 8) * 0x10;
        c.extend_from_slice(&[0xF3, 0x0F, 0x6F, modrm, 0x24, disp]); // movdqu xmm_i, [..]
    }
    c.extend_from_slice(&[0x48, 0x81, 0xC4, 0x90, 0x00, 0x00, 0x00]); // add rsp, 0x90
    c.extend_from_slice(&[0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0x58]);
    debug_assert_eq!(c.len(), THUNK_HEAD);
    c.extend_from_slice(stolen);
    c.extend_from_slice(&[0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]); // jmp [rip+0]
    c.extend_from_slice(&(resume as u64).to_le_bytes());
    c
}

/// `UNWIND_INFO` describing the thunk prologue (version 1, no handler).
pub fn unwind_info() -> [u8; 24] {
    const PUSH: u8 = 0; // UWOP_PUSH_NONVOL
    const ALLOC_LARGE: u8 = 1;
    let mut u = [0u8; 24];
    u[0] = 1; // version 1, flags 0
    u[1] = PROLOG_LEN;
    u[2] = 9; // unwind code slots
    u[3] = 0; // no frame register
    let codes: [[u8; 2]; 9] = [
        [18, ALLOC_LARGE],             // sub rsp, 0x90 ...
        [0x90 / 8, 0],                 // ... size / 8 in the next slot
        [11, PUSH | (11 << 4)],        // push r11
        [9, PUSH | (10 << 4)],         // push r10
        [7, PUSH | (9 << 4)],          // push r9
        [5, PUSH | (8 << 4)],          // push r8
        [3, PUSH | (2 << 4)],          // push rdx
        [2, PUSH | (1 << 4)],          // push rcx
        [1, PUSH],                     // push rax
    ];
    for (i, c) in codes.iter().enumerate() {
        u[4 + i * 2] = c[0];
        u[5 + i * 2] = c[1];
    }
    u
}

/// Builds x64 `UNWIND_INFO` (version 1, no handler) covering the relocated
/// `stolen` prologue instructions at the tail of the thunk (`THUNK_OFF +
/// THUNK_HEAD .. THUNK_OFF + code.len()`), so stack walkers have valid unwind
/// records across every byte of the thunk.
///
/// Windows x64 SEH measures `UWOP_SAVE_NONVOL` / `UWOP_SAVE_NONVOL_FAR`
/// offsets relative to the RSP established at the end of the prolog (or
/// relative to the frame register when `UWOP_SET_FPREG` is present with
/// `FrameOffset == 0`). Each save is therefore offset by any subsequent stack
/// growth up to that reference point and emitted at `max(end, ref_end)` so
/// mid-prolog unwinds never read through an unestablished frame base, with
/// `UWOP_SET_FPREG` ordered ahead of promoted saves so saving `RBP` before
/// `mov rbp, rsp` unwinds cleanly at every instruction boundary.
pub fn stolen_unwind_info(stolen: &[u8]) -> Option<Vec<u8>> {
    const PUSH: u8 = 0; // UWOP_PUSH_NONVOL
    const ALLOC_LARGE: u8 = 1; // UWOP_ALLOC_LARGE
    const ALLOC_SMALL: u8 = 2; // UWOP_ALLOC_SMALL
    const SET_FPREG: u8 = 3; // UWOP_SET_FPREG
    const SAVE_NONVOL: u8 = 4; // UWOP_SAVE_NONVOL
    const SAVE_NONVOL_FAR: u8 = 5; // UWOP_SAVE_NONVOL_FAR

    enum ParsedOp {
        Push { end: u8, reg: u8 },
        AllocSmall { end: u8, size: u32 },
        AllocLarge { end: u8, size: u32 },
        SetFpReg { end: u8 },
        SaveNonvol { end: u8, reg: u8, disp: u8, growth_before: u64 },
    }

    let mut parsed: Vec<ParsedOp> = Vec::new();
    let mut frame_reg: u8 = 0;
    let mut total_growth: u64 = 0;
    let mut last_sp_end: u8 = 0;
    let mut fp_state: Option<(u64, u8)> = None;
    let mut off = 0usize;
    while off < stolen.len() {
        let slice = &stolen[off..];
        let len = decode_len(slice)?;
        let end = u8::try_from(off + len).ok()?;
        match slice {
            [b @ 0x50..=0x57, ..] => {
                let reg = b - 0x50;
                // Windows x64 forbids UWOP_PUSH_NONVOL for RSP (register 4).
                if reg == 4 {
                    return None;
                }
                total_growth = total_growth.checked_add(8)?;
                last_sp_end = end;
                parsed.push(ParsedOp::Push { end, reg });
            }
            [rex @ 0x40..=0x4F, b @ 0x50..=0x57, ..] => {
                let reg = (b - 0x50) | ((rex & 1) << 3);
                if reg == 4 {
                    return None;
                }
                total_growth = total_growth.checked_add(8)?;
                last_sp_end = end;
                parsed.push(ParsedOp::Push { end, reg });
            }
            [0x48, 0x83, 0xEC, imm8, ..] => {
                // x86-64 `0x83 /5 ib` sign-extends `imm8`; negative values add to RSP.
                let signed = i8::from_le_bytes([*imm8]);
                if signed <= 0 {
                    return None;
                }
                let size = signed as u32;
                if !size.is_multiple_of(8) {
                    return None;
                }
                total_growth = total_growth.checked_add(u64::from(size))?;
                last_sp_end = end;
                parsed.push(ParsedOp::AllocSmall { end, size });
            }
            [0x48, 0x81, 0xEC, b0, b1, b2, b3, ..] => {
                // x86-64 `0x81 /5 id` sign-extends `imm32`.
                let signed = i32::from_le_bytes([*b0, *b1, *b2, *b3]);
                if signed <= 0 {
                    return None;
                }
                let size = signed as u32;
                if !size.is_multiple_of(8) {
                    return None;
                }
                total_growth = total_growth.checked_add(u64::from(size))?;
                last_sp_end = end;
                if (8..=128).contains(&size) {
                    parsed.push(ParsedOp::AllocSmall { end, size });
                } else {
                    parsed.push(ParsedOp::AllocLarge { end, size });
                }
            }
            [rex @ (0x48 | 0x4C), 0x89, m, 0x24, d8, ..] if m & 0xC7 == 0x44 => {
                let reg = ((*rex & 0x04) << 1) | ((m >> 3) & 7);
                let signed = i8::from_le_bytes([*d8]);
                // Forbid RSP (reg 4), negative/unaligned disp8, or saving RBP after SET_FPREG clobbered it.
                if reg == 4 || signed < 0 || !(signed as u8).is_multiple_of(8) || (reg == 5 && fp_state.is_some()) {
                    return None;
                }
                parsed.push(ParsedOp::SaveNonvol {
                    end,
                    reg,
                    disp: signed as u8,
                    growth_before: total_growth,
                });
            }
            [0x48, 0x8B, 0xEC, ..] | [0x48, 0x89, 0xE5, ..] => {
                // Reject duplicate `SET_FPREG` in the same prolog.
                if fp_state.is_some() {
                    return None;
                }
                frame_reg = 5; // RBP
                fp_state = Some((total_growth, end));
                parsed.push(ParsedOp::SetFpReg { end });
            }
            _ => return None,
        }
        off += len;
    }

    let (ref_growth, ref_end) = fp_state.unwrap_or((total_growth, last_sp_end));
    struct EmittedOp {
        effective_end: u8,
        tie_rank: u8,
        orig_idx: usize,
        slots: Vec<[u8; 2]>,
    }
    let mut emitted: Vec<EmittedOp> = Vec::with_capacity(parsed.len());
    for (orig_idx, op) in parsed.into_iter().enumerate() {
        match op {
            ParsedOp::Push { end, reg } => {
                emitted.push(EmittedOp {
                    effective_end: end,
                    tie_rank: 1,
                    orig_idx,
                    slots: vec![[end, PUSH | (reg << 4)]],
                });
            }
            ParsedOp::AllocSmall { end, size } => {
                let info = ((size / 8) - 1) as u8;
                emitted.push(EmittedOp {
                    effective_end: end,
                    tie_rank: 1,
                    orig_idx,
                    slots: vec![[end, ALLOC_SMALL | (info << 4)]],
                });
            }
            ParsedOp::AllocLarge { end, size } => {
                let slots = if (size / 8) <= u32::from(u16::MAX) {
                    let scaled = (size / 8) as u16;
                    vec![[end, ALLOC_LARGE], scaled.to_le_bytes()]
                } else {
                    let lo = (size & 0xFFFF) as u16;
                    let hi = (size >> 16) as u16;
                    vec![[end, ALLOC_LARGE | (1 << 4)], lo.to_le_bytes(), hi.to_le_bytes()]
                };
                emitted.push(EmittedOp { effective_end: end, tie_rank: 1, orig_idx, slots });
            }
            ParsedOp::SetFpReg { end } => {
                emitted.push(EmittedOp {
                    effective_end: end,
                    tie_rank: 0,
                    orig_idx,
                    slots: vec![[end, SET_FPREG]],
                });
            }
            ParsedOp::SaveNonvol { end, reg, disp, growth_before } => {
                // Fails closed if RSP moved below the frame register before this save.
                let later_growth = ref_growth.checked_sub(growth_before)?;
                let adjusted = u64::from(disp).checked_add(later_growth)?;
                if !adjusted.is_multiple_of(8) {
                    return None;
                }
                // Emit at `max(end, ref_end)` so mid-prolog unwinds never apply
                // the offset before the reference frame base (prolog end or
                // SET_FPREG) is established.
                let effective_end = end.max(ref_end);
                // Without SET_FPREG: SAVE_NONVOL precedes ALLOC/PUSH at equal
                // CodeOffset (matching MSVC). With SET_FPREG: SET_FPREG (0)
                // precedes promoted SAVE_NONVOL (2) so saving RBP before
                // `mov rbp, rsp` sets RSP = RBP before restoring RBP.
                let tie_rank = if frame_reg != 0 { 2 } else { 0 };
                let slots = if let Ok(scaled) = u16::try_from(adjusted / 8) {
                    vec![[effective_end, SAVE_NONVOL | (reg << 4)], scaled.to_le_bytes()]
                } else if let Ok(unscaled) = u32::try_from(adjusted) {
                    let lo = (unscaled & 0xFFFF) as u16;
                    let hi = (unscaled >> 16) as u16;
                    vec![[effective_end, SAVE_NONVOL_FAR | (reg << 4)], lo.to_le_bytes(), hi.to_le_bytes()]
                } else {
                    return None;
                };
                emitted.push(EmittedOp { effective_end, tie_rank, orig_idx, slots });
            }
        }
    }

    // UNWIND_CODE entries are stored in descending order of effective code offset.
    emitted.sort_by(|a, b| {
        b.effective_end
            .cmp(&a.effective_end)
            .then_with(|| a.tie_rank.cmp(&b.tie_rank))
            .then_with(|| b.orig_idx.cmp(&a.orig_idx))
    });
    let mut flat: Vec<[u8; 2]> = Vec::new();
    for op in emitted {
        flat.extend(op.slots);
    }
    let count = u8::try_from(flat.len()).ok()?;
    let prolog_len = u8::try_from(stolen.len()).ok()?;
    let padded_slots = flat.len().next_multiple_of(2);
    let mut out = vec![0u8; 4 + padded_slots * 2];
    out[0] = 1; // version 1, flags 0
    out[1] = prolog_len;
    out[2] = count;
    out[3] = frame_reg;
    for (i, slot) in flat.iter().enumerate() {
        out[4 + i * 2] = slot[0];
        out[5 + i * 2] = slot[1];
    }
    Some(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookError {
    Unreadable,
    Collision(Collision),
    Mismatch,
    Undecodable,
    NoMemory,
    Busy,
    Protect,
    /// The entry changed between the check and the write (another tool
    /// patched it in between).
    Changed,
    /// The registers of a stopped thread could not be read, so it was
    /// unknown whether it stood inside the bytes to patch.
    ThreadState,
}

impl fmt::Display for HookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable => write!(f, "function entry is not readable"),
            Self::Collision(c) => write!(f, "already hooked by another tool ({c}); not chaining"),
            Self::Mismatch => write!(f, "entry bytes differ from build 1.0.2.1"),
            Self::Undecodable => write!(f, "prologue cannot be relocated safely"),
            Self::NoMemory => write!(f, "no free memory within 2 GB of the function"),
            Self::Busy => write!(f, "a thread kept executing the patched bytes"),
            Self::Protect => write!(f, "could not change page protection"),
            Self::Changed => write!(f, "entry bytes changed while installing (another tool patched them); not chaining"),
            Self::ThreadState => write!(f, "could not read the registers of a stopped thread"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hook {
    pub target: usize,
    pub thunk: usize,
    pub stolen: usize,
    pub unwind_registered: bool,
}

/// Free memory within ±2 GB of `near` (rel32 reach), read-write.
fn alloc_near(near: usize, size: usize) -> Option<usize> {
    const RANGE: usize = 0x7FF0_0000;
    const GRANULARITY: usize = 0x1_0000;
    let lo = near.saturating_sub(RANGE).max(GRANULARITY);
    let hi = near.saturating_add(RANGE).min(0x7FFF_FFFE_0000);
    let mut addr = lo;
    while addr < hi {
        let r = mem::query(addr)?;
        if r.free {
            let start = (r.base.max(lo) + GRANULARITY - 1) & !(GRANULARITY - 1);
            if start + size <= r.base + r.size && start + size <= hi {
                // SAFETY: reserving free address space; no existing mapping is touched.
                let p = unsafe { VirtualAlloc(start as _, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
                if !p.is_null() {
                    return Some(p as usize);
                }
            }
        }
        addr = r.base.checked_add(r.size.max(0x1000))?;
    }
    None
}

fn protect(addr: usize, len: usize, prot: PAGE_PROTECTION_FLAGS) -> Option<PAGE_PROTECTION_FLAGS> {
    let mut old = 0;
    // SAFETY: changes protection of committed pages owned by this process.
    (unsafe { VirtualProtect(addr as _, len, prot, &mut old) } != 0).then_some(old)
}

/// Allocates read-execute memory within ±2 GB of `near`, copies `code`
/// while read-write, switches protection to `PAGE_EXECUTE_READ` (strict
/// W^X), and flushes the instruction cache.
pub(crate) fn alloc_exec_near(near: usize, code: &[u8]) -> Result<usize, HookError> {
    if code.is_empty() {
        return Err(HookError::NoMemory);
    }
    let size = code.len().checked_add(0xFFF).ok_or(HookError::NoMemory)? & !0xFFF;
    let block = alloc_near(near, size).ok_or(HookError::NoMemory)?;
    // SAFETY: `block` is a fresh read-write allocation of `size >= code.len()` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), block as *mut u8, code.len());
    }
    if protect(block, size, PAGE_EXECUTE_READ).is_none() {
        // SAFETY: `block` was allocated by `alloc_near` above and is not in use.
        unsafe { VirtualFree(block as _, 0, MEM_RELEASE) };
        return Err(HookError::Protect);
    }
    // SAFETY: flushing the instruction cache for our freshly committed code block.
    unsafe { FlushInstructionCache(GetCurrentProcess(), block as _, size) };
    Ok(block)
}

/// `CONTEXT` with the 16-byte alignment that `GetThreadContext` and
/// `RtlCaptureContext` require. windows-sys declares the struct `repr(C)`
/// only, which gives it the 8 of its fields: on a stack slot that is not
/// 16-aligned `GetThreadContext` fails (`ERROR_NOACCESS`).
#[repr(C, align(16))]
struct Context16(CONTEXT);

impl Context16 {
    fn zeroed() -> Self {
        // SAFETY: CONTEXT is plain old data; all zero is a valid value.
        Self(unsafe { std::mem::zeroed() })
    }
}

/// Opened `(tid, handle)` pairs of every other live thread of this process.
///
/// Fails closed with [`HookError::ThreadState`] if the thread snapshot cannot
/// be taken or if any non-exited thread cannot be opened (only threads that
/// already exited between enumeration and `OpenThread`, reported as
/// `ERROR_INVALID_PARAMETER`, are skipped).
fn other_threads() -> Result<Vec<(u32, HANDLE)>, HookError> {
    let mut out = Vec::with_capacity(256);
    // SAFETY: Toolhelp snapshot of our own process' threads; every handle
    // opened here is closed on error or by `close_all`.
    unsafe {
        let pid = GetCurrentProcessId();
        let me = GetCurrentThreadId();
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(HookError::ThreadState);
        }
        let mut te: THREADENTRY32 = std::mem::zeroed();
        te.dwSize = size_of::<THREADENTRY32>() as u32;
        if Thread32First(snap, &mut te) == 0 {
            CloseHandle(snap);
            return Err(HookError::ThreadState);
        }
        loop {
            if te.th32OwnerProcessID == pid && te.th32ThreadID != me {
                let h = OpenThread(
                    THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    te.th32ThreadID,
                );
                if h.is_null() {
                    if GetLastError() != ERROR_INVALID_PARAMETER {
                        for (_, opened) in out {
                            CloseHandle(opened);
                        }
                        CloseHandle(snap);
                        return Err(HookError::ThreadState);
                    }
                } else {
                    out.push((te.th32ThreadID, h));
                }
            }
            te.dwSize = size_of::<THREADENTRY32>() as u32;
            if Thread32Next(snap, &mut te) == 0 {
                if GetLastError() != ERROR_NO_MORE_FILES {
                    for (_, opened) in out {
                        CloseHandle(opened);
                    }
                    CloseHandle(snap);
                    return Err(HookError::ThreadState);
                }
                break;
            }
        }
        CloseHandle(snap);
    }
    Ok(out)
}

/// Allocation-free check while other threads are suspended: returns `Ok(true)`
/// if any thread of this process other than the current thread is NOT in
/// `known_tids` (meaning a new thread spawned after our snapshot).
fn has_untracked_thread(known_tids: &[u32]) -> Result<bool, HookError> {
    // SAFETY: stack-only Toolhelp scan; allocates nothing on the process heap.
    unsafe {
        let pid = GetCurrentProcessId();
        let me = GetCurrentThreadId();
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return Err(HookError::ThreadState);
        }
        let mut te: THREADENTRY32 = std::mem::zeroed();
        te.dwSize = size_of::<THREADENTRY32>() as u32;
        if Thread32First(snap, &mut te) == 0 {
            CloseHandle(snap);
            return Err(HookError::ThreadState);
        }
        let mut found_new = false;
        loop {
            if te.th32OwnerProcessID == pid
                && te.th32ThreadID != me
                && !known_tids.contains(&te.th32ThreadID)
            {
                found_new = true;
                break;
            }
            te.dwSize = size_of::<THREADENTRY32>() as u32;
            if Thread32Next(snap, &mut te) == 0 {
                if GetLastError() != ERROR_NO_MORE_FILES {
                    CloseHandle(snap);
                    return Err(HookError::ThreadState);
                }
                break;
            }
        }
        CloseHandle(snap);
        Ok(found_new)
    }
}

/// RAII guard guaranteeing every suspended thread is resumed and every opened
/// thread handle is closed on scope exit (including early returns or panics).
struct SuspendGuard<'a> {
    threads: Vec<(u32, HANDLE)>,
    suspended: &'a mut Vec<bool>,
}

impl Drop for SuspendGuard<'_> {
    fn drop(&mut self) {
        for (i, &(_, h)) in self.threads.iter().enumerate() {
            if self.suspended.get(i).copied().unwrap_or(false) {
                // SAFETY: we suspended this thread during the guarded attempt.
                unsafe { ResumeThread(h) };
            }
            // SAFETY: handle was opened by `other_threads`.
            unsafe { CloseHandle(h) };
        }
    }
}

/// True if `h` has already exited (exit code != `STILL_ACTIVE`).
fn thread_has_exited(h: HANDLE) -> bool {
    let mut code = STILL_ACTIVE as u32;
    // SAFETY: valid handle with `THREAD_QUERY_LIMITED_INFORMATION`.
    unsafe { GetExitCodeThread(h, &mut code) != 0 && code != STILL_ACTIVE as u32 }
}

/// Held by whoever suspends other threads of this process. Two threads
/// suspending each other at the same moment would both stop for good, so
/// only one does it at a time. (The worker installs every hook from one
/// thread; parallel tests do not.) Taken before any thread is suspended.
static SUSPENDING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Writes `bytes` over code at `target` while all other threads are
/// suspended outside `[target, target + bytes.len())` (or
/// `(target, target + bytes.len())` when `allow_entry_rip` is `true`).
///
/// Fail-closed & strict W^X: re-enumerates threads on every attempt, refuses
/// on snapshot/open/suspend failure of any live thread, verifies no new thread
/// spawned after the snapshot before flipping `PAGE_READWRITE`, re-verifies
/// `expected`, copies `bytes`, requires page-protection restore to succeed,
/// flushes the instruction cache, then resumes all threads. Nothing in the
/// suspended window allocates on the heap or takes a lock.
pub(crate) fn patch_code_checked(
    target: usize,
    bytes: &[u8],
    expected: &[u8],
    allow_entry_rip: bool,
) -> Result<(), HookError> {
    if bytes.len() > expected.len() {
        return Err(HookError::Mismatch);
    }
    let span = expected.len();
    let Some(end) = target.checked_add(bytes.len()) else {
        return Err(HookError::Unreadable);
    };
    if target.checked_add(span).is_none() {
        return Err(HookError::Unreadable);
    }
    if span == 0 {
        return Ok(());
    }
    let _one = SUSPENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut result = Err(HookError::Busy);
    // The context buffer exists before the first suspension (no allocation
    // in the window; it is on the stack anyway).
    let mut ctx = Context16::zeroed();
    let mut tids: Vec<u32> = Vec::with_capacity(256);
    let mut suspended: Vec<bool> = Vec::with_capacity(256);
    for _attempt in 0..100 {
        let threads = match other_threads() {
            Ok(t) => t,
            Err(e) => {
                result = Err(e);
                std::thread::yield_now();
                continue;
            }
        };
        tids.clear();
        tids.extend(threads.iter().map(|&(tid, _)| tid));
        suspended.clear();
        suspended.resize(threads.len(), false);

        let mut retry = false;
        let mut fatal = false;
        {
            let guard = SuspendGuard { threads, suspended: &mut suspended };
            for (i, &(_, h)) in guard.threads.iter().enumerate() {
                // SAFETY: valid thread handle with THREAD_SUSPEND_RESUME.
                let prev = unsafe { SuspendThread(h) };
                if prev == u32::MAX {
                    if thread_has_exited(h) {
                        continue;
                    }
                    // A thread mid-teardown can fail SuspendThread before its
                    // exit code flips off STILL_ACTIVE; resume, yield and
                    // re-snapshot while remaining strictly fail-closed.
                    result = Err(HookError::ThreadState);
                    retry = true;
                    break;
                }
                guard.suspended[i] = true;
            }
            if !fatal && !retry {
                for (i, &(_, h)) in guard.threads.iter().enumerate() {
                    if !guard.suspended[i] {
                        continue;
                    }
                    ctx.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                    // SAFETY: suspended thread, 16-byte aligned out-pointer;
                    // GetThreadContext also waits until the suspension took effect.
                    let ok = unsafe { GetThreadContext(h, &mut ctx.0) } != 0;
                    if !ok {
                        if thread_has_exited(h) {
                            continue;
                        }
                        result = Err(HookError::ThreadState);
                        retry = true;
                        break;
                    }
                    let rip = ctx.0.Rip as usize;
                    let in_window = if allow_entry_rip {
                        rip > target && rip < end
                    } else {
                        (target..end).contains(&rip)
                    };
                    if in_window {
                        result = Err(HookError::Busy);
                        retry = true;
                        break;
                    }
                }
            }
            if !fatal && !retry {
                match has_untracked_thread(&tids) {
                    Ok(true) => {
                        result = Err(HookError::Busy);
                        retry = true;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        result = Err(e);
                        fatal = true;
                    }
                }
            }
            if !fatal && !retry {
                result = match protect(target, span, PAGE_READWRITE) {
                    Some(old) => {
                        // SAFETY: the range is readable and writable (never
                        // executable while writable) and every other thread is
                        // suspended outside it. Comparing two slices allocates
                        // nothing.
                        let current = unsafe { std::slice::from_raw_parts(target as *const u8, expected.len()) };
                        let mut r = if current == expected {
                            // SAFETY: as above; `bytes.len() <= expected.len()`.
                            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), target as *mut u8, bytes.len()) };
                            Ok(())
                        } else {
                            Err(HookError::Changed)
                        };
                        if protect(target, span, old).is_none() {
                            r = Err(HookError::Protect);
                        }
                        // SAFETY: flushing our own process's instruction cache.
                        unsafe { FlushInstructionCache(GetCurrentProcess(), target as _, bytes.len()) };
                        r
                    }
                    None => Err(HookError::Protect),
                };
            }
        }
        if fatal || !retry {
            break;
        }
        // SAFETY: plain sleep while no thread is suspended.
        unsafe { Sleep(1) };
    }
    result
}

/// How [`install_entry_gate`] writes its 5 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateWrite {
    /// Other threads suspended and checked (any time).
    SuspendOthers,
    /// Plain write from `DllMain`: suspending threads under the loader lock
    /// can deadlock (#131), and the caller checked that the title has not
    /// started, so no other thread can run this code.
    LoaderLock,
}

/// Writes `bytes` over `expected` at `target` without touching other
/// threads: protection to read-write, compare, copy, protection back, flush.
/// No heap, no lock, no thread call: safe under the Windows loader lock.
fn patch_code_unsuspended(target: usize, bytes: &[u8], expected: &[u8]) -> Result<(), HookError> {
    if bytes.len() > expected.len() {
        return Err(HookError::Mismatch);
    }
    let span = expected.len();
    if span == 0 {
        return Ok(());
    }
    target.checked_add(span).ok_or(HookError::Unreadable)?;
    let old = protect(target, span, PAGE_READWRITE).ok_or(HookError::Protect)?;
    // SAFETY: the range is readable and writable now; the caller guarantees
    // no other thread executes it.
    let current = unsafe { std::slice::from_raw_parts(target as *const u8, span) };
    let mut r = if current == expected {
        // SAFETY: as above; `bytes.len() <= span`.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), target as *mut u8, bytes.len()) };
        Ok(())
    } else {
        Err(HookError::Changed)
    };
    if protect(target, span, old).is_none() {
        r = Err(HookError::Protect);
    }
    // SAFETY: flushing our own process's instruction cache.
    unsafe { FlushInstructionCache(GetCurrentProcess(), target as _, bytes.len()) };
    r
}

fn patch_code(target: usize, bytes: &[u8], expected: &[u8]) -> Result<(), HookError> {
    patch_code_checked(target, bytes, expected, true)
}

/// Installs an entry detour at `target`, whose first bytes must equal
/// `expected` (the verified prologue).
///
/// # Safety
/// `target` must be the entry of a function of the verified title image and
/// `callback` must stay valid for the life of the process.
pub unsafe fn install(target: usize, expected: &[u8], callback: Callback) -> Result<Hook, HookError> {
    let mut current = vec![0u8; expected.len().max(13)];
    if !mem::read_into(target, &mut current) {
        // The 13-byte window may cross into unreadable memory: retry exactly.
        current.truncate(expected.len());
        if !mem::read_into(target, &mut current) {
            return Err(HookError::Unreadable);
        }
    }
    if &current[..expected.len()] != expected {
        return Err(match classify(target, &current) {
            Collision::Unknown => HookError::Mismatch,
            c => HookError::Collision(c),
        });
    }
    let stolen = steal_len(expected, 5).ok_or(HookError::Undecodable)?;
    let stolen_unwind = stolen_unwind_info(&expected[..stolen]).ok_or(HookError::Undecodable)?;
    if STOLEN_UNWIND_OFF + stolen_unwind.len() > THUNK_OFF {
        return Err(HookError::Undecodable);
    }
    let block = alloc_near(target, BLOCK_SIZE).ok_or(HookError::NoMemory)?;
    let thunk = block + THUNK_OFF;
    let rel = match i32::try_from((thunk as i64) - (target as i64 + 5)) {
        Ok(r) => r,
        Err(_) => {
            // SAFETY: `block` was just allocated by `alloc_near` and is unpublished.
            unsafe { VirtualFree(block as _, 0, MEM_RELEASE) };
            return Err(HookError::NoMemory);
        }
    };
    let code = build_thunk(callback as usize, &expected[..stolen], target + stolen);
    let entries = [
        IMAGE_RUNTIME_FUNCTION_ENTRY {
            BeginAddress: THUNK_OFF as u32,
            EndAddress: (THUNK_OFF + THUNK_HEAD) as u32,
            Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 {
                UnwindData: UNWIND_OFF as u32,
            },
        },
        IMAGE_RUNTIME_FUNCTION_ENTRY {
            BeginAddress: (THUNK_OFF + THUNK_HEAD) as u32,
            EndAddress: (THUNK_OFF + code.len()) as u32,
            Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 {
                UnwindData: STOLEN_UNWIND_OFF as u32,
            },
        },
    ];
    // SAFETY: `block` is our fresh read-write allocation of BLOCK_SIZE bytes;
    // the function table (24 B at 0x00), both unwind infos (0x20 & 0x40), and
    // the thunk (0x80..) do not overlap and fit.
    unsafe {
        std::ptr::copy_nonoverlapping(
            entries.as_ptr(),
            block as *mut IMAGE_RUNTIME_FUNCTION_ENTRY,
            entries.len(),
        );
        let u = unwind_info();
        std::ptr::copy_nonoverlapping(u.as_ptr(), (block + UNWIND_OFF) as *mut u8, u.len());
        std::ptr::copy_nonoverlapping(
            stolen_unwind.as_ptr(),
            (block + STOLEN_UNWIND_OFF) as *mut u8,
            stolen_unwind.len(),
        );
        std::ptr::copy_nonoverlapping(code.as_ptr(), thunk as *mut u8, code.len());
    }
    // W^X: the block is never writable and executable at the same time.
    if protect(block, BLOCK_SIZE, PAGE_EXECUTE_READ).is_none() {
        // SAFETY: `block` was never published or executed.
        unsafe { VirtualFree(block as _, 0, MEM_RELEASE) };
        return Err(HookError::Protect);
    }
    // SAFETY: flushing our own code block.
    unsafe { FlushInstructionCache(GetCurrentProcess(), block as _, BLOCK_SIZE) };
    // SAFETY: the 2-entry table lives in the block.
    let unwind_registered = unsafe {
        RtlAddFunctionTable(block as *const IMAGE_RUNTIME_FUNCTION_ENTRY, entries.len() as u32, block as u64)
    } != 0;

    let mut patch = vec![0xCCu8; stolen];
    patch[0] = 0xE9;
    patch[1..5].copy_from_slice(&rel.to_le_bytes());
    if let Err(err) = patch_code(target, &patch, expected) {
        // Free the block & unregister unwind data whenever our patch was
        // definitely not published (pre-write failure or `expected[..stolen]`
        // still intact). Never free if `patch` may already be live.
        let mut cur = vec![0u8; stolen];
        let untouched = matches!(
            err,
            HookError::Changed | HookError::Busy | HookError::ThreadState | HookError::Mismatch | HookError::Unreadable
        ) || (mem::read_into(target, &mut cur) && cur == expected[..stolen]);
        if untouched {
            if unwind_registered {
                // SAFETY: matches the RtlAddFunctionTable call above; target was never patched.
                unsafe { RtlDeleteFunctionTable(block as *const IMAGE_RUNTIME_FUNCTION_ENTRY) };
            }
            // SAFETY: block was never reachable from any thread.
            unsafe { VirtualFree(block as _, 0, MEM_RELEASE) };
        }
        return Err(err);
    }
    let mut check = vec![0u8; stolen];
    if !mem::read_into(target, &mut check) || check != patch {
        return Err(HookError::Protect);
    }
    Ok(Hook {
        target,
        thunk,
        stolen,
        unwind_registered,
    })
}

/// A one-shot entry gate (#68): `target`'s first 5 bytes become `jmp thunk`;
/// the thunk calls `callback` with every register saved, then jumps back to
/// `target`. The callback must restore the original bytes
/// ([`remove_entry_gate`]) before it returns, so the jump back runs the
/// title's own code. No instruction is relocated, so this works on entries
/// that start with `call rel32` (which [`install`] cannot move).
///
/// Returns the hook and the 5 gate bytes now at `target`.
///
/// # Safety
/// `target` must be code no other thread has started executing yet, and
/// `callback` must restore `original` at `target` before returning. With
/// [`GateWrite::LoaderLock`], no other thread may run code of the page
/// holding `target` at all (the page is briefly not executable).
pub unsafe fn install_entry_gate(
    target: usize,
    original: &[u8; 5],
    callback: Callback,
    write: GateWrite,
) -> Result<(Hook, [u8; 5]), HookError> {
    let mut current = [0u8; 5];
    if !mem::read_into(target, &mut current) {
        return Err(HookError::Unreadable);
    }
    if &current != original {
        return Err(HookError::Mismatch);
    }
    let tail_unwind = stolen_unwind_info(&[]).ok_or(HookError::Undecodable)?;
    let block = alloc_near(target, BLOCK_SIZE).ok_or(HookError::NoMemory)?;
    let thunk = block + THUNK_OFF;
    let Ok(rel) = i32::try_from((thunk as i64) - (target as i64 + 5)) else {
        // SAFETY: fresh, unpublished allocation.
        unsafe { VirtualFree(block as _, 0, MEM_RELEASE) };
        return Err(HookError::NoMemory);
    };
    let code = build_thunk(callback as usize, &[], target);
    let entries = [
        IMAGE_RUNTIME_FUNCTION_ENTRY {
            BeginAddress: THUNK_OFF as u32,
            EndAddress: (THUNK_OFF + THUNK_HEAD) as u32,
            Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 { UnwindData: UNWIND_OFF as u32 },
        },
        IMAGE_RUNTIME_FUNCTION_ENTRY {
            BeginAddress: (THUNK_OFF + THUNK_HEAD) as u32,
            EndAddress: (THUNK_OFF + code.len()) as u32,
            Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 { UnwindData: STOLEN_UNWIND_OFF as u32 },
        },
    ];
    // SAFETY: fresh read-write block of BLOCK_SIZE; table (0x00), unwind
    // infos (0x20, 0x40) and thunk (0x80..) do not overlap and fit.
    unsafe {
        std::ptr::copy_nonoverlapping(entries.as_ptr(), block as *mut IMAGE_RUNTIME_FUNCTION_ENTRY, entries.len());
        let u = unwind_info();
        std::ptr::copy_nonoverlapping(u.as_ptr(), (block + UNWIND_OFF) as *mut u8, u.len());
        std::ptr::copy_nonoverlapping(tail_unwind.as_ptr(), (block + STOLEN_UNWIND_OFF) as *mut u8, tail_unwind.len());
        std::ptr::copy_nonoverlapping(code.as_ptr(), thunk as *mut u8, code.len());
    }
    if protect(block, BLOCK_SIZE, PAGE_EXECUTE_READ).is_none() {
        // SAFETY: never published.
        unsafe { VirtualFree(block as _, 0, MEM_RELEASE) };
        return Err(HookError::Protect);
    }
    // SAFETY: flushing our own code block; registering its 2-entry table.
    let unwind_registered = unsafe {
        FlushInstructionCache(GetCurrentProcess(), block as _, BLOCK_SIZE);
        RtlAddFunctionTable(block as *const IMAGE_RUNTIME_FUNCTION_ENTRY, entries.len() as u32, block as u64) != 0
    };
    let mut gate = [0xE9u8, 0, 0, 0, 0];
    gate[1..5].copy_from_slice(&rel.to_le_bytes());
    // `allow_entry_rip = false`: a thread sitting exactly on the entry would
    // already be running the title, so the gate is refused (fail-closed).
    let written = match write {
        GateWrite::SuspendOthers => patch_code_checked(target, &gate, original, false),
        GateWrite::LoaderLock => patch_code_unsuspended(target, &gate, original),
    };
    if let Err(err) = written {
        let mut cur = [0u8; 5];
        if mem::read_into(target, &mut cur) && &cur == original {
            if unwind_registered {
                // SAFETY: matches the RtlAddFunctionTable above; never reachable.
                unsafe { RtlDeleteFunctionTable(block as *const IMAGE_RUNTIME_FUNCTION_ENTRY) };
            }
            // SAFETY: never reachable from any thread.
            unsafe { VirtualFree(block as _, 0, MEM_RELEASE) };
        }
        return Err(err);
    }
    Ok((Hook { target, thunk, stolen: 5, unwind_registered }, gate))
}

/// Puts `original` back over the gate bytes at `target` (other threads
/// suspended, none at `target`). The thunk block stays mapped: a thread may
/// still be returning through it.
pub fn remove_entry_gate(target: usize, original: &[u8; 5], gate: &[u8; 5]) -> Result<(), HookError> {
    patch_code_checked(target, original, gate, false)
}

/// Whether any other thread of this process currently executes inside
/// `[base, base + size)`. Threads are suspended one at a time, only for the
/// context read (nothing allocates while one is suspended).
pub fn any_thread_rip_in(base: usize, size: usize) -> bool {
    let Some(end) = base.checked_add(size) else {
        return false;
    };
    let _one = SUSPENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Ok(threads) = other_threads() else {
        return false;
    };
    let mut ctx = Context16::zeroed();
    let mut hit = false;
    for &(_, h) in &threads {
        if !hit {
            ctx.0.ContextFlags = CONTEXT_CONTROL_AMD64;
            // SAFETY: valid handle with suspend/context rights; resumed right
            // after the read, no allocation in between.
            unsafe {
                if SuspendThread(h) != u32::MAX {
                    if GetThreadContext(h, &mut ctx.0) != 0 {
                        let rip = ctx.0.Rip as usize;
                        hit = rip >= base && rip < end;
                    }
                    ResumeThread(h);
                }
            }
        }
        // SAFETY: opened by `other_threads`.
        unsafe { CloseHandle(h) };
    }
    hit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::title;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    /// Copies machine code into fresh executable memory.
    fn exec(code: &[u8]) -> usize {
        // SAFETY: fresh allocation, made executable after the copy.
        unsafe {
            let p = VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize;
            assert_ne!(p, 0);
            std::ptr::copy_nonoverlapping(code.as_ptr(), p as *mut u8, code.len());
            protect(p, 0x1000, PAGE_EXECUTE_READ).unwrap();
            FlushInstructionCache(GetCurrentProcess(), p as _, 0x1000);
            p
        }
    }

    static GATE_HITS: AtomicU64 = AtomicU64::new(0);
    static GATE_AT: AtomicU64 = AtomicU64::new(0);
    static GATE_BYTES: AtomicU64 = AtomicU64::new(0);

    unsafe extern "system" fn gate_cb(_r: *mut Regs) {
        GATE_HITS.fetch_add(1, Ordering::SeqCst);
        let mut gate = [0u8; 5];
        gate.copy_from_slice(&GATE_BYTES.load(Ordering::SeqCst).to_le_bytes()[..5]);
        let orig = [0x48, 0x83, 0xEC, 0x28, 0xE8];
        remove_entry_gate(GATE_AT.load(Ordering::SeqCst) as usize, &orig, &gate).unwrap();
    }

    /// The entry gate fires once on an entry that starts with
    /// `sub rsp, 0x28; call rel32`, restores it and runs the original code.
    #[test]
    fn entry_gate_fires_once_and_restores_the_entry() {
        // entry: sub rsp,0x28; call +6; add rsp,0x28; ret; (pad) ; f: lea eax,[rcx+rdx]; ret
        let mut code = vec![0x48, 0x83, 0xEC, 0x28, 0xE8, 0x06, 0x00, 0x00, 0x00, 0x48, 0x83, 0xC4, 0x28, 0xC3];
        code.extend_from_slice(&[0xCC; 1]);
        code.extend_from_slice(&[0x8D, 0x04, 0x11, 0xC3]);
        // The call lands on `f` at offset 9 + 6 = 15.
        assert_eq!(code[15], 0x8D);
        let entry = exec(&code);
        let orig = [0x48, 0x83, 0xEC, 0x28, 0xE8];
        // SAFETY: test code block; no other thread runs it; the callback restores.
        let (_hook, gate) = unsafe { install_entry_gate(entry, &orig, gate_cb, GateWrite::SuspendOthers) }.unwrap();
        assert_eq!(gate[0], 0xE9);
        GATE_AT.store(entry as u64, Ordering::SeqCst);
        let mut g8 = [0u8; 8];
        g8[..5].copy_from_slice(&gate);
        GATE_BYTES.store(u64::from_le_bytes(g8), Ordering::SeqCst);
        // SAFETY: `entry` is the code above with the win64 ABI.
        let f: extern "system" fn(u32, u32) -> u32 = unsafe { std::mem::transmute(entry) };
        assert_eq!(f(2, 3), 5);
        assert_eq!(f(4, 5), 9);
        assert_eq!(GATE_HITS.load(Ordering::SeqCst), 1, "one shot");
        let mut now = [0u8; 5];
        assert!(mem::read_into(entry, &mut now));
        assert_eq!(now, orig);
        // A second gate on changed bytes is refused.
        let wrong = [0x90; 5];
        // SAFETY: as above; refused before any write.
        assert!(matches!(unsafe { install_entry_gate(entry, &wrong, gate_cb, GateWrite::SuspendOthers) }, Err(HookError::Mismatch)));
    }

    /// The loader-lock write (#131) swaps bytes on an executable page, puts
    /// its protection back, and refuses bytes that are not the expected ones.
    #[test]
    fn unsuspended_write_patches_only_the_expected_bytes() {
        // mov eax, 7; ret
        let code = [0xB8, 0x07, 0x00, 0x00, 0x00, 0xC3];
        let at = exec(&code);
        // SAFETY: test code block; no other thread runs it.
        let f: extern "system" fn() -> u32 = unsafe { std::mem::transmute(at) };
        assert_eq!(f(), 7);
        assert!(matches!(patch_code_unsuspended(at, &[0xB8, 0x09], &[0x90, 0x90]), Err(HookError::Changed)));
        assert_eq!(f(), 7, "refused write leaves the code as it was");
        patch_code_unsuspended(at, &[0xB8, 0x09], &[0xB8, 0x07]).unwrap();
        assert_eq!(f(), 9, "patched code runs, so the page is executable again");
        assert!(matches!(patch_code_unsuspended(at, &[1, 2, 3], &[1, 2]), Err(HookError::Mismatch)));
    }

    /// `push rsi; push rdi; sub rsp, 0xF8` (camManager::CommitRenderedFrame),
    /// then `lea rax, [rcx+rdx]` and a matching epilogue.
    fn commit_like() -> Vec<u8> {
        let mut c = title::COMMIT_RENDERED_FRAME.bytes.to_vec();
        c.extend_from_slice(&[0x48, 0x8D, 0x04, 0x11]); // lea rax, [rcx+rdx]
        c.extend_from_slice(&[0x48, 0x81, 0xC4, 0xF8, 0x00, 0x00, 0x00, 0x5F, 0x5E, 0xC3]);
        c
    }

    /// scrThread::UpdateAll prologue, then `xmm0 = xmm1 + xmm2 + xmm3` (the
    /// float-argument layout of the teleport call).
    fn update_all_like() -> Vec<u8> {
        let mut c = title::SCR_THREAD_UPDATE_ALL.bytes.to_vec();
        c.extend_from_slice(&[0x0F, 0x28, 0xC1, 0xF3, 0x0F, 0x58, 0xC2, 0xF3, 0x0F, 0x58, 0xC3]);
        c.extend_from_slice(&[0x48, 0x81, 0xC4, 0xA0, 0x00, 0x00, 0x00]);
        c.extend_from_slice(&[0x5B, 0x5F, 0x5E, 0x41, 0x5E, 0x41, 0x5F, 0xC3]);
        c
    }

    #[test]
    fn decoder_steals_whole_verified_instructions_only() {
        assert_eq!(steal_len(title::COMMIT_RENDERED_FRAME.bytes, 5), Some(9));
        assert_eq!(steal_len(title::SCR_THREAD_UPDATE_ALL.bytes, 5), Some(5));
        assert_eq!(steal_len(&[0x48, 0x89, 0x5C, 0x24, 0x08, 0x57], 5), Some(5));
        assert_eq!(steal_len(&[0x48, 0x83, 0xEC, 0x28, 0x55], 5), Some(5));
        // RIP-relative / branch / unknown instructions are never relocated.
        assert_eq!(steal_len(&[0x48, 0x8B, 0x05, 0, 0, 0, 0], 5), None);
        assert_eq!(steal_len(&[0xE8, 0, 0, 0, 0], 5), None);
        assert_eq!(steal_len(&[0x56, 0x57], 5), None, "too short");
        // Called (never hooked) sites: plain prologues decode, the ones that
        // start with RIP-relative or VEX code are refused.
        assert_eq!(steal_len(title::SET_ENTITY_COLLISION.bytes, 5), Some(8));
        assert_eq!(steal_len(title::PED_TELEPORT.bytes, 5), Some(6));
        assert_eq!(steal_len(title::WEATHER_FIND_TYPE.bytes, 5), None, "mov eax, [rip+...]");
        assert_eq!(steal_len(title::WEATHER_CLEAR_OVERRIDE.bytes, 5), None, "vxorps after sub rsp");
    }

    #[test]
    fn foreign_patches_are_classified() {
        let at = 0x1_4000_1000usize;
        assert_eq!(classify(at, &[0xE9, 0xFB, 0xFF, 0xFF, 0xFF]), Collision::JmpRel32 { target: at });
        assert_eq!(classify(at, &[0xE8, 0x10, 0, 0, 0]), Collision::CallRel32 { target: at + 0x15 });
        assert_eq!(classify(at, &[0xEB, 0x10]), Collision::JmpRel8);
        assert_eq!(classify(at, &[0xFF, 0x25, 0, 0, 0, 0]), Collision::JmpIndirect { slot: at + 6 });
        let mut mov_rax = vec![0x48, 0xB8];
        mov_rax.extend_from_slice(&0x7FF6_1234_5678u64.to_le_bytes());
        mov_rax.extend_from_slice(&[0xFF, 0xE0]);
        assert_eq!(classify(at, &mov_rax), Collision::MovRaxJmp { target: 0x7FF6_1234_5678 });
        let mut mov_r11 = vec![0x49, 0xBB];
        mov_r11.extend_from_slice(&0x1234u64.to_le_bytes());
        mov_r11.extend_from_slice(&[0x41, 0xFF, 0xE3]);
        assert_eq!(classify(at, &mov_r11), Collision::MovR11Jmp { target: 0x1234 });
        assert_eq!(classify(at, &[0x68, 0x78, 0x56, 0x34, 0x12, 0xC3]), Collision::PushRet { target: 0x1234_5678 });
        assert_eq!(classify(at, &[0xCC, 0x57]), Collision::Int3);
        assert_eq!(classify(at, title::COMMIT_RENDERED_FRAME.bytes), Collision::Unknown);
        assert_eq!(Collision::JmpRel32 { target: 0x10 }.to_string(), "jmp rel32 -> 0x10");
    }

    #[test]
    fn thunk_layout_and_unwind_data() {
        let code = build_thunk(0x1122_3344_5566_7788, &[0x56, 0x57], 0xAABB);
        assert_eq!(code.len(), THUNK_HEAD + 2 + 14);
        assert_eq!(&code[..PROLOG_LEN as usize - 7], &[0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53]);
        assert_eq!(&code[93..101], &0x1122_3344_5566_7788u64.to_le_bytes(), "callback imm64");
        assert_eq!(&code[THUNK_HEAD..THUNK_HEAD + 2], &[0x56, 0x57], "stolen bytes");
        assert_eq!(&code[code.len() - 8..], &0xAABBu64.to_le_bytes());
        let u = unwind_info();
        assert_eq!(u[..4], [1, 18, 9, 0]);
        assert_eq!(u[4..6], [18, 1], "UWOP_ALLOC_LARGE at the end of sub rsp");
        assert_eq!(u[6..8], [18, 0], "0x90 / 8");
        assert_eq!(u[20..22], [1, 0], "push rax is the first instruction");
    }

    static C1_CALLS: AtomicU64 = AtomicU64::new(0);
    static C1_RCX: AtomicU64 = AtomicU64::new(0);
    static C1_RDX: AtomicU64 = AtomicU64::new(0);
    static C1_ENTRY_ALIGN: AtomicU64 = AtomicU64::new(99);
    static C1_WALK_OK: AtomicBool = AtomicBool::new(false);
    static C1_THUNK_FOUND: AtomicBool = AtomicBool::new(false);

    /// Return addresses of the calling frames, unwound exactly like the
    /// exception dispatcher does it (`RtlLookupFunctionEntry` +
    /// `RtlVirtualUnwind`; a frame without unwind data is a leaf).
    #[inline(never)]
    fn unwind_rips(max: usize) -> Vec<u64> {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            RtlCaptureContext, RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
        };
        let mut out = Vec::new();
        let mut aligned = Context16::zeroed();
        let ctx = &mut aligned.0;
        // SAFETY: a 16-byte aligned CONTEXT filled by the OS; each step only
        // reads the current thread's own stack.
        unsafe {
            RtlCaptureContext(&mut *ctx);
            for _ in 0..max {
                let mut image_base = 0u64;
                let entry = RtlLookupFunctionEntry(ctx.Rip, &mut image_base, std::ptr::null_mut());
                if entry.is_null() {
                    ctx.Rip = (ctx.Rsp as *const u64).read();
                    ctx.Rsp += 8;
                } else {
                    let mut data = std::ptr::null_mut();
                    let mut frame = 0u64;
                    RtlVirtualUnwind(
                        UNW_FLAG_NHANDLER,
                        image_base,
                        ctx.Rip,
                        entry,
                        &mut *ctx,
                        &mut data,
                        &mut frame,
                        std::ptr::null_mut(),
                    );
                }
                if ctx.Rip == 0 {
                    break;
                }
                out.push(ctx.Rip);
            }
        }
        out
    }

    #[inline(never)]
    fn burn_floats() -> f64 {
        std::hint::black_box((1..64).map(|i| (f64::from(i)).sqrt().sin()).sum::<f64>())
    }

    unsafe extern "system" fn add_hundred(regs: *mut Regs) {
        // SAFETY: the thunk passes its live register block.
        let r = unsafe { &mut *regs };
        C1_RCX.store(r.rcx, Ordering::SeqCst);
        C1_RDX.store(r.rdx, Ordering::SeqCst);
        C1_ENTRY_ALIGN.store(r.entry_rsp % 16, Ordering::SeqCst);
        r.rcx += 100;
        burn_floats();
        // The registered unwind data must lead the exception dispatcher's
        // unwinder through the thunk back to the hooked function's caller.
        let rips = unwind_rips(8);
        C1_THUNK_FOUND.store(rips.len() >= 2, Ordering::SeqCst);
        C1_WALK_OK.store(rips.contains(&r.ret), Ordering::SeqCst);
        C1_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn entry_detour_runs_callback_then_original_with_changed_arguments() {
        let f = exec(&commit_like());
        // SAFETY: the code implements `fn(u64, u64) -> u64` (win64).
        let call: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(f) };
        assert_eq!(call(5, 7), 12);
        // SAFETY: test function with the verified prologue; static callback.
        let hook = unsafe { install(f, title::COMMIT_RENDERED_FRAME.bytes, add_hundred) }.unwrap();
        assert_eq!(hook.stolen, 9);
        assert!(hook.unwind_registered);
        assert!((hook.thunk as i64 - f as i64).unsigned_abs() < 0x8000_0000);
        assert_eq!(mem::read::<1>(f).unwrap(), [0xE9]);
        assert_eq!(mem::read::<4>(f + 5).unwrap(), [0xCC; 4], "rest of the stolen bytes");
        assert_eq!(call(5, 7), 112);
        assert_eq!(call(1, 1), 102);
        assert_eq!(C1_CALLS.load(Ordering::SeqCst), 2);
        assert_eq!((C1_RCX.load(Ordering::SeqCst), C1_RDX.load(Ordering::SeqCst)), (1, 1));
        assert_eq!(C1_ENTRY_ALIGN.load(Ordering::SeqCst), 8, "ABI entry alignment seen by the callback");
        assert!(C1_THUNK_FOUND.load(Ordering::SeqCst));
        assert!(C1_WALK_OK.load(Ordering::SeqCst), "unwinding through the thunk reaches the caller");
        // Hooking the same entry again is a collision with ourselves.
        // SAFETY: as above.
        let again = unsafe { install(f, title::COMMIT_RENDERED_FRAME.bytes, add_hundred) };
        assert!(matches!(again, Err(HookError::Collision(Collision::JmpRel32 { target })) if target == hook.thunk));
    }

    static C2_CALLS: AtomicU64 = AtomicU64::new(0);
    unsafe extern "system" fn clobber_floats(_regs: *mut Regs) {
        burn_floats();
        C2_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn float_arguments_survive_the_callback() {
        let f = exec(&update_all_like());
        // SAFETY: the code implements `fn(u64, f32, f32, f32) -> f32` (win64).
        let call: extern "system" fn(u64, f32, f32, f32) -> f32 = unsafe { std::mem::transmute(f) };
        assert_eq!(call(0, 1.5, 2.25, 4.0), 7.75);
        // SAFETY: test function with the verified prologue; static callback.
        let hook = unsafe { install(f, title::SCR_THREAD_UPDATE_ALL.bytes, clobber_floats) }.unwrap();
        assert_eq!(hook.stolen, 5);
        assert_eq!(call(0, 1.5, 2.25, 4.0), 7.75);
        assert_eq!(call(9, -3.0, 0.5, 0.25), -2.25);
        assert_eq!(C2_CALLS.load(Ordering::SeqCst), 2);
    }

    static C3_CALLS: AtomicU64 = AtomicU64::new(0);
    unsafe extern "system" fn count_only(regs: *mut Regs) {
        // SAFETY: live register block.
        unsafe { (*regs).rcx += 100 };
        C3_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn hook_installs_safely_while_another_thread_hammers_the_function() {
        let f = exec(&commit_like());
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let worker = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                // SAFETY: as in the test above.
                let call: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(f) };
                let (mut before, mut after) = (0u64, 0u64);
                while !stop.load(Ordering::Relaxed) {
                    match call(2, 3) {
                        5 => before += 1,
                        105 => after += 1,
                        other => panic!("corrupted call result {other}"),
                    }
                }
                (before, after)
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        // SAFETY: test function with the verified prologue; static callback.
        unsafe { install(f, title::COMMIT_RENDERED_FRAME.bytes, count_only) }.unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        stop.store(true, Ordering::Relaxed);
        let (before, after) = worker.join().unwrap();
        assert!(before > 0 && after > 0, "{before} / {after}");
        assert_eq!(C3_CALLS.load(Ordering::SeqCst), after);
    }

    #[test]
    fn thread_contexts_are_16_byte_aligned() {
        // The reason for the wrapper: the plain struct is only 8-aligned.
        assert!(std::mem::align_of::<CONTEXT>() < 16);
        assert_eq!(std::mem::align_of::<Context16>(), 16);
        assert_eq!(std::mem::size_of::<Context16>(), std::mem::size_of::<CONTEXT>().next_multiple_of(16));
        // A stopped thread's registers can be read into it.
        let t = std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(300)));
        let mut c = Context16::zeroed();
        let ok = {
            let _one = SUSPENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let threads = other_threads().unwrap();
            assert!(!threads.is_empty());
            let (_, h) = threads[0];
            c.0.ContextFlags = CONTEXT_CONTROL_AMD64;
            // SAFETY: a thread of this process, an aligned out-buffer; it is
            // resumed right after the read (nothing allocates in between);
            // the handles came from `other_threads`.
            unsafe {
                SuspendThread(h);
                let ok = GetThreadContext(h, &mut c.0) != 0;
                ResumeThread(h);
                for (_, h) in threads {
                    CloseHandle(h);
                }
                ok
            }
        };
        assert!(ok && c.0.Rip != 0 && c.0.Rsp.is_multiple_of(8), "rip {:#x} rsp {:#x}", c.0.Rip, c.0.Rsp);
        t.join().unwrap();
    }

    #[test]
    fn the_entry_is_compared_again_while_the_threads_are_stopped() {
        let f = exec(&commit_like());
        let verified = title::COMMIT_RENDERED_FRAME.bytes;
        let patch = [0xCCu8; 5];
        // The caller verified bytes that are no longer there (another tool
        // wrote its jump in between): refused, nothing written.
        let mut seen_by_caller = verified.to_vec();
        seen_by_caller[0] = 0xE9;
        assert_eq!(patch_code(f, &patch, &seen_by_caller), Err(HookError::Changed));
        assert_eq!(mem::read::<5>(f).unwrap()[..], verified[..5]);
        // Unchanged entry: written, and the page is execute-read again.
        assert_eq!(patch_code(f, &patch, verified), Ok(()));
        assert_eq!(mem::read::<5>(f).unwrap(), patch);
        assert!(mem::query(f).is_some_and(|r| r.executable && !r.writable));
    }

    #[test]
    fn foreign_or_different_code_is_refused_untouched() {
        let mut code = vec![0xE9, 0x10, 0x00, 0x00, 0x00];
        code.extend_from_slice(&[0x90; 16]);
        let f = exec(&code);
        // SAFETY: we only read and compare; nothing is patched on refusal.
        let r = unsafe { install(f, title::COMMIT_RENDERED_FRAME.bytes, count_only) };
        assert_eq!(r, Err(HookError::Collision(Collision::JmpRel32 { target: f + 0x15 })));
        assert_eq!(mem::read::<5>(f).unwrap(), [0xE9, 0x10, 0, 0, 0]);
        let g = exec(&[0x48, 0x89, 0x5C, 0x24, 0x08, 0xC3, 0, 0, 0, 0, 0, 0, 0, 0]);
        // SAFETY: as above.
        let r = unsafe { install(g, title::COMMIT_RENDERED_FRAME.bytes, count_only) };
        assert_eq!(r, Err(HookError::Mismatch));
    }

    #[test]
    fn alloc_exec_near_and_strict_patch_code_enforce_wx() {
        let near = alloc_exec_near_and_strict_patch_code_enforce_wx as *const () as usize;
        assert_eq!(alloc_exec_near(near, &[]), Err(HookError::NoMemory));
        // `mov eax, 42; ret`
        let original = [0xB8u8, 42, 0, 0, 0, 0xC3];
        let p = alloc_exec_near(near, &original).unwrap();
        assert!((p as i64 - near as i64).unsigned_abs() < 0x8000_0000);
        assert!(mem::query(p).is_some_and(|r| r.executable && !r.writable));
        // SAFETY: `p` holds `mov eax, 42; ret` (win64 `fn() -> u32`).
        let call: extern "system" fn() -> u32 = unsafe { std::mem::transmute(p) };
        assert_eq!(call(), 42);
        // Patch to `mov eax, 7; ret` with `allow_entry_rip = false`.
        let replacement = [0xB8u8, 7, 0, 0, 0];
        assert_eq!(patch_code_checked(p, &replacement, &original, false), Ok(()));
        assert!(mem::query(p).is_some_and(|r| r.executable && !r.writable));
        assert_eq!(call(), 7);
        // Reject replacement longer than expected without touching memory.
        assert_eq!(patch_code_checked(p, &[0x90; 7], &original, false), Err(HookError::Mismatch));
        assert_eq!(call(), 7);
    }

    #[test]
    fn unwind_table_covers_entire_thunk_including_stolen_prologue_and_tail_jmp() {
        use windows_sys::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;

        // Verify stolen_unwind_info on both real title prologues.
        let commit_stolen = &title::COMMIT_RENDERED_FRAME.bytes[..steal_len(title::COMMIT_RENDERED_FRAME.bytes, 5).unwrap()];
        let u_commit = stolen_unwind_info(commit_stolen).unwrap();
        assert_eq!(u_commit[0], 1); // version 1
        assert_eq!(u_commit[1], 9); // push rsi (1) + push rdi (1) + sub rsp, 0xF8 (7)
        assert_eq!(u_commit[2], 4); // ALLOC_LARGE (2 slots) + PUSH rdi + PUSH rsi

        let scr_stolen = &title::SCR_THREAD_UPDATE_ALL.bytes[..steal_len(title::SCR_THREAD_UPDATE_ALL.bytes, 5).unwrap()];
        let u_scr = stolen_unwind_info(scr_stolen).unwrap();
        assert_eq!(u_scr[0], 1);
        assert_eq!(u_scr[1], 5); // push r15 (2) + push r14 (2) + push rsi (1)
        assert_eq!(u_scr[2], 3); // 3 PUSH_NONVOL codes

        // Install a real hook and confirm Windows' RtlLookupFunctionEntry resolves
        // every part of the thunk: head, stolen bytes, and final `jmp [rip+0]`.
        let f = exec(&commit_like());
        // SAFETY: synthetic function matching COMMIT_RENDERED_FRAME prologue.
        let h = unsafe { install(f, title::COMMIT_RENDERED_FRAME.bytes, count_only) }.unwrap();
        assert!(h.unwind_registered);
        let full_len = THUNK_HEAD + h.stolen + 14;
        for off in [0usize, 18, THUNK_HEAD - 1, THUNK_HEAD, THUNK_HEAD + h.stolen, full_len - 1] {
            let mut img_base = 0u64;
            // SAFETY: lookup of a registered dynamic function table entry.
            let found = unsafe { RtlLookupFunctionEntry((h.thunk + off) as u64, &mut img_base, std::ptr::null_mut()) };
            assert!(!found.is_null(), "missing unwind entry at thunk+{off}");
        }
    }

    #[test]
    fn stolen_unwind_info_rejects_negative_and_unaligned_immediates() {
        // Negative imm8 (`sub rsp, -8` = adds to RSP) and unaligned imm8 (`sub rsp, 4`)
        assert!(stolen_unwind_info(&[0x48, 0x83, 0xEC, 0xF8]).is_none());
        assert!(stolen_unwind_info(&[0x48, 0x83, 0xEC, 0x04]).is_none());
        assert!(stolen_unwind_info(&[0x48, 0x83, 0xEC, 0x00]).is_none());
        // Negative imm32 and unaligned imm32
        assert!(stolen_unwind_info(&[0x48, 0x81, 0xEC, 0xF8, 0xFF, 0xFF, 0xFF]).is_none());
        assert!(stolen_unwind_info(&[0x48, 0x81, 0xEC, 0x04, 0x00, 0x00, 0x00]).is_none());
        // Negative disp8, unaligned disp8, and RSP save (`reg == 4`) in `mov [rsp+d8], r64`
        assert!(stolen_unwind_info(&[0x48, 0x89, 0x5C, 0x24, 0xF8]).is_none());
        assert!(stolen_unwind_info(&[0x48, 0x89, 0x5C, 0x24, 0x04]).is_none());
        assert!(stolen_unwind_info(&[0x48, 0x89, 0x64, 0x24, 0x08]).is_none());
        // `push rsp` (0x54) and REX-without-B `push rsp` (0x40 0x54) are illegal UWOP_PUSH_NONVOL,
        // while `push r12` (0x41 0x54, reg = 12) is valid.
        assert!(stolen_unwind_info(&[0x54]).is_none());
        assert!(stolen_unwind_info(&[0x40, 0x54]).is_none());
        assert!(stolen_unwind_info(&[0x41, 0x54]).is_some());
        // Valid 8-byte aligned positive imm8 and non-RSP mov [rsp+8], rbx still succeed
        assert!(stolen_unwind_info(&[0x48, 0x83, 0xEC, 0x28]).is_some());
        assert!(stolen_unwind_info(&[0x48, 0x89, 0x5C, 0x24, 0x08]).is_some());
    }

    #[test]
    fn stolen_unwind_info_adjusts_save_nonvol_for_subsequent_stack_growth() {
        use windows_sys::Win32::System::Diagnostics::Debug::{RtlVirtualUnwind, UNW_FLAG_NHANDLER};

        // Classic MSVC prolog:
        //   mov [rsp+0x08], rbx   (5 bytes: 48 89 5C 24 08)
        //   push rdi              (1 byte:  57)
        //   sub rsp, 0x20         (4 bytes: 48 83 EC 20)
        // Post-prolog RSP is 0x28 below entry, so [entry_rsp + 0x08] == [final_rsp + 0x30] (scaled = 6).
        // SAVE_NONVOL is promoted to CodeOffset = 10 (prolog end) ahead of ALLOC_SMALL so mid-prolog
        // unwinds skip it while RBX is still unmodified in the register.
        let prolog = [0x48, 0x89, 0x5C, 0x24, 0x08, 0x57, 0x48, 0x83, 0xEC, 0x20];
        let u = stolen_unwind_info(&prolog).unwrap();
        assert_eq!(u[0], 1); // version 1
        assert_eq!(u[1], 10); // prolog size
        assert_eq!(u[2], 4); // SAVE_NONVOL (2) + ALLOC_SMALL (1) + PUSH (1)
        assert_eq!(u[3], 0); // no frame register
        // slot 0..1: SAVE_NONVOL rbx (reg 3) promoted to offset 10, scaled = 0x30 / 8 = 6
        assert_eq!(&u[4..6], &[10, 4 | (3 << 4)]);
        assert_eq!(u16::from_le_bytes([u[6], u[7]]), 0x30 / 8);
        // slot 2: sub rsp, 0x20 at offset 10 -> ALLOC_SMALL (2), info = (32/8 - 1) = 3
        assert_eq!(&u[8..10], &[10, 2 | (3 << 4)]);
        // slot 3: push rdi (reg 7) at offset 6 -> PUSH_NONVOL (0)
        assert_eq!(&u[10..12], &[6, 7 << 4]);

        // Save after `push rdi` and before `sub rsp, 0x20`: offset 0x08 + 0x20 = 0x28 (scaled = 5), promoted to 10.
        let mid = [0x57, 0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x83, 0xEC, 0x20];
        let u_mid = stolen_unwind_info(&mid).unwrap();
        assert_eq!(&u_mid[4..6], &[10, 4 | (3 << 4)]);
        assert_eq!(u16::from_le_bytes([u_mid[6], u_mid[7]]), 0x28 / 8);

        // With `mov rbp, rsp` (`SET_FPREG`), SAVE_NONVOL is relative to RBP (not final RSP) and
        // promoted to SET_FPREG's offset (9) AFTER SET_FPREG:
        //   mov [rsp+0x08], rbx; push rdi; mov rbp, rsp; sub rsp, 0x20 -> 0x08 + 8 = 0x10 (scaled = 2).
        let fp = [0x48, 0x89, 0x5C, 0x24, 0x08, 0x57, 0x48, 0x8B, 0xEC, 0x48, 0x83, 0xEC, 0x20];
        let u_fp = stolen_unwind_info(&fp).unwrap();
        assert_eq!(u_fp[3], 5); // FrameRegister = RBP
        // slots: sub(1) + set_fpreg(1) + save_nonvol(2) + push(1) = 5
        assert_eq!(u_fp[2], 5);
        assert_eq!(&u_fp[4..6], &[13, 2 | (3 << 4)]); // sub rsp, 0x20 at 13
        assert_eq!(&u_fp[6..8], &[9, 3]); // SET_FPREG at 9
        assert_eq!(&u_fp[8..10], &[9, 4 | (3 << 4)]); // SAVE_NONVOL rbx promoted to 9
        assert_eq!(u16::from_le_bytes([u_fp[10], u_fp[11]]), 0x10 / 8);
        assert_eq!(&u_fp[12..14], &[6, 7 << 4]); // PUSH_NONVOL rdi at 6

        // Large stack allocation (> 512 KiB) upgrades SAVE_NONVOL to SAVE_NONVOL_FAR (5) at offset 12.
        let far = [0x48, 0x89, 0x5C, 0x24, 0x08, 0x48, 0x81, 0xEC, 0x00, 0x00, 0x10, 0x00];
        let u_far = stolen_unwind_info(&far).unwrap();
        // SAVE_NONVOL_FAR(3 slots) + ALLOC_LARGE(1MiB -> 3 slots) = 6 slots
        assert_eq!(u_far[2], 6);
        assert_eq!(&u_far[4..6], &[12, 5 | (3 << 4)]);
        let off32 = u32::from_le_bytes([u_far[6], u_far[7], u_far[8], u_far[9]]);
        assert_eq!(off32, 0x0010_0008);

        // Save after `SET_FPREG` + `push` (`RSP` below `RBP`), saving RBP after `SET_FPREG`,
        // and duplicate `SET_FPREG` all fail closed.
        assert!(stolen_unwind_info(&[0x48, 0x8B, 0xEC, 0x57, 0x48, 0x89, 0x5C, 0x24, 0x00]).is_none());
        assert!(stolen_unwind_info(&[0x48, 0x8B, 0xEC, 0x48, 0x89, 0x6C, 0x24, 0x08]).is_none());
        assert!(stolen_unwind_info(&[0x48, 0x8B, 0xEC, 0x48, 0x89, 0xE5]).is_none());

        // End-to-end verification against Windows `ntdll!RtlVirtualUnwind` at every
        // instruction boundary (mid-prolog and post-prolog) for both RSP-based and
        // RBP-frame-pointer prologs (including saving RBP itself before `mov rbp, rsp`).
        #[repr(align(16))]
        struct AlignedBlock([u8; 256]);
        let run_unwind = |unwind_bytes: &[u8], code_len: u32, rip_off: u64, mut ctx: CONTEXT| -> CONTEXT {
            let mut blk = AlignedBlock([0u8; 256]);
            let base = blk.0.as_ptr() as u64;
            let unwind_rva = 0x80u32;
            blk.0[unwind_rva as usize..unwind_rva as usize + unwind_bytes.len()]
                .copy_from_slice(unwind_bytes);
            let rf = IMAGE_RUNTIME_FUNCTION_ENTRY {
                BeginAddress: 0x10,
                EndAddress: 0x10 + code_len + 16,
                Anonymous: IMAGE_RUNTIME_FUNCTION_ENTRY_0 { UnwindInfoAddress: unwind_rva },
            };
            ctx.Rip = base + 0x10 + rip_off;
            let mut handler_data = std::ptr::null_mut();
            let mut establisher = 0u64;
            // SAFETY: synthetic aligned CONTEXT, stack buffer, and UNWIND_INFO in memory.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    base,
                    ctx.Rip,
                    &rf,
                    &mut ctx,
                    &mut handler_data,
                    &mut establisher,
                    std::ptr::null_mut(),
                );
            }
            ctx
        };

        const CALLER_RIP: u64 = 0x0000_7FF7_1234_5678;
        const CALLER_RBX: u64 = 0xBBBB_BBBB_1111_2222;
        const CALLER_RBP: u64 = 0x5555_5555_3333_4444;
        const CALLER_RDI: u64 = 0xDDDD_DDDD_5555_6666;
        const CLOBBERED: u64 = 0xDEAD_BEEF_CAFE_BABE;

        // 1) Classic MSVC prolog without SET_FPREG: unwind at rip = 0, 5, 6, 10 (and body +12).
        let mut stack = [0x9999_9999_9999_9999u64; 32];
        let entry_idx = 20usize;
        stack[entry_idx] = CALLER_RIP;
        let entry_rsp = std::ptr::addr_of!(stack[entry_idx]) as u64;
        // Simulate step-by-step execution:
        // rip=0: entry state
        // rip=5: [entry_rsp+8] = CALLER_RBX
        // rip=6: [entry_rsp-8] = CALLER_RDI, rsp = entry_rsp - 8
        // rip=10/12: rsp = entry_rsp - 0x28, live RBX & RDI clobbered in body
        for &(rip_off, rsp_delta, saved_rbx, pushed_rdi, clobber_body) in &[
            (0u64, 0u64, false, false, false),
            (5, 0, true, false, false),
            (6, 8, true, true, false),
            (10, 0x28, true, true, true),
            (12, 0x28, true, true, true),
        ] {
            stack.fill(0x9999_9999_9999_9999);
            stack[entry_idx] = CALLER_RIP;
            if saved_rbx {
                stack[entry_idx + 1] = CALLER_RBX;
            }
            if pushed_rdi {
                stack[entry_idx - 1] = CALLER_RDI;
            }
            // SAFETY: zeroed CONTEXT with registers set explicitly.
            let mut ctx: CONTEXT = unsafe { std::mem::zeroed() };
            ctx.Rsp = entry_rsp - rsp_delta;
            ctx.Rbx = if clobber_body { CLOBBERED } else { CALLER_RBX };
            ctx.Rdi = if clobber_body { CLOBBERED } else { CALLER_RDI };
            let unwound = run_unwind(&u, prolog.len() as u32, rip_off, ctx);
            assert_eq!(unwound.Rip, CALLER_RIP, "classic rip_off={rip_off}");
            assert_eq!(unwound.Rsp, entry_rsp + 8, "classic rip_off={rip_off}");
            assert_eq!(unwound.Rbx, CALLER_RBX, "classic rip_off={rip_off}");
            assert_eq!(unwound.Rdi, CALLER_RDI, "classic rip_off={rip_off}");
        }

        // 2) SET_FPREG prolog saving BOTH RBP and RBX before `mov rbp, rsp`:
        //   0..5:   mov [rsp+0x08], rbp  (48 89 6C 24 08)
        //   5..10:  mov [rsp+0x10], rbx  (48 89 5C 24 10)
        //   10..11: push rdi             (57)
        //   11..14: mov rbp, rsp         (48 8B EC)
        //   14..18: sub rsp, 0x20        (48 83 EC 20)
        let fp_rbp = [
            0x48, 0x89, 0x6C, 0x24, 0x08, 0x48, 0x89, 0x5C, 0x24, 0x10, 0x57, 0x48, 0x8B, 0xEC, 0x48, 0x83,
            0xEC, 0x20,
        ];
        let u_fp_rbp = stolen_unwind_info(&fp_rbp).unwrap();
        for &(rip_off, rsp_delta, has_fp, saved_rbp, saved_rbx, pushed_rdi, clobber_body) in &[
            (0u64, 0u64, false, false, false, false, false),
            (5, 0, false, true, false, false, false),
            (10, 0, false, true, true, false, false),
            (11, 8, false, true, true, true, false),
            (14, 8, true, true, true, true, false),
            (18, 0x28, true, true, true, true, true),
            (20, 0x28, true, true, true, true, true),
        ] {
            stack.fill(0x9999_9999_9999_9999);
            stack[entry_idx] = CALLER_RIP;
            if saved_rbp {
                stack[entry_idx + 1] = CALLER_RBP;
            }
            if saved_rbx {
                stack[entry_idx + 2] = CALLER_RBX;
            }
            if pushed_rdi {
                stack[entry_idx - 1] = CALLER_RDI;
            }
            // SAFETY: zeroed CONTEXT with registers set explicitly.
            let mut ctx: CONTEXT = unsafe { std::mem::zeroed() };
            ctx.Rsp = entry_rsp - rsp_delta;
            ctx.Rbp = if has_fp { entry_rsp - 8 } else { CALLER_RBP };
            ctx.Rbx = if clobber_body { CLOBBERED } else { CALLER_RBX };
            ctx.Rdi = if clobber_body { CLOBBERED } else { CALLER_RDI };
            let unwound = run_unwind(&u_fp_rbp, fp_rbp.len() as u32, rip_off, ctx);
            assert_eq!(unwound.Rip, CALLER_RIP, "fp_rbp rip_off={rip_off}");
            assert_eq!(unwound.Rsp, entry_rsp + 8, "fp_rbp rip_off={rip_off}");
            assert_eq!(unwound.Rbp, CALLER_RBP, "fp_rbp rip_off={rip_off}");
            assert_eq!(unwound.Rbx, CALLER_RBX, "fp_rbp rip_off={rip_off}");
            assert_eq!(unwound.Rdi, CALLER_RDI, "fp_rbp rip_off={rip_off}");
        }
    }
}
