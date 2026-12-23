// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional early-boot title patcher extension slot.
//!
//! Unattended exit-after-run sessions register direct boot before either
//! preparation path can claim the image. Before [`BootPatcher::apply`] is called:
//!
//! 1. Build 1.0.2.1 must pass [`crate::image::verify_build`].
//! 2. If [`BootPatcher::needs_pinned_module`] is true, the DLL must be pinned.
//! 3. Every site in [`BootPatcher::required_sites`] must lie in `title::TEXT`,
//!    must not overlap any of BenchFlight's 29 verified sites, and must match
//!    byte-for-byte in the live image.
//! 4. Every global in [`BootPatcher::required_globals`] must lie in
//!    `title::DATA` and be committed and writable.
//!
//! Code patches go through [`crate::hook::patch_code_checked`] (strict W^X,
//! `allow_entry_rip = false`) and are recorded so a mid-apply error rolls back
//! every code and `.data` write in reverse order.

use std::cell::RefCell;
use std::sync::atomic::AtomicBool;
use std::sync::{Condvar, Mutex};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenThread, THREAD_QUERY_INFORMATION,
};

use crate::hook;
use crate::image::{self, BuildCheck, Image, Memory, Probe, Process, SiteCheck, SiteState};
use crate::mem;
use crate::title::{self, CodeSite, direct};

/// When the title image was claimed and prepared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootTiming {
    /// Inside the port's `*_on_title_mapped` callback, before title code runs.
    PortMappedCallback,
    /// From the worker thread after waiting for the image (fallback path).
    WorkerFallback,
    /// From the one-shot gate on the title's entry point, on the title's own
    /// start-up thread before its first instruction (ports without a
    /// mapped-title callback, #68).
    EntryGate,
}

impl BootTiming {
    pub fn name(self) -> &'static str {
        match self {
            Self::PortMappedCallback => "port_callback",
            Self::WorkerFallback => "worker_fallback",
            Self::EntryGate => "entry_gate",
        }
    }

    /// Whether this timing runs before the title's first instruction.
    pub fn before_title_code(self) -> bool {
        matches!(self, Self::PortMappedCallback | Self::EntryGate)
    }
}

/// Summary returned by [`BootPatcher::apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootOutcome {
    pub patches_applied: usize,
    pub note: String,
}

/// Extension slot for optional early-boot title patches.
pub trait BootPatcher: Send + Sync + 'static {
    fn name(&self) -> &'static str;

    fn requires_mapped_callback(&self) -> bool {
        false
    }

    fn needs_pinned_module(&self) -> bool {
        true
    }

    fn required_sites(&self) -> &'static [CodeSite];

    fn required_globals(&self) -> &'static [(usize, usize)] {
        &[]
    }

    /// Required sites another module may have taken (different bytes or a
    /// hook, never unreadable): the patcher runs without them and reads
    /// [`PatchContext::site_skipped`] to leave out what depends on them.
    fn optional_sites(&self) -> &'static [CodeSite] {
        &[]
    }

    fn apply(&self, ctx: &PatchContext<'_>) -> Result<BootOutcome, String>;
}

pub(crate) fn unattended(config: &virage_model::config::Config) -> bool {
    config.auto_start && config.exit_after_run
}

pub(crate) struct DirectBoot;

impl BootPatcher for DirectBoot {
    fn name(&self) -> &'static str {
        "VIrage direct boot"
    }

    // The writer may already have run on fallback. The file worker also
    // moves a call, so neither install nor rollback is safe on a live title.
    fn requires_mapped_callback(&self) -> bool {
        true
    }

    fn required_sites(&self) -> &'static [CodeSite] {
        &direct::SITES
    }

    fn required_globals(&self) -> &'static [(usize, usize)] {
        &[(direct::START_SCRIPT_SLOT, size_of::<usize>())]
    }

    // LMB 0.8.1 can use the file helper's padding (#126): the file-save
    // pair is then left out and the title's own save writes stay on.
    fn optional_sites(&self) -> &'static [CodeSite] {
        &[direct::FILE_HELPER]
    }

    fn apply(&self, ctx: &PatchContext<'_>) -> Result<BootOutcome, String> {
        ctx.redirect_start_script()?;
        let file_saves = !ctx.site_skipped(direct::FILE_HELPER.name);
        let mut applied = 1; // the start-script writer
        for (site, replacement) in direct::PATCHES {
            if !file_saves && direct::FILE_SAVE_PAIR.contains(&site.name) {
                continue;
            }
            ctx.patch_code(site.rva, site.bytes, replacement)?;
            applied += 1;
        }
        Ok(BootOutcome {
            patches_applied: applied,
            note: if file_saves {
                "front-end, prologue, fade-outs, save loading/writes and HUD skipped".into()
            } else {
                "front-end, prologue, fade-outs, save loading and HUD skipped; the file helper is \
                 taken by another module, so the title's save writes stay on"
                    .into()
            },
        })
    }
}

// Windows x64: compare the low 32 bits of the name (ECX). Return thread
// id zero for refused starts. Tail-jump with all arguments and stack intact.
fn script_filter(original: usize) -> Vec<u8> {
    let mut code = Vec::new();
    for (i, hash) in direct::PROLOGUE_SCRIPTS.iter().enumerate() {
        code.extend([0x81, 0xF9]); // cmp ecx, imm32
        code.extend(hash.to_le_bytes());
        let remaining = direct::PROLOGUE_SCRIPTS.len() - i - 1;
        code.extend([0x74, (remaining * 8 + 12) as u8]); // je refused
    }
    code.extend([0x48, 0xB8]); // mov rax, original
    code.extend(original.to_le_bytes());
    code.extend([0xFF, 0xE0]); // jmp rax
    code.extend([0x31, 0xC0, 0xC3]); // refused: xor eax,eax; ret
    code
}

enum AppliedOp {
    UnpublishedStub(usize),
    Code {
        addr: usize,
        original: Vec<u8>,
        written: Vec<u8>,
    },
    Data {
        addr: usize,
        original: [u8; size_of::<usize>()],
    },
}

/// Scoped patching handle passed to [`BootPatcher::apply`].
///
/// Enforces declared-site bounds, declared-global bounds, `.text`/`.data`
/// section bounds, strict W^X, and records every mutation in one chronological
/// journal so both an `Err` return and an unwinding panic roll back in exact
/// reverse order.
pub struct PatchContext<'a> {
    base: usize,
    timing: BootTiming,
    stop: &'a AtomicBool,
    declared_sites: &'a [CodeSite],
    declared_globals: &'a [(usize, usize)],
    skipped: Vec<&'static str>,
    applied: RefCell<Vec<AppliedOp>>,
}

impl<'a> PatchContext<'a> {
    pub fn base(&self) -> usize {
        self.base
    }

    pub fn timing(&self) -> BootTiming {
        self.timing
    }

    /// Whether the optional site `name` was taken by another module and
    /// must be left alone.
    pub fn site_skipped(&self, name: &str) -> bool {
        self.skipped.contains(&name)
    }

