// SPDX-License-Identifier: GPL-3.0-or-later
//! BenchFlight.asi: deterministic city-flight benchmark for title build
//! 1.0.2.1, independent of the port (Legend, LarpCity, ...) it is loaded in.
//!
//! `DllMain` only pins the module and starts the worker thread (no file I/O,
//! no waiting, nothing else under the loader lock). ASI loaders that call
//! `InitializeASI` get the same single start.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HINSTANCE, TRUE};
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
    GetModuleHandleExW,
};
use windows_sys::Win32::System::SystemServices::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH};
use windows_sys::Win32::System::Threading::CreateThread;

pub mod log;

pub mod background;
pub mod mem;
pub mod title;

pub mod engine;
pub mod envlock;
pub mod game;
pub mod hook;
pub mod image;
pub mod overlay;
pub mod player;
pub mod presents;
mod privacy;
pub mod runtime;
pub mod script;
pub mod settings;
pub mod startup;
pub mod sysinfo;
pub mod telemetry;
pub mod worker;

static STARTED: AtomicBool = AtomicBool::new(false);
/// The module is pinned (it stays mapped until the process exits).
static PINNED: AtomicBool = AtomicBool::new(false);

/// Whether `DllMain` pinned the module: hooks are only installed if so.
pub fn module_pinned() -> bool {
    PINNED.load(Ordering::SeqCst)
}

unsafe extern "system" fn worker_entry(_param: *mut c_void) -> u32 {
    if std::panic::catch_unwind(worker::run).is_err() {
        crate::error!("internal error in the worker thread: BenchFlight stopped");
    }
    log::flush();
    0
}

/// Runs `spawn` only for the first caller; a failed spawn may be retried.
fn start_once(flag: &AtomicBool, spawn: impl FnOnce() -> bool) -> bool {
    if flag.swap(true, Ordering::SeqCst) {
        return false;
    }
    if !spawn() {
        flag.store(false, Ordering::SeqCst);
        return false;
    }
    true
}

fn spawn_worker_thread() -> bool {
    // SAFETY: plain thread creation; the thread begins running only after
    // the loader lock is released, and the module is pinned before.
    let h = unsafe {
        CreateThread(
            std::ptr::null(),
            0,
            Some(worker_entry),
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
        )
    };
    if h.is_null() {
        return false;
    }
    // SAFETY: we own the returned handle; the thread keeps running.
    unsafe { CloseHandle(h) };
    true
}

/// Starts the worker thread once per process.
fn start_worker() -> bool {
    start_once(&STARTED, spawn_worker_thread)
}

/// Keeps the module loaded until the process exits: hooks point into it.
/// `false` if the loader refused (then no hook is ever installed).
fn pin_module() -> bool {
    let mut h = std::ptr::null_mut();
    // SAFETY: address inside this module; PIN only sets a loader flag.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            (worker_entry as *const ()).cast(),
            &mut h,
        )
    };
    ok != 0 && !h.is_null()
}

/// DLL entry point.
///
/// # Safety
/// Called by the Windows loader only.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    match reason {
        DLL_PROCESS_ATTACH => {
            // SAFETY: our own module handle.
            unsafe { DisableThreadLibraryCalls(module) };
            record_pin(&PINNED, pin_module());
            start_worker();
        }
        DLL_PROCESS_DETACH => {
            worker::STOP.store(true, Ordering::SeqCst);
            // Other threads may have been terminated holding a lock: never block here.
            log::flush_nonblocking();
        }
        _ => {}
    }
    TRUE
}

/// Entry point called by ASI loaders that support it (Ultimate ASI Loader).
#[unsafe(no_mangle)]
pub extern "C" fn InitializeASI() {
    // A loader that calls only this entry point pins the module here.
    record_pin(&PINNED, pin_module());
    start_worker();
}

/// Records a pin: once either entry point pinned the module it stays
/// recorded (a later refusal does not unpin it).
fn record_pin(flag: &AtomicBool, pinned: bool) {
    flag.fetch_or(pinned, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn dllmain_and_initialize_asi_start_one_worker() {
        let flag = AtomicBool::new(false);
        let spawned = Cell::new(0);
        let spawn = || {
            spawned.set(spawned.get() + 1);
            true
        };
        assert!(start_once(&flag, spawn));
        assert!(!start_once(&flag, spawn), "second entry point does nothing");
        assert_eq!(spawned.get(), 1);
        // A failed thread creation can be retried by the other entry point.
        let flag = AtomicBool::new(false);
        assert!(!start_once(&flag, || false));
        assert!(!flag.load(Ordering::SeqCst));
        assert!(start_once(&flag, || true));
    }

    #[test]
    fn a_pin_by_either_entry_point_is_recorded() {
        let flag = AtomicBool::new(false);
        record_pin(&flag, false);
        assert!(!flag.load(Ordering::SeqCst));
        // InitializeASI pinned it (DllMain's attempt failed, or never ran).
        record_pin(&flag, true);
        record_pin(&flag, false);
        assert!(flag.load(Ordering::SeqCst));
        // The real call pins the module holding this code (here the test
        // executable, which stays loaded anyway).
        assert!(pin_module());
    }
}
