//! Finding the title's image in memory when the port does not say where it is.

use std::io::Read;

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};

use crate::memory::readable;

/// The two PE header values that identify the title's image in memory.
pub struct Header {
    time_date_stamp: u32,
    size_of_image: u32,
}

fn parse(bytes: &[u8]) -> Option<Header> {
    let pe = u32::from_le_bytes(bytes.get(0x3C..0x40)?.try_into().ok()?) as usize;
    if bytes.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let field = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    Some(Header {
        time_date_stamp: field(pe + 8)?,
        size_of_image: field(pe + 0x18 + 0x38)?,
    })
}

/// The header of the file BENCHMARK_GAME_EXE names.
pub fn read_file_header() -> Option<Header> {
    let path = std::env::var_os("BENCHMARK_GAME_EXE")?;
    let mut bytes = vec![0; 4096];
    let got = std::fs::File::open(path).ok()?.read(&mut bytes).ok()?;
    bytes.truncate(got);
    parse(&bytes)
}

fn is_title(base: usize, header: &Header) -> bool {
    if !readable(base, 0x1000) {
        return false;
    }
    // SAFETY: the first page is committed and readable.
    let page = unsafe { core::slice::from_raw_parts(base as *const u8, 0x1000) };
    page.starts_with(b"MZ")
        && parse(page).is_some_and(|h| {
            h.time_date_stamp == header.time_date_stamp && h.size_of_image == header.size_of_image
        })
}

/// The base of the title's image, once it is mapped.
pub fn find(header: &Header) -> Option<usize> {
    let mut at = 0usize;
    loop {
        let mut region: MEMORY_BASIC_INFORMATION = unsafe { core::mem::zeroed() };
        // SAFETY: VirtualQuery only describes the address space.
        let got = unsafe {
            VirtualQuery(
                at as *const _,
                &mut region,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 {
            return None;
        }
        let base = region.BaseAddress as usize;
        if region.State == MEM_COMMIT
            && base == region.AllocationBase as usize
            && is_title(base, header)
        {
            return Some(base);
        }
        at = base.checked_add(region.RegionSize)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_pe_header() {
        let mut bytes = vec![0u8; 0x200];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
        bytes[0x88..0x8C].copy_from_slice(&0x1234u32.to_le_bytes());
        bytes[0x80 + 0x50..0x80 + 0x54].copy_from_slice(&0x9000u32.to_le_bytes());
        let header = parse(&bytes).unwrap();
        assert_eq!(
            (header.time_date_stamp, header.size_of_image),
            (0x1234, 0x9000)
        );
    }

    #[test]
    fn refuses_a_non_pe_file() {
        assert!(parse(&[0u8; 0x200]).is_none());
    }
}

impl Header {
    pub fn size_of_image(&self) -> usize {
        self.size_of_image as usize
    }
}

/// True once a thread of this process runs inside the title's image: the title's own code
/// runs. A port that calls victory_on_title_mapped always does so before that. A thread
/// counts when it started in the image, or, for ports that run the title on threads of
/// their own (VODKA and other LARP-style loaders), when it executes there right now.
pub fn code_running(base: usize, size: usize) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread,
        THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
    };
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    type Query = unsafe extern "system" fn(isize, u32, *mut usize, u32, *mut u32) -> i32;
    // SAFETY: plain Win32 calls on handles we own; the thread start address is read into a
    // usize through ThreadQuerySetWin32StartAddress (9).
    unsafe {
        let Some(query) = GetProcAddress(
            GetModuleHandleA(c"ntdll.dll".as_ptr().cast()),
            c"NtQueryInformationThread".as_ptr().cast(),
        ) else {
            return false;
        };
        let query: Query = core::mem::transmute(query);
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let pid = GetCurrentProcessId();
        let mut entry: THREADENTRY32 = core::mem::zeroed();
        entry.dwSize = core::mem::size_of::<THREADENTRY32>() as u32;
        let mut found = false;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more && !found {
            if entry.th32OwnerProcessID == pid {
                // ThreadQuerySetWin32StartAddress needs THREAD_QUERY_INFORMATION: with only
                // the limited right it fails with STATUS_ACCESS_DENIED, and no thread is found
                // by its start address (#89).
                let thread = OpenThread(THREAD_QUERY_INFORMATION, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    let mut start = 0usize;
                    let status = query(
                        thread as isize,
                        9,
                        &mut start,
                        core::mem::size_of::<usize>() as u32,
                        core::ptr::null_mut(),
                    );
                    found = status >= 0 && start >= base && start < base + size;
                    CloseHandle(thread);
                }
                // Where the thread is now: suspended only for the context read, nothing
                // allocates in between (a suspended thread may hold the heap lock).
                if !found && entry.th32ThreadID != GetCurrentThreadId() {
                    let thread = OpenThread(
                        THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT,
                        0,
                        entry.th32ThreadID,
                    );
                    if !thread.is_null() {
                        let mut ctx = Aligned(core::mem::zeroed());
                        ctx.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                        if SuspendThread(thread) != u32::MAX {
                            if GetThreadContext(thread, &mut ctx.0) != 0 {
                                let rip = ctx.0.Rip as usize;
                                found = rip >= base && rip < base + size;
                            }
                            ResumeThread(thread);
                        }
                        CloseHandle(thread);
                    }
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}