    pub fn stop_flag(&self) -> &'a AtomicBool {
        self.stop
    }

    /// Patches `replacement` over `expected` at `rva` (strict W^X,
    /// `allow_entry_rip = false`).
    ///
    /// Refuses unless `rva..rva + expected.len()` lies inside both
    /// `title::TEXT` and one of the patcher's declared `required_sites()`, and
    /// `replacement.len() <= expected.len()`.
    pub fn patch_code(&self, rva: usize, expected: &[u8], replacement: &[u8]) -> Result<(), String> {
        if expected.is_empty() {
            return Err("boot patch expected bytes cannot be empty".to_owned());
        }
        if replacement.len() > expected.len() {
            return Err(format!(
                "boot patch at rva {rva:#x}: replacement ({} B) exceeds expected ({} B)",
                replacement.len(),
                expected.len()
            ));
        }
        let end = rva
            .checked_add(expected.len())
            .ok_or_else(|| format!("boot patch rva {rva:#x} overflows"))?;
        if rva < title::TEXT.0 || end > title::TEXT.1 {
            return Err(format!(
                "boot patch rva {rva:#x}..{end:#x} lies outside .text ({:#x}..{:#x})",
                title::TEXT.0,
                title::TEXT.1
            ));
        }
        let declared = self.declared_sites.iter().any(|s| {
            s.rva
                .checked_add(s.bytes.len())
                .is_some_and(|s_end| rva >= s.rva && end <= s_end)
        });
        if !declared {
            return Err(format!(
                "boot patch rva {rva:#x}..{end:#x} is not inside any declared required_sites() entry"
            ));
        }
        let addr = self
            .base
            .checked_add(rva)
            .ok_or_else(|| format!("boot patch address {:#x} + {rva:#x} overflows", self.base))?;
        hook::patch_code_checked(addr, replacement, expected, false)
            .map_err(|e| format!("boot patch at rva {rva:#x} failed: {e}"))?;
        if !replacement.is_empty() {
            self.applied.borrow_mut().push(AppliedOp::Code {
                addr,
                original: expected[..replacement.len()].to_vec(),
                written: replacement.to_vec(),
            });
        }
        Ok(())
    }

    /// Allocates read-execute memory (strict W^X) within ±2 GB of
    /// `base + near_rva` containing `code`.
    pub fn alloc_exec_near(&self, near_rva: usize, code: &[u8]) -> Result<usize, String> {
        let near = self
            .base
            .checked_add(near_rva)
            .ok_or_else(|| format!("alloc_exec_near rva {near_rva:#x} overflows"))?;
        hook::alloc_exec_near(near, code)
            .map_err(|e| format!("alloc_exec_near near rva {near_rva:#x} failed: {e}"))
    }

    /// Redirect the sole LEA before the title publishes the slot. The title
    /// still owns initialization, with no polling or competing data write.
    fn redirect_start_script(&self) -> Result<(), String> {
        if !self.timing.before_title_code() {
            return Err("start script writer requires the mapped callback or the entry gate".into());
        }
        let site = direct::START_SCRIPT_WRITER;
        let mut lea: [u8; 7] = site.bytes.try_into().expect("lea rdx,[rip+disp32]");
        let next = self.base.checked_add(site.rva + lea.len()).ok_or("writer overflow")?;
        let disp = i32::from_le_bytes(lea[3..].try_into().unwrap());
        let original = next.checked_add_signed(disp as isize).ok_or("script target overflow")?;
        let stub = self.alloc_exec_near(site.rva, &script_filter(original))?;
        self.applied.borrow_mut().push(AppliedOp::UnpublishedStub(stub));
        let offset = i32::try_from(stub as i128 - next as i128).map_err(|_| "stub out of reach")?;
        lea[3..].copy_from_slice(&offset.to_le_bytes());
        self.patch_code(site.rva, site.bytes, &lea)
    }

    fn data_addr(&self, rva: usize) -> Result<usize, String> {
        let end = rva
            .checked_add(size_of::<usize>())
            .ok_or_else(|| format!("data rva {rva:#x} overflows"))?;
        if rva < title::DATA.0 || end > title::DATA.1 {
            return Err(format!(
                "data rva {rva:#x}..{end:#x} lies outside .data ({:#x}..{:#x})",
                title::DATA.0,
                title::DATA.1
            ));
        }
        self.base
            .checked_add(rva)
            .ok_or_else(|| format!("data address {:#x} + {rva:#x} overflows", self.base))
    }

    /// Fault-free read of a `usize` inside `title::DATA`.
    pub fn read_data_usize(&self, rva: usize) -> Result<usize, String> {
        let addr = self.data_addr(rva)?;
        let mut bytes = [0u8; size_of::<usize>()];
        if !mem::read_into(addr, &mut bytes) {
            return Err(format!("data global at rva {rva:#x} is unreadable"));
        }
        Ok(usize::from_le_bytes(bytes))
    }

    /// Fault-free write of a `usize` inside one of the patcher's declared
    /// `required_globals()` entries (verified inside `title::DATA` and disjoint
    /// from BenchFlight's own globals), recorded for reverse rollback on
    /// mid-apply failure or panic.
    pub fn write_data_usize(&self, rva: usize, value: usize) -> Result<(), String> {
        let end = rva
            .checked_add(size_of::<usize>())
            .ok_or_else(|| format!("data rva {rva:#x} overflows"))?;
        let declared = self.declared_globals.iter().any(|&(g_rva, g_width)| {
            g_rva
                .checked_add(g_width)
                .is_some_and(|g_end| rva >= g_rva && end <= g_end)
        });
        if !declared {
            return Err(format!(
                "data rva {rva:#x}..{end:#x} is not inside any declared required_globals() entry"
            ));
        }
        let addr = self.data_addr(rva)?;
        let prev = self.read_data_usize(rva)?;
        let bytes = value.to_le_bytes();
        if !mem::write_bytes(addr, &bytes) {
            return Err(format!("data global at rva {rva:#x} is not writable"));
        }
        self.applied.borrow_mut().push(AppliedOp::Data {
            addr,
            original: prev.to_le_bytes(),
        });
        Ok(())
    }

    /// Undoes all recorded `.data` and code mutations in exact reverse
    /// chronological order.
    fn rollback(&self) -> Vec<String> {
        let mut errors = Vec::new();
        let ops = std::mem::take(&mut *self.applied.borrow_mut());
        for op in ops.into_iter().rev() {
            match op {
                AppliedOp::UnpublishedStub(addr) => {
                    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
                    // Keep the stub alive if a failed rollback might still reference it.
                    if errors.is_empty() {
                        // SAFETY: fresh allocation, writer restored before title execution.
                        let freed = unsafe { VirtualFree(addr as _, 0, MEM_RELEASE) };
                        if freed == 0 {
                            errors.push("script stub rollback failed".into());
                        }
                    }
                }
                AppliedOp::Data { addr, original } => {
                    if !mem::write_bytes(addr, &original) {
                        errors.push(format!("data rollback at {addr:#x} failed"));
                    }
                }
                AppliedOp::Code {
                    addr,
                    original,
                    written,
                } => {
                    if let Err(e) = hook::patch_code_checked(addr, &original, &written, false) {
                        errors.push(format!("code rollback at {addr:#x} failed: {e}"));
                    }
                }
            }
        }
        errors
    }
}

/// Drops into [`PatchContext::rollback`] if `apply` unwinds via panic.
struct RollbackOnDrop<'a>(&'a PatchContext<'a>, bool);

impl Drop for RollbackOnDrop<'_> {
    fn drop(&mut self) {
        if self.1 {
            let _ = self.0.rollback();
        }
    }
}

/// Result of verifying (and optionally boot-patching) the title image.
#[derive(Clone, Debug)]
pub struct PreparedTitle {
    pub check: BuildCheck,
    pub boot_sites: Vec<SiteCheck>,
    pub outcome: Option<BootOutcome>,
    pub notes: Vec<String>,
}

