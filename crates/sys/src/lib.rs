// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared Windows system primitives for BenchFlight (`benchflight-asi` and
//! `benchflight-gui`):
//!
//! - System32-only DLL loading ([`system_dll_path`], [`system_library`]) so a
//!   DLL beside the title or on the search path is never loaded.
//! - High-resolution monotonic QPC clock helpers ([`qpc_frequency`],
//!   [`qpc_now`], [`qpc_ticks_to_ns`], [`qpc_now_ns`]) aligned with VIrage's
//!   `qpc_ns` collector contract.
//! - Privacy-by-construction background-load sampling ([`background`]).

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::GetActiveProcessorCount;

pub mod background;

/// The full path of a DLL in the Windows system folder (NUL-terminated UTF-16).
pub fn system_dll_path(name: &str) -> Option<Vec<u16>> {
    let mut buf = vec![0u16; 520];
    // SAFETY: `buf` has space for `buf.len()` UTF-16 code units.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    buf.truncate(n);
    buf.extend(format!("\\{name}").encode_utf16());
    buf.push(0);
    Some(buf)
}

/// Loads a DLL of Windows from the system folder by its full path (its own
/// imports from there too). A file of the same name beside the title or on
/// the search path is never loaded by BenchFlight; a copy of that name the
/// title loaded from elsewhere is not used either. NULL if not loaded.
pub fn system_library(name: &str) -> HMODULE {
    let Some(path) = system_dll_path(name) else {
        return std::ptr::null_mut();
    };
    // SAFETY: a NUL-terminated absolute path into System32; called outside the
    // loader lock.
    unsafe { LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) }
}

/// Active logical processors across all processor groups.
pub fn logical_cores() -> u32 {
    // SAFETY: plain query; 0xFFFF = ALL_PROCESSOR_GROUPS.
    unsafe { GetActiveProcessorCount(0xFFFF) }
}

/// Performance-counter frequency in ticks per second (`QueryPerformanceFrequency`).
/// Returns `0` only if Windows reports an invalid frequency.
pub fn qpc_frequency() -> u64 {
    let mut f = 0i64;
    // SAFETY: valid out-pointer; succeeds on Windows XP and later.
    if unsafe { QueryPerformanceFrequency(&mut f) } == 0 || f <= 0 {
        return 0;
    }
    f as u64
}

/// Current performance-counter tick value (`QueryPerformanceCounter`).
pub fn qpc_now() -> u64 {
    let mut c = 0i64;
    // SAFETY: valid out-pointer; succeeds on Windows XP and later.
    if unsafe { QueryPerformanceCounter(&mut c) } == 0 || c < 0 {
        return 0;
    }
    c as u64
}

/// Converts QPC ticks and frequency to monotonic nanoseconds using `u128`
/// arithmetic. Returns `None` if `freq == 0` or the result overflows `u64`.
pub fn qpc_ticks_to_ns(ticks: u64, freq: u64) -> Option<u64> {
    if freq == 0 {
        return None;
    }
    u64::try_from((u128::from(ticks) * 1_000_000_000) / u128::from(freq)).ok()
}

/// Current monotonic QPC timestamp in nanoseconds, or `None` if the counter
/// frequency is unavailable or overflows `u64`.
pub fn qpc_now_ns() -> Option<u64> {
    let freq = qpc_frequency();
    let ticks = qpc_now();
    qpc_ticks_to_ns(ticks, freq)
}

/// Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so
/// any child process tree (including wrapper launchers and their spawned title
/// processes) terminates automatically when the job is dropped or the runner
/// exits unexpectedly.
pub struct ProcessJob {
    handle: HANDLE,
}

// SAFETY: a Win32 job object handle is process-wide and safe to send across threads.
unsafe impl Send for ProcessJob {}

impl ProcessJob {
    /// Creates an anonymous job object that kills all assigned processes when
    /// its last handle closes.
    pub fn kill_on_close() -> Option<Self> {
        // SAFETY: creating an anonymous job object with default security attributes.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is a plain Win32 POD struct.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `handle` is valid and `info` has exact size `size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()`.
        let ok = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            // SAFETY: closing the handle we just created.
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Self { handle })
    }

    /// Assigns a process handle (e.g. `Child::as_raw_handle()`) to this job.
    pub fn assign_raw_process(&self, process_handle: *mut std::ffi::c_void) -> bool {
        if process_handle.is_null() {
            return false;
        }
        // SAFETY: `self.handle` is a valid job object handle and caller provides a live process handle.
        unsafe { AssignProcessToJobObject(self.handle, process_handle as HANDLE) != 0 }
    }
}

impl Drop for ProcessJob {
    fn drop(&mut self) {
        // SAFETY: closing the owned job object handle terminates any remaining child processes.
        unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qpc_conversion_uses_u128_and_guards_zero_and_overflow() {
        assert_eq!(qpc_ticks_to_ns(10_000_000, 10_000_000), Some(1_000_000_000));
        assert_eq!(qpc_ticks_to_ns(12_345, 0), None);
        assert_eq!(qpc_ticks_to_ns(10_000_000_000_000, 10_000_000), Some(1_000_000_000_000_000));
        assert_eq!(qpc_ticks_to_ns(u64::MAX, 1), None);
    }

    #[test]
    fn qpc_clock_and_system_helpers_work_on_this_machine() {
        let freq = qpc_frequency();
        let t0 = qpc_now();
        let ns0 = qpc_now_ns().expect("qpc_now_ns");
        let t1 = qpc_now();
        assert!(freq > 0);
        assert!(t1 >= t0);
        assert!(ns0 > 0);
        assert!(logical_cores() >= 1);

        let path = system_dll_path("pdh.dll").expect("system directory");
        assert_eq!(path.last(), Some(&0));
        let text = String::from_utf16_lossy(&path[..path.len() - 1]).to_ascii_lowercase();
        assert!(text.ends_with("\\pdh.dll"), "{text}");

        let job = ProcessJob::kill_on_close().expect("CreateJobObjectW");
        assert!(!job.assign_raw_process(std::ptr::null_mut()));
        drop(job);
    }
}
