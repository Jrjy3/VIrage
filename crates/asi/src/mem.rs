// SPDX-License-Identifier: GPL-3.0-or-later
//! Fault-free memory access. Every read of title objects that might have been
//! freed (entities, pools, components) goes through `ReadProcessMemory` on
//! our own process: a stale pointer yields `None` instead of an access
//! violation. Only `.data` globals of the verified image are accessed
//! directly (they live as long as the image).

use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_FREE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Plausible user-mode pointer (canonical, above the null region, aligned).
pub fn ptr_ok(p: u64) -> bool {
    ptr_ok_align(p, 8)
}

/// Like [`ptr_ok`] with an explicit alignment (a power of two).
pub fn ptr_ok_align(p: u64, align: u64) -> bool {
    p >= 0x1_0000 && (p >> 47) == 0 && p & (align - 1) == 0
}

/// Copies `bytes` to `addr` if the whole range is committed and writable;
/// `false` (nothing written) otherwise. Used for title heap objects whose
/// lifetime BenchFlight does not control.
pub fn write_bytes(addr: usize, bytes: &[u8]) -> bool {
    if addr == 0 || addr.checked_add(bytes.len()).is_none() || !range_writable(addr, bytes.len()) {
        return false;
    }
    let mut written = 0usize;
    // SAFETY: the range was just checked to be committed and writable; the
    // OS copies from our borrowed slice and reports partial failure.
    let ok = unsafe {
        WriteProcessMemory(GetCurrentProcess(), addr as _, bytes.as_ptr().cast(), bytes.len(), &mut written)
    };
    ok != 0 && written == bytes.len()
}

/// Copies `buf.len()` bytes from `addr`; `false` if any byte is unreadable.
pub fn read_into(addr: usize, buf: &mut [u8]) -> bool {
    if addr == 0 || addr.checked_add(buf.len()).is_none() {
        return false;
    }
    let mut read = 0usize;
    // SAFETY: the OS copies into our exclusively borrowed buffer of exactly
    // `buf.len()` bytes and reports failure for unmapped source pages.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), addr as _, buf.as_mut_ptr().cast(), buf.len(), &mut read)
    };
    ok != 0 && read == buf.len()
}

pub fn read<const N: usize>(addr: usize) -> Option<[u8; N]> {
    let mut b = [0u8; N];
    read_into(addr, &mut b).then_some(b)
}

pub fn read_u8(addr: usize) -> Option<u8> {
    read::<1>(addr).map(|b| b[0])
}

pub fn read_u16(addr: usize) -> Option<u16> {
    read(addr).map(u16::from_le_bytes)
}

pub fn read_u32(addr: usize) -> Option<u32> {
    read(addr).map(u32::from_le_bytes)
}

pub fn read_u64(addr: usize) -> Option<u64> {
    read(addr).map(u64::from_le_bytes)
}

pub fn read_vec4(addr: usize) -> Option<[f32; 4]> {
    let b: [u8; 16] = read(addr)?;
    Some(std::array::from_fn(|i| f32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]])))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub base: usize,
    pub alloc_base: usize,
    pub size: usize,
    pub readable: bool,
    pub writable: bool,
    pub executable: bool,
    /// Not reserved or committed (`MEM_FREE`): may be allocated.
    pub free: bool,
}

pub fn query(addr: usize) -> Option<Region> {
    // SAFETY: zeroed POD out-parameter of the right size.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: valid out-pointer and length; any address may be queried.
    let n = unsafe { VirtualQuery(addr as _, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
    if n == 0 {
        return None;
    }
    let p = mbi.Protect;
    let committed = mbi.State == MEM_COMMIT;
    let accessible = committed && p & (PAGE_NOACCESS | PAGE_GUARD) == 0 && p != 0;
    let executable = p & (PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0;
    Some(Region {
        base: mbi.BaseAddress as usize,
        alloc_base: mbi.AllocationBase as usize,
        size: mbi.RegionSize,
        readable: accessible && p != PAGE_EXECUTE,
        writable: accessible && p & (PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) != 0,
        executable: accessible && executable,
        free: mbi.State == MEM_FREE,
    })
}

/// All regions of the user address space, in address order.
pub fn regions() -> Vec<Region> {
    let mut out = Vec::new();
    let mut addr = 0x1_0000usize;
    while addr < 0x7FFF_FFFF_0000 {
        let Some(r) = query(addr) else { break };
        if r.size == 0 {
            break;
        }
        out.push(r);
        addr = r.base.saturating_add(r.size);
    }
    out
}

/// `[addr, addr + len)` is committed and writable.
pub fn range_writable(addr: usize, len: usize) -> bool {
    let end = addr.saturating_add(len);
    let mut a = addr;
    while a < end {
        match query(a) {
            Some(r) if r.writable => a = r.base + r.size,
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_reads_return_none_for_unmapped_memory() {
        let v: u64 = 0x1122_3344_5566_7788;
        assert_eq!(read_u64(std::ptr::addr_of!(v) as usize), Some(v));
        assert_eq!(read_u8(0), None);
        assert_eq!(read_u64(0x10), None);
        assert_eq!(read_u64(usize::MAX - 3), None);
        assert_eq!(read_u32(0x7FFF_FFFE_0000), None);
        let a = [1.0f32, 2.0, 3.0, 4.0];
        assert_eq!(read_vec4(a.as_ptr() as usize), Some(a));
    }

    #[test]
    fn regions_describe_our_own_stack_and_code() {
        let local = 5u32;
        let r = query(std::ptr::addr_of!(local) as usize).unwrap();
        assert!(r.readable && r.writable && !r.executable);
        let code = query(safe_reads_return_none_for_unmapped_memory as *const () as usize).unwrap();
        assert!(code.executable && !code.writable);
        assert!(regions().len() > 10);
        assert!(range_writable(std::ptr::addr_of!(local) as usize, 4));
        assert!(!range_writable(code.base, 16));
        assert!(ptr_ok(0x1_4000_0000) && !ptr_ok(0) && !ptr_ok(0xFFFF_8000_0000_0000) && !ptr_ok(0x1_0001));
        assert!(ptr_ok_align(0x1_0002, 2) && !ptr_ok_align(0x1_0001, 2));
        assert!(regions().iter().any(|r| r.free) && !r.free);
    }

    #[test]
    fn writes_only_reach_writable_memory() {
        let mut target = [0u8; 8];
        assert!(write_bytes(target.as_mut_ptr() as usize, &[1, 2, 3]));
        assert_eq!(target[..4], [1, 2, 3, 0]);
        // Code is not writable: refused without changing protection.
        let code = safe_reads_return_none_for_unmapped_memory as *const () as usize;
        let before = read::<4>(code).unwrap();
        assert!(!write_bytes(code, &[0xCC]));
        assert_eq!(read::<4>(code).unwrap(), before);
        assert!(!write_bytes(0x10, &[0]));
        assert!(!write_bytes(0, &[]));
    }
}