/// Outcome of a port callback preparation attempt.
#[derive(Clone, Debug)]
pub enum PrepareOutcome {
    /// Image verified (and optional patcher applied) for this base.
    Ready(PreparedTitle),
    /// Transient state (e.g. header mapped before code is ready): NOT cached
    /// as terminal, so a later callback or the worker wait loop can succeed.
    NotReady(String),
    /// Terminal build/patch failure or conflicting image base after `Ready`.
    Failed(String),
}

/// Compact callback dispatch status for `*_on_title_mapped`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackStatus {
    Ready,
    NotReady,
    Failed,
}

enum PrepState {
    Unclaimed,
    Preparing,
    Ready(PreparedTitle),
    Failed(String),
}

enum ClaimStep {
    Claimed(Option<&'static dyn BootPatcher>),
    Settled(PrepareOutcome),
}

struct BootState {
    patcher: Option<&'static dyn BootPatcher>,
    prep: PrepState,
}

/// Process-wide (or test-local) coordinator that serializes `register`,
/// callback claims, and worker claims under one state machine without holding
/// its lock across `verify_and_apply`.
struct PrepCoordinator {
    state: Mutex<BootState>,
    ready: Condvar,
}

struct PreparingPanicGuard<'a> {
    coord: &'a PrepCoordinator,
    armed: bool,
}

impl Drop for PreparingPanicGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.coord.finish_terminal(PrepState::Failed(
                "panic during title preparation".to_owned(),
            ));
        }
    }
}

impl PrepCoordinator {
    const fn new() -> Self {
        Self {
            state: Mutex::new(BootState {
                patcher: None,
                prep: PrepState::Unclaimed,
            }),
            ready: Condvar::new(),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, BootState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn register(&self, patcher: &'static dyn BootPatcher) -> Result<(), &'static str> {
        let mut st = self.lock_state();
        if !matches!(st.prep, PrepState::Unclaimed) {
            return Err("title was already prepared");
        }
        if st.patcher.is_some() {
            return Err("boot patcher already registered");
        }
        st.patcher = Some(patcher);
        Ok(())
    }

    fn active(&self) -> Option<&'static dyn BootPatcher> {
        self.lock_state().patcher
    }

    fn prepared(&self) -> Option<Result<PreparedTitle, String>> {
        match &self.lock_state().prep {
            PrepState::Ready(p) => Some(Ok(p.clone())),
            PrepState::Failed(e) => Some(Err(e.clone())),
            PrepState::Unclaimed | PrepState::Preparing => None,
        }
    }

    fn finish_terminal(&self, next: PrepState) {
        let mut st = self.lock_state();
        st.prep = next;
        self.ready.notify_all();
    }

    fn release_transient(&self) {
        let mut st = self.lock_state();
        if matches!(st.prep, PrepState::Preparing) {
            st.prep = PrepState::Unclaimed;
        }
        self.ready.notify_all();
    }

    /// Waits for any in-flight preparation to finish and either returns the
    /// already-settled state or transitions `Unclaimed -> Preparing` and
    /// returns the registered patcher snapshot.
    fn begin_claim(&self, base: usize) -> ClaimStep {
        let mut st = self.lock_state();
        loop {
            match &st.prep {
                PrepState::Preparing => {
                    st = self
                        .ready
                        .wait(st)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                PrepState::Ready(p) => {
                    if p.check.image.base == base {
                        return ClaimStep::Settled(PrepareOutcome::Ready(p.clone()));
                    }
                    return ClaimStep::Settled(PrepareOutcome::Failed(format!(
                        "title already prepared at {:#x}; refusing conflicting base {base:#x}",
                        p.check.image.base
                    )));
                }
                PrepState::Failed(e) => return ClaimStep::Settled(PrepareOutcome::Failed(e.clone())),
                PrepState::Unclaimed => {
                    st.prep = PrepState::Preparing;
                    return ClaimStep::Claimed(st.patcher);
                }
            }
        }
    }

    fn claim_from_callback(
        &self,
        m: &impl Memory,
        base: usize,
        pinned: bool,
        stop: &AtomicBool,
    ) -> PrepareOutcome {
        let patcher = match self.begin_claim(base) {
            ClaimStep::Claimed(p) => p,
            ClaimStep::Settled(existing) => return existing,
        };
        let mut guard = PreparingPanicGuard {
            coord: self,
            armed: true,
        };
        let img = match image::probe_hint(m, base) {
            Probe::Found(img) => img,
            Probe::HeaderOnly(b) => {
                guard.armed = false;
                self.release_transient();
                return PrepareOutcome::NotReady(format!(
                    "title header at {b:#x} is mapped but build {} code is not ready yet",
                    title::BUILD_NAME
                ));
            }
            Probe::NotFound => {
                guard.armed = false;
                self.release_transient();
                return PrepareOutcome::NotReady(format!(
                    "title image at {base:#x} does not match build {} yet",
                    title::BUILD_NAME
                ));
            }
        };
        match verify_and_apply(m, img, BootTiming::PortMappedCallback, pinned, stop, patcher) {
            Ok(prep) => {
                guard.armed = false;
                self.finish_terminal(PrepState::Ready(prep.clone()));
                PrepareOutcome::Ready(prep)
            }
            Err(err) => {
                guard.armed = false;
                self.finish_terminal(PrepState::Failed(err.clone()));
                PrepareOutcome::Failed(err)
            }
        }
    }

    fn claim_discovered(
        &self,
        m: &impl Memory,
        img: Image,
        timing: BootTiming,
        pinned: bool,
        stop: &AtomicBool,
    ) -> Result<PreparedTitle, String> {
        let patcher = match self.begin_claim(img.base) {
            ClaimStep::Claimed(p) => p,
            ClaimStep::Settled(PrepareOutcome::Ready(p)) => return Ok(p),
            ClaimStep::Settled(PrepareOutcome::Failed(e) | PrepareOutcome::NotReady(e)) => {
                return Err(e);
            }
        };
        let mut guard = PreparingPanicGuard {
            coord: self,
            armed: true,
        };
        match verify_and_apply(m, img, timing, pinned, stop, patcher) {
            Ok(prep) => {
                guard.armed = false;
                self.finish_terminal(PrepState::Ready(prep.clone()));
                Ok(prep)
            }
            Err(err) => {
                guard.armed = false;
                self.finish_terminal(PrepState::Failed(err.clone()));
                Err(err)
            }
        }
    }
}

static COORD: PrepCoordinator = PrepCoordinator::new();

/// Registers the process-wide optional [`BootPatcher`]. Succeeds at most once
/// and must be called before title preparation begins.
pub fn register(patcher: &'static dyn BootPatcher) -> Result<(), &'static str> {
    COORD.register(patcher)
}

/// Returns the registered [`BootPatcher`], if any.
pub fn active() -> Option<&'static dyn BootPatcher> {
    COORD.active()
}

/// Returns the terminal preparation outcome once preparation has settled
/// (`None` while unclaimed or still in flight).
pub fn prepared() -> Option<Result<PreparedTitle, String>> {
    COORD.prepared()
}

/// All 29 verified code sites owned by BenchFlight (hooked, called, identity
/// anchors, settings reader and start-up skip).
fn benchflight_sites() -> impl Iterator<Item = CodeSite> {
    [title::COMMIT_RENDERED_FRAME, title::SCR_THREAD_UPDATE_ALL]
        .into_iter()
        .chain(title::CALLED_SITES)
        .chain(title::ANCHORS)
        .chain(title::settings::SITES)
        .chain(title::startup::SITES)
}

/// All `.data` globals owned/read by BenchFlight (core, settings, start-up).
fn benchflight_globals() -> impl Iterator<Item = (usize, usize)> {
    title::DATA_GLOBALS
        .into_iter()
        .chain(title::settings::GLOBALS)
        .chain(title::startup::GLOBALS)
}

/// Verifies `image` against build 1.0.2.1 and, if `patcher` is `Some`,
/// validates all declared sites and globals before applying it (rolling back
/// on mid-apply error).
pub fn verify_and_apply(
    m: &impl Memory,
    image: Image,
    timing: BootTiming,
    pinned: bool,
    stop: &AtomicBool,
    patcher: Option<&dyn BootPatcher>,
) -> Result<PreparedTitle, String> {
    let check = image::verify_build(m, image);
    if !check.verified() {
        return Err(format!("build check failed: {}", check.problems().join("; ")));
    }
    let Some(patcher) = patcher else {
        return Ok(PreparedTitle {
            check,
            boot_sites: Vec::new(),
            outcome: None,
            notes: Vec::new(),
        });
    };
    if !timing.before_title_code() && patcher.requires_mapped_callback() {
        return Ok(PreparedTitle {
            check,
            boot_sites: Vec::new(),
            outcome: None,
            notes: vec![format!("{} skipped: no early mapped callback", patcher.name())],
        });
    }
    if patcher.needs_pinned_module() && !pinned {
        return Err(format!(
            "boot patcher '{}' requires a pinned module; refusing to patch",
            patcher.name()
        ));
    }
    let required_sites = patcher.required_sites();
    for s in required_sites {
        let s_end = s.rva.checked_add(s.bytes.len()).ok_or_else(|| {
            format!(
                "boot patcher '{}': site '{}' rva {:#x} overflows",
                patcher.name(),
                s.name,
                s.rva
            )
        })?;
        if s.bytes.is_empty() || s.rva < title::TEXT.0 || s_end > title::TEXT.1 {
            return Err(format!(
                "boot patcher '{}': site '{}' ({:#x}..{:#x}) lies outside .text",
                patcher.name(),
                s.name,
                s.rva,
                s_end
            ));
        }
        for bf in benchflight_sites() {
            let bf_end = bf.rva + bf.bytes.len();
            if s.rva < bf_end && bf.rva < s_end {
                return Err(format!(
                    "boot patcher '{}': site '{}' ({:#x}..{:#x}) overlaps BenchFlight site '{}' ({:#x}..{:#x})",
                    patcher.name(),
                    s.name,
                    s.rva,
                    s_end,
                    bf.name,
                    bf.rva,
                    bf_end
                ));
            }
        }
    }
    let base = check.image.base;
    let boot_sites = image::check_sites(m, base, required_sites.iter().copied());
    let optional = patcher.optional_sites();
    let taken = |s: &SiteCheck| {
        matches!(s.state, SiteState::Mismatch | SiteState::Hooked(_))
            && optional.iter().any(|o| o.rva == s.rva && o.name == s.name)
    };
    let skipped: Vec<&'static str> = boot_sites.iter().filter(|s| taken(s)).map(|s| s.name).collect();
    let bad_sites: Vec<String> = boot_sites
        .iter()
        .filter(|s| s.state != SiteState::Ok && !taken(s))
        .map(|s| format!("{} (rva {:#x}): {}", s.name, s.rva, s.state.describe()))
        .collect();
    if !bad_sites.is_empty() {
        return Err(format!(
            "boot patcher '{}' site check failed: {}",
            patcher.name(),
            bad_sites.join("; ")
        ));
    }
    let required_globals = patcher.required_globals();
    for &(rva, width) in required_globals {
        let g_end = rva.checked_add(width).ok_or_else(|| {
            format!(
                "boot patcher '{}': global rva {rva:#x} overflows",
                patcher.name()
            )
        })?;
        if width == 0 || rva < title::DATA.0 || g_end > title::DATA.1 {
            return Err(format!(
                "boot patcher '{}': global {rva:#x}..{g_end:#x} lies outside .data",
                patcher.name()
            ));
        }
        for (bf_rva, bf_width) in benchflight_globals() {
            let bf_end = bf_rva + bf_width;
            if rva < bf_end && bf_rva < g_end {
                return Err(format!(
                    "boot patcher '{}': global {rva:#x}..{g_end:#x} overlaps BenchFlight global {bf_rva:#x}..{bf_end:#x}",
                    patcher.name()
                ));
            }
        }
        let Some(addr) = base.checked_add(rva) else {
            return Err(format!(
                "boot patcher '{}': global address {base:#x} + {rva:#x} overflows",
                patcher.name()
            ));
        };
        if !m.writable(addr, width) {
            return Err(format!(
                "boot patcher '{}': global rva {rva:#x} ({width} B) is not writable",
                patcher.name()
            ));
        }
    }
    let ctx = PatchContext {
        base,
        timing,
        stop,
        declared_sites: required_sites,
        declared_globals: required_globals,
        skipped,
        applied: RefCell::new(Vec::new()),
    };
    let mut rollback_guard = RollbackOnDrop(&ctx, true);
    match patcher.apply(&ctx) {
        Ok(outcome) => {
            rollback_guard.1 = false;
            let summary = if outcome.note.is_empty() {
                format!(
                    "boot ({}): {} applied {} patch(es)",
                    timing.name(),
                    patcher.name(),
                    outcome.patches_applied
                )
            } else {
                format!(
                    "boot ({}): {} applied {} patch(es): {}",
                    timing.name(),
                    patcher.name(),
                    outcome.patches_applied,
                    outcome.note
                )
            };
            let notes = vec![summary];
            Ok(PreparedTitle {
                check,
                boot_sites,
                outcome: Some(outcome),
                notes,
            })
        }
        Err(err) => {
            rollback_guard.1 = false;
            let rb_errors = ctx.rollback();
            if rb_errors.is_empty() {
                Err(format!(
                    "boot patcher '{}' failed (rolled back): {err}",
                    patcher.name()
                ))
            } else {
                Err(format!(
                    "boot patcher '{}' failed: {err} (rollback errors: {})",
                    patcher.name(),
                    rb_errors.join("; ")
                ))
            }
        }
    }
}

/// Claims title preparation from a port's `*_on_title_mapped` callback.
///
/// Transient states (`Probe::HeaderOnly` / `Probe::NotFound`) return
/// [`PrepareOutcome::NotReady`] without poisoning the process-wide state, so a
/// later callback or the worker's `image_wait_s` loop can still succeed.
pub fn claim_from_callback(base: usize) -> PrepareOutcome {
    COORD.claim_from_callback(&Process, base, crate::module_pinned(), &crate::worker::STOP)
}

/// Claims title preparation using an [`Image`] already discovered by the
/// worker (preserving `BaseSource` and `pe` without re-probing).
pub fn claim_discovered(img: Image, timing: BootTiming) -> Result<PreparedTitle, String> {
    COORD.claim_discovered(&Process, img, timing, crate::module_pinned(), &crate::worker::STOP)
}

/// Returns `true` once any thread of this process has its Win32 start address
/// inside `[base, base + size)` (indicating the title's own code has begun
/// executing, so a port that invokes `*_on_title_mapped` would have called it
/// already).
///
/// Privacy by construction: inspects only thread IDs and start addresses of
/// the current process via `TH32CS_SNAPTHREAD` and `NtQueryInformationThread`.
pub fn title_code_running(base: usize, size: usize) -> bool {
    const NTDLL: [u16; 10] = [
        b'n' as u16,
        b't' as u16,
        b'd' as u16,
        b'l' as u16,
        b'l' as u16,
        b'.' as u16,
        b'd' as u16,
        b'l' as u16,
        b'l' as u16,
        0,
    ];
    const THREAD_QUERY_SET_WIN32_START_ADDRESS: u32 = 9;
    type NtQueryInformationThreadFn =
        unsafe extern "system" fn(HANDLE, u32, *mut usize, u32, *mut u32) -> i32;

    let Some(end) = base.checked_add(size) else {
        return false;
    };
    if size == 0 {
        return false;
    }
    // SAFETY: `ntdll.dll` is always mapped in every Win32 process; `GetProcAddress`
    // resolves `NtQueryInformationThread` with its documented signature; thread
    // snapshot and thread handles belong to this process and are closed below.
    unsafe {
        let ntdll = GetModuleHandleW(NTDLL.as_ptr());
        if ntdll.is_null() {
            return false;
        }
        let Some(raw) = GetProcAddress(ntdll, c"NtQueryInformationThread".as_ptr().cast()) else {
            return false;
        };
        let query: NtQueryInformationThreadFn =
            std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQueryInformationThreadFn>(raw);
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let pid = GetCurrentProcessId();
        let mut te: THREADENTRY32 = std::mem::zeroed();
        te.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut found = false;
        let mut ok = Thread32First(snap, &mut te) != 0;
        while ok && !found {
            if te.th32OwnerProcessID == pid {
                // ThreadQuerySetWin32StartAddress needs THREAD_QUERY_INFORMATION; with the
                // limited right the query always fails (#89).
                let h = OpenThread(THREAD_QUERY_INFORMATION, 0, te.th32ThreadID);
                if !h.is_null() {
                    let mut start = 0usize;
                    let status = query(
                        h,
                        THREAD_QUERY_SET_WIN32_START_ADDRESS,
                        &mut start,
                        size_of::<usize>() as u32,
                        std::ptr::null_mut(),
                    );
                    found = status >= 0 && (base..end).contains(&start);
                    CloseHandle(h);
                }
            }
            te.dwSize = size_of::<THREADENTRY32>() as u32;
            ok = Thread32Next(snap, &mut te) != 0;
        }
        CloseHandle(snap);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::BaseSource;
    use crate::image::tests::Reservation;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};

    const PAGE: usize = 0x1000;
    // Unused page-aligned RVAs inside `title::TEXT` and `title::DATA`, well
    // clear of all 29 BenchFlight sites and all verified `.data` globals.
    const TEST_SITE_A_RVA: usize = 0x0001_0000;
    const TEST_SITE_B_RVA: usize = 0x0002_0000;
    const TEST_GLOBAL_RVA: usize = 0x0680_0000;

    const SITE_A_ORIG: &[u8] = &[0x90, 0x90, 0x90, 0x90, 0x90, 0xC3];
    const SITE_A_PATCH: &[u8] = &[0xB8, 0x01, 0x00, 0x00, 0x00];
    const SITE_B_ORIG: &[u8] = &[0x31, 0xC0, 0x90, 0x90, 0x90, 0xC3];

    const TEST_SITES: [CodeSite; 2] = [
        CodeSite {
            name: "test:site-a",
            rva: TEST_SITE_A_RVA,
            bytes: SITE_A_ORIG,
        },
        CodeSite {
            name: "test:site-b",
            rva: TEST_SITE_B_RVA,
            bytes: SITE_B_ORIG,
        },
    ];
    const TEST_GLOBALS: [(usize, usize); 1] = [(TEST_GLOBAL_RVA, size_of::<usize>())];

    fn install_exec_site(r: &Reservation, rva: usize, bytes: &[u8]) {
        r.write(r.base + rva, bytes);
        let page = (r.base + rva) & !(PAGE - 1);
        let mut old = 0;
        // SAFETY: committed page inside our own test reservation.
        assert_ne!(unsafe { VirtualProtect(page as _, PAGE, PAGE_EXECUTE_READ, &mut old) }, 0);
    }

    fn reservation_with_test_sites() -> (Reservation, Image) {
        let r = Reservation::new();
        install_exec_site(&r, TEST_SITE_A_RVA, SITE_A_ORIG);
        install_exec_site(&r, TEST_SITE_B_RVA, SITE_B_ORIG);
        r.write(r.base + TEST_GLOBAL_RVA, &0x1122_3344usize.to_le_bytes());
        let img = Image {
            base: r.base,
            source: BaseSource::PortCallback,
            pe: None,
        };
        (r, img)
    }

    struct GoodPatcher;

    impl BootPatcher for GoodPatcher {
        fn name(&self) -> &'static str {
            "test-good"
        }
        fn required_sites(&self) -> &'static [CodeSite] {
            &TEST_SITES
        }
        fn required_globals(&self) -> &'static [(usize, usize)] {
            &TEST_GLOBALS
        }
        fn apply(&self, ctx: &PatchContext<'_>) -> Result<BootOutcome, String> {
            assert_eq!(ctx.timing(), BootTiming::PortMappedCallback);
            assert!(!ctx.stop_flag().load(std::sync::atomic::Ordering::Relaxed));
            assert_eq!(ctx.read_data_usize(TEST_GLOBAL_RVA)?, 0x1122_3344);
            ctx.patch_code(TEST_SITE_A_RVA, SITE_A_ORIG, SITE_A_PATCH)?;
            let stub = ctx.alloc_exec_near(TEST_SITE_B_RVA, &[0xB8, 0x09, 0x00, 0x00, 0x00, 0xC3])?;
            assert!(mem::query(stub).is_some_and(|m| m.executable && !m.writable));
            ctx.write_data_usize(TEST_GLOBAL_RVA, stub)?;
            // Undeclared RVA and out-of-section writes are refused even inside `apply`.
            assert!(ctx.patch_code(0x0003_0000, &[0x90], &[0xCC]).is_err());
            assert!(ctx.patch_code(TEST_SITE_A_RVA, SITE_A_PATCH, &[0x90; 6]).is_err());
            assert!(ctx.write_data_usize(title::TEXT.0, 0).is_err());
            Ok(BootOutcome {
                patches_applied: 1,
                note: "synthetic boot stub installed".to_owned(),
            })
        }
    }

    #[test]
    fn direct_boot_requires_both_effective_harness_flags() {
        use virage_model::config::Config;
        for auto in [false, true] {
            for exit in [false, true] {
                let mut warnings = Vec::new();
                let mut config = Config::parse(
                    &format!("auto_start = {auto}\nexit_after_run = {exit}"),
                    &mut warnings,
                );
                assert_eq!(unattended(&config), auto && exit);
                config.apply_env(|key| match key {
                    "VIRAGE_AUTO" => Some((!auto).to_string()),
                    "VIRAGE_EXIT" => Some((!exit).to_string()),
                    _ => None,
                }, &mut warnings);
                assert!(warnings.is_empty());
                assert_eq!(unattended(&config), !auto && !exit);
            }
        }
    }

    #[test]
    fn direct_sites_are_bounded_disjoint_and_match_patch_widths() {
        let sites = DirectBoot.required_sites();
        let lengths = [4, 4, 5, 7, 5, 54, 58, 16, 31, 5, 7];
        assert_eq!(sites.len(), lengths.len());
        for (i, s) in sites.iter().enumerate() {
            assert_eq!(s.bytes.len(), lengths[i], "{}", s.name);
            let end = s.rva + s.bytes.len();
            assert!(s.rva >= title::TEXT.0 && end <= title::TEXT.1);
            for other in benchflight_sites().chain(sites[..i].iter().copied()) {
                assert!(end <= other.rva || other.rva + other.bytes.len() <= s.rva);
            }
        }
        for (s, bytes) in direct::PATCHES {
            assert_eq!(bytes.len(), if s.rva == 0x3CE15F0 { 1 } else { s.bytes.len() });
        }
        let slot = direct::START_SCRIPT_SLOT;
        assert!(slot >= title::DATA.0 && slot + 8 <= title::DATA.1);
        assert!(benchflight_globals().all(|(r, n)| r + n <= slot || slot + 8 <= r));
    }

    #[test]
    fn unwinding_restores_the_writer_and_releases_the_unpublished_filter() {
        let r = Reservation::new();
        let site = direct::START_SCRIPT_WRITER;
        install_exec_site(&r, site.rva, site.bytes);
        let writer = r.base + site.rva;
        let stop = AtomicBool::new(false);
        let mut stub = 0;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let ctx = PatchContext {
                base: r.base,
                timing: BootTiming::PortMappedCallback,
                stop: &stop,
                declared_sites: DirectBoot.required_sites(),
                declared_globals: DirectBoot.required_globals(),
                skipped: Vec::new(),
                applied: RefCell::new(Vec::new()),
            };
            let _guard = RollbackOnDrop(&ctx, true);
            ctx.redirect_start_script().unwrap();
            let disp = i32::from_le_bytes(mem::read::<4>(writer + 3).unwrap());
            stub = (writer + 7).checked_add_signed(disp as isize).unwrap();
            panic!("simulated failure after redirecting the writer");
        }));
        assert!(result.is_err());
        assert_ne!(stub, 0);
        assert_eq!(mem::read::<7>(writer).unwrap(), site.bytes);
        assert!(!mem::query(stub).unwrap().executable);
    }

    #[test]
    fn direct_boot_callback_before_worker_with_rewritten_pe_header() {
        // Victory maps a DLL. Model a rewritten entry point with intact title code.
        let mut header = image::tests::synthetic_header();
        let opt = 0x7C + 20;
        header[opt + 16..opt + 20].fill(0);
        assert!(!image::parse_pe(&header).unwrap().is_title());
        let r = Reservation::with_header(&header);
        let stop = AtomicBool::new(false);
        let img = Image { base: r.base, source: BaseSource::PortCallback, pe: None };
        let late = verify_and_apply(&Process, img, BootTiming::WorkerFallback, true, &stop, Some(&DirectBoot)).unwrap();
        assert!(late.outcome.is_none());

        let writer = r.base + direct::START_SCRIPT_WRITER.rva;
        let slot = r.base + direct::START_SCRIPT_SLOT;
        r.write(slot, &123usize.to_le_bytes());
        let tail = [0x31, 0xFF, 0xE8, 0xA0, 0xF9, 0x4F, 0x02];
        r.write(r.base + 0x28D1F59, &tail);
        // Synthetic original returns its second argument (mov rax,rdx; ret).
        r.write(r.base + 0x29DE990, &[0x48, 0x89, 0xD0, 0xC3]);
        for s in direct::SITES {
            r.write(r.base + s.rva, s.bytes);
        }
        let hud = r.base + 0xFDAD31;
        r.write(hud, &[0xCC]);
        let early = || verify_and_apply(&Process, img, BootTiming::PortMappedCallback, true, &stop, Some(&DirectBoot));
        assert!(early().unwrap_err().contains("HUD render"));
        assert_eq!(mem::read::<7>(writer).unwrap(), direct::START_SCRIPT_WRITER.bytes);
        r.write(hud, &[0xE8]);
        for s in direct::SITES {
            let mut old = 0;
            // SAFETY: all sites are committed and populated before sealing shared pages.
            let ok = unsafe { VirtualProtect((r.base + s.rva) as _, s.bytes.len(), PAGE_EXECUTE_READ, &mut old) };
            assert_ne!(ok, 0);
        }
        let coord = PrepCoordinator::new();
        coord.register(&DirectBoot).unwrap();
        let outcome = coord.claim_from_callback(&Process, r.base, true, &stop);
        assert!(matches!(outcome, PrepareOutcome::Ready(_)), "{outcome:?}");
        // The worker must find the result immediately, without a title thread
        // or a second verification of the now-patched sites.
        let prep = coord.prepared().unwrap().unwrap();
        assert_eq!(prep.check.image, img);
        assert_eq!(prep.outcome.unwrap().patches_applied, 11);
        assert!(prep.notes[0].contains("boot (port_callback): VIrage direct boot applied 11 patch(es)"));
        assert_eq!(mem::read_u64(slot), Some(123));
        assert_eq!(mem::read::<7>(r.base + 0x28D1F59), Some(tail));
        assert_eq!(mem::read::<16>(r.base + 0x28D1F49).unwrap(), [
            0xE8, 0xBA, 0xDD, 0xD2, 0x02, 0x84, 0xC0, 0x74, 7, 0x31, 0xC0, 0xE9, 0x95, 0, 0, 0,
        ]);
        let disp = i32::from_le_bytes(mem::read::<4>(writer + 3).unwrap());
        let stub = (writer + 7).checked_add_signed(disp as isize).unwrap();
        assert!(mem::query(stub).is_some_and(|m| m.executable && !m.writable));
        // SAFETY: the installed filter and synthetic original use the Windows x64 ABI.
        let start = unsafe { std::mem::transmute::<usize, extern "C" fn(u64, u64) -> u64>(stub) };
        for hash in direct::PROLOGUE_SCRIPTS {
            assert_eq!(start(u64::from(hash), 42), 0);
        }
        assert_eq!(start(0, 42), 42);
    }

    #[test]
    fn benchflight_site_count_matches_legal_notice_29() {
        assert_eq!(benchflight_sites().count(), 29);
    }

    #[test]
    fn verified_patcher_patches_strict_wx_and_updates_data_global() {
        let (r, img) = reservation_with_test_sites();
        let stop = AtomicBool::new(false);
        let prep = verify_and_apply(
            &Process,
            img,
            BootTiming::PortMappedCallback,
            true,
            &stop,
            Some(&GoodPatcher),
        )
        .unwrap();
        assert!(prep.check.verified());
        assert_eq!(prep.boot_sites.len(), 2);
        assert!(prep.boot_sites.iter().all(|s| s.state == SiteState::Ok));
        assert_eq!(
            prep.outcome,
            Some(BootOutcome {
                patches_applied: 1,
                note: "synthetic boot stub installed".to_owned(),
            })
        );
        assert!(prep.notes[0].contains("port_callback") && prep.notes[0].contains("test-good"));
        // Patched code holds replacement + original trailing byte, and stayed strictly W^X.
        let mut expected_after = SITE_A_PATCH.to_vec();
        expected_after.push(SITE_A_ORIG[5]);
        assert_eq!(mem::read::<6>(r.base + TEST_SITE_A_RVA).unwrap().as_slice(), expected_after.as_slice());
        assert!(mem::query(r.base + TEST_SITE_A_RVA).is_some_and(|m| m.executable && !m.writable));
        // Data global now points to the allocated near-exec stub.
        let stub = mem::read_u64(r.base + TEST_GLOBAL_RVA).unwrap() as usize;
        assert_ne!(stub, 0x1122_3344);
        assert!((stub as i64 - (r.base + TEST_SITE_B_RVA) as i64).unsigned_abs() < 0x8000_0000);
        assert!(mem::query(stub).is_some_and(|m| m.executable && !m.writable));
        assert!(!title_code_running(r.base, title::PE_SIZE_OF_IMAGE as usize));
        assert!(!title_code_running(r.base, 0));
    }

    #[test]
    fn site_mismatch_is_refused_before_apply() {
        let r = Reservation::new();
        install_exec_site(&r, TEST_SITE_A_RVA, SITE_A_ORIG);
        // Place unexpected bytes at site B on a fresh page before verification.
        install_exec_site(&r, TEST_SITE_B_RVA, &[0xCC; 6]);
        r.write(r.base + TEST_GLOBAL_RVA, &0x1122_3344usize.to_le_bytes());
        let img = Image {
            base: r.base,
            source: BaseSource::PortCallback,
            pe: None,
        };
        let stop = AtomicBool::new(false);
        let err = verify_and_apply(
            &Process,
            img,
            BootTiming::WorkerFallback,
            true,
            &stop,
            Some(&GoodPatcher),
        )
        .unwrap_err();
        assert!(err.contains("site check failed") && err.contains("test:site-b"), "{err}");
        // Site A was never touched.
        assert_eq!(mem::read::<6>(r.base + TEST_SITE_A_RVA).unwrap().as_slice(), SITE_A_ORIG);
    }

    #[test]
    fn a_taken_optional_site_is_skipped_and_the_rest_patched() {
        struct OptionalB;
        impl BootPatcher for OptionalB {
            fn name(&self) -> &'static str {
                "test-optional"
            }
            fn required_sites(&self) -> &'static [CodeSite] {
                &TEST_SITES
            }
            fn optional_sites(&self) -> &'static [CodeSite] {
                &TEST_SITES[1..]
            }
            fn apply(&self, ctx: &PatchContext<'_>) -> Result<BootOutcome, String> {
                assert!(ctx.site_skipped(TEST_SITES[1].name));
                assert!(!ctx.site_skipped(TEST_SITES[0].name));
                ctx.patch_code(TEST_SITE_A_RVA, SITE_A_ORIG, SITE_A_PATCH)?;
                Ok(BootOutcome {
                    patches_applied: 1,
                    note: String::new(),
                })
            }
        }
        let r = Reservation::new();
        install_exec_site(&r, TEST_SITE_A_RVA, SITE_A_ORIG);
        // Another module took site B: different bytes.
        install_exec_site(&r, TEST_SITE_B_RVA, &[0xCC; 6]);
        let img = Image {
            base: r.base,
            source: BaseSource::PortCallback,
            pe: None,
        };
        let stop = AtomicBool::new(false);
        let prep =
            verify_and_apply(&Process, img, BootTiming::PortMappedCallback, true, &stop, Some(&OptionalB)).unwrap();
        assert_eq!(prep.outcome.map(|o| o.patches_applied), Some(1));
        assert_eq!(&mem::read::<6>(r.base + TEST_SITE_A_RVA).unwrap()[..SITE_A_PATCH.len()], SITE_A_PATCH);
        // GoodPatcher, with no optional site, still refuses the same image.
        assert!(
            verify_and_apply(&Process, img, BootTiming::WorkerFallback, true, &stop, Some(&GoodPatcher)).is_err()
        );
    }

    #[test]
    fn direct_file_saves_are_the_only_optional_sites() {
        let optional = DirectBoot.optional_sites();
        assert_eq!(optional.len(), 1);
        assert!(direct::FILE_SAVE_PAIR.contains(&optional[0].name));
        // The worker stays required: a changed worker refuses the direct boot.
        assert!(direct::FILE_SAVE_PAIR.iter().all(|n| direct::SITES.iter().any(|s| s.name == *n)));
        assert!(!optional.iter().any(|s| s.name == direct::FILE_SAVE_PAIR[1]));
    }

    #[test]
    fn overlap_with_any_benchflight_site_is_refused() {
        struct OverlapCommitPatcher;
        const OVERLAP_COMMIT: [CodeSite; 1] = [CodeSite {
            name: "test:overlap-commit",
            rva: title::COMMIT_RENDERED_FRAME.rva + 2,
            bytes: &[0x90; 4],
        }];
        impl BootPatcher for OverlapCommitPatcher {
            fn name(&self) -> &'static str {
                "overlap-commit"
            }
            fn required_sites(&self) -> &'static [CodeSite] {
                &OVERLAP_COMMIT
            }
            fn apply(&self, _ctx: &PatchContext<'_>) -> Result<BootOutcome, String> {
                panic!("apply must never run on overlapping site");
            }
        }

        struct OverlapAnchorPatcher;
        const OVERLAP_ANCHOR: [CodeSite; 1] = [CodeSite {
            name: "test:overlap-anchor",
            rva: title::ANCHOR_SCR_BODY.rva,
            bytes: &[0x90; 4],
        }];
        impl BootPatcher for OverlapAnchorPatcher {
            fn name(&self) -> &'static str {
                "overlap-anchor"
            }
            fn required_sites(&self) -> &'static [CodeSite] {
                &OVERLAP_ANCHOR
            }
            fn apply(&self, _ctx: &PatchContext<'_>) -> Result<BootOutcome, String> {
                panic!("apply must never run on overlapping anchor");
            }
        }

        let (_r, img) = reservation_with_test_sites();
        let stop = AtomicBool::new(false);
        let err1 = verify_and_apply(
            &Process,
            img,
            BootTiming::PortMappedCallback,
            true,
            &stop,
            Some(&OverlapCommitPatcher),
        )
        .unwrap_err();
        assert!(err1.contains("overlaps BenchFlight site") && err1.contains("CommitRenderedFrame"), "{err1}");

        let err2 = verify_and_apply(
            &Process,
            img,
            BootTiming::PortMappedCallback,
            true,
            &stop,
            Some(&OverlapAnchorPatcher),
        )
        .unwrap_err();
        assert!(err2.contains("overlaps BenchFlight site") && err2.contains("anchor:scrThread"), "{err2}");
    }

    #[test]
    fn unpinned_module_is_refused_when_patcher_needs_pin() {
        let (r, img) = reservation_with_test_sites();
        let stop = AtomicBool::new(false);
        let err = verify_and_apply(
            &Process,
            img,
            BootTiming::PortMappedCallback,
            false,
            &stop,
            Some(&GoodPatcher),
        )
        .unwrap_err();
        assert!(err.contains("requires a pinned module"), "{err}");
        assert_eq!(mem::read::<6>(r.base + TEST_SITE_A_RVA).unwrap().as_slice(), SITE_A_ORIG);
    }

    #[test]
    fn mid_apply_failure_rolls_back_all_code_and_data_writes_with_wx_intact() {
        struct FailingPatcher;
        impl BootPatcher for FailingPatcher {
            fn name(&self) -> &'static str {
                "test-fail-mid-apply"
            }
            fn required_sites(&self) -> &'static [CodeSite] {
                &TEST_SITES
            }
            fn required_globals(&self) -> &'static [(usize, usize)] {
                &TEST_GLOBALS
            }
            fn apply(&self, ctx: &PatchContext<'_>) -> Result<BootOutcome, String> {
                // Step 1 succeeds: patches site A and mutates the data global.
                ctx.patch_code(TEST_SITE_A_RVA, SITE_A_ORIG, SITE_A_PATCH)?;
                ctx.write_data_usize(TEST_GLOBAL_RVA, 0xDEAD_BEEF)?;
                // Verify mutation took effect before failing step 2.
                assert_eq!(ctx.read_data_usize(TEST_GLOBAL_RVA)?, 0xDEAD_BEEF);
                Err("simulated failure on step 2".to_owned())
            }
        }

        let (r, img) = reservation_with_test_sites();
        let stop = AtomicBool::new(false);
        let err = verify_and_apply(
            &Process,
            img,
            BootTiming::WorkerFallback,
            true,
            &stop,
            Some(&FailingPatcher),
        )
        .unwrap_err();
        assert!(err.contains("rolled back") && err.contains("simulated failure on step 2"), "{err}");
        // Site A is restored byte-for-byte and remains strictly execute-read (W^X).
        assert_eq!(mem::read::<6>(r.base + TEST_SITE_A_RVA).unwrap().as_slice(), SITE_A_ORIG);
        assert!(mem::query(r.base + TEST_SITE_A_RVA).is_some_and(|m| m.executable && !m.writable));
        // Data global is restored to its pre-apply value.
        assert_eq!(mem::read_u64(r.base + TEST_GLOBAL_RVA).unwrap() as usize, 0x1122_3344);
    }

    #[test]
    fn undeclared_and_overlapping_globals_are_refused() {
        struct OverlapGlobalPatcher;
        const OVERLAP_GLOBAL: [(usize, usize); 1] = [(title::DATA_GLOBALS[0].0, 8)];
        impl BootPatcher for OverlapGlobalPatcher {
            fn name(&self) -> &'static str {
                "overlap-global"
            }
            fn required_sites(&self) -> &'static [CodeSite] {
                &TEST_SITES
            }
            fn required_globals(&self) -> &'static [(usize, usize)] {
                &OVERLAP_GLOBAL
            }
            fn apply(&self, _ctx: &PatchContext<'_>) -> Result<BootOutcome, String> {
                panic!("apply must never run on overlapping BenchFlight global");
            }
        }

        struct UndeclaredDataWritePatcher;
        impl BootPatcher for UndeclaredDataWritePatcher {
            fn name(&self) -> &'static str {
                "undeclared-data"
            }
            fn required_sites(&self) -> &'static [CodeSite] {
                &TEST_SITES
            }
            fn required_globals(&self) -> &'static [(usize, usize)] {
                &TEST_GLOBALS
            }
            fn apply(&self, ctx: &PatchContext<'_>) -> Result<BootOutcome, String> {
                // Writing to an undeclared `.data` RVA must be refused.
                ctx.write_data_usize(TEST_GLOBAL_RVA + 0x100, 0xCAFE)?;
                Ok(BootOutcome {
                    patches_applied: 0,
                    note: String::new(),
                })
            }
        }

        let (r, img) = reservation_with_test_sites();
        let stop = AtomicBool::new(false);
        let err1 = verify_and_apply(
            &Process,
            img,
            BootTiming::PortMappedCallback,
            true,
            &stop,
            Some(&OverlapGlobalPatcher),
        )
        .unwrap_err();
        assert!(err1.contains("overlaps BenchFlight global"), "{err1}");

        r.write(r.base + TEST_GLOBAL_RVA + 0x100, &0x5555usize.to_le_bytes());
        let err2 = verify_and_apply(
            &Process,
            img,
            BootTiming::PortMappedCallback,
            true,
            &stop,
            Some(&UndeclaredDataWritePatcher),
        )
        .unwrap_err();
        assert!(err2.contains("not inside any declared required_globals"), "{err2}");
        assert_eq!(mem::read_u64(r.base + TEST_GLOBAL_RVA + 0x100).unwrap() as usize, 0x5555);
    }

    #[test]
    fn panic_during_apply_rolls_back_mixed_data_and_code_in_reverse_order() {
        struct PanickingPatcher;
        impl BootPatcher for PanickingPatcher {
            fn name(&self) -> &'static str {
                "test-panic"
            }
            fn required_sites(&self) -> &'static [CodeSite] {
                &TEST_SITES
            }
            fn required_globals(&self) -> &'static [(usize, usize)] {
                &TEST_GLOBALS
            }
            fn apply(&self, ctx: &PatchContext<'_>) -> Result<BootOutcome, String> {
                // Interleaved Data -> Code -> Data mutations.
                ctx.write_data_usize(TEST_GLOBAL_RVA, 0xAAAA_AAAA)?;
                ctx.patch_code(TEST_SITE_A_RVA, SITE_A_ORIG, SITE_A_PATCH)?;
                ctx.write_data_usize(TEST_GLOBAL_RVA, 0xBBBB_BBBB)?;
                panic!("simulated panic mid-apply");
            }
        }

        let (r, img) = reservation_with_test_sites();
        let stop = AtomicBool::new(false);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = verify_and_apply(
                &Process,
                img,
                BootTiming::PortMappedCallback,
                true,
                &stop,
                Some(&PanickingPatcher),
            );
        }));
        assert!(panicked.is_err());
        // Both code and interleaved data writes were rolled back cleanly.
        assert_eq!(mem::read::<6>(r.base + TEST_SITE_A_RVA).unwrap().as_slice(), SITE_A_ORIG);
        assert!(mem::query(r.base + TEST_SITE_A_RVA).is_some_and(|m| m.executable && !m.writable));
        assert_eq!(mem::read_u64(r.base + TEST_GLOBAL_RVA).unwrap() as usize, 0x1122_3344);
    }

    #[test]
    fn coordinator_transient_not_ready_does_not_poison_and_rejects_conflicting_base() {
        let coord = PrepCoordinator::new();
        let stop = AtomicBool::new(false);

        // 1. Transient NotFound / HeaderOnly from an early callback leaves state Unclaimed.
        let r = Reservation::new();
        // Zero out anchor bytes so `probe_hint` sees `NotFound` / `HeaderOnly`.
        let r_unready = r.base + 0x1000;
        let out = coord.claim_from_callback(&Process, r_unready, true, &stop);
        assert!(matches!(out, PrepareOutcome::NotReady(_)), "{out:?}");
        assert!(coord.prepared().is_none(), "transient callback must not cache terminal Err");
        drop(r);

        // Registering a patcher still works because state returned to Unclaimed.
        struct FallbackPatcher;
        impl BootPatcher for FallbackPatcher {
            fn name(&self) -> &'static str {
                "test-fallback"
            }
            fn required_sites(&self) -> &'static [CodeSite] {
                &TEST_SITES
            }
            fn required_globals(&self) -> &'static [(usize, usize)] {
                &TEST_GLOBALS
            }
            fn apply(&self, ctx: &PatchContext<'_>) -> Result<BootOutcome, String> {
                assert_eq!(ctx.timing(), BootTiming::WorkerFallback);
                Ok(BootOutcome {
                    patches_applied: 0,
                    note: "fallback ok".to_owned(),
                })
            }
        }
        static FALLBACK: FallbackPatcher = FallbackPatcher;
        assert!(coord.register(&FALLBACK).is_ok());
        assert!(coord.register(&FALLBACK).is_err(), "second register refused");

        // 2. Discovered AnchorScan image (pe = None) prepares cleanly without re-probing.
        let (r2, mut img) = reservation_with_test_sites();
        img.source = BaseSource::AnchorScan;
        let prep = coord
            .claim_discovered(&Process, img, BootTiming::WorkerFallback, true, &stop)
            .unwrap();
        assert_eq!(prep.check.image.source, BaseSource::AnchorScan);
        assert!(coord.prepared().is_some_and(|res| res.is_ok()));
        assert!(coord.register(&FALLBACK).is_err(), "register after prepare refused");

        // 3. Same base returns Ready; conflicting base returns Failed.
        assert!(matches!(
            coord.claim_from_callback(&Process, r2.base, true, &stop),
            PrepareOutcome::Ready(_)
        ));
        assert!(matches!(
            coord.claim_from_callback(&Process, r2.base + 0x10000, true, &stop),
            PrepareOutcome::Failed(_)
        ));
    }
}
