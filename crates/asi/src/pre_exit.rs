// SPDX-License-Identifier: GPL-3.0-or-later
//! A bounded chance for the port to flush before the DLL ends the game (#98).
//!
//! With `exit_after_run` the DLL ends the process with `TerminateProcess`
//! right after its own files are written, which would cut off the port's own
//! buffered writes (collector JSONL, pipeline cache). A port registers a
//! callback with [`crate::virage_set_pre_exit_callback`]; before ending the
//! process the DLL calls it once, on a thread of its own, and waits at most
//! [`TIMEOUT`]. A stuck port never blocks the exit, and the exit code does
//! not change.
//!
//! It runs **after** `run_NN.json`, the series summary and `report.html` are
//! written: what the port flushes here stays on disk (for its own tools or a
//! later `BenchFlightRunner report`) but is not in those files. Samples meant
//! for them must still be flushed when each pass ends (`docs/collectors.md`).

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// `void callback(uint32_t exit_code, void *context)`.
pub type Callback = unsafe extern "C" fn(exit_code: u32, context: *mut c_void);

/// How long the DLL waits for the port's callback.
pub const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
struct Registered {
    callback: Callback,
    context: usize,
}

static REGISTERED: Mutex<Option<Registered>> = Mutex::new(None);
static CALLED: AtomicBool = AtomicBool::new(false);

/// Sets (or, with `None`, clears) the port's callback. The last call wins.
///
/// # Safety
/// `callback` must be safe to call once, from a thread the DLL owns, with
/// `context`, until it is cleared or the process exits.
pub unsafe fn register(callback: Option<Callback>, context: *mut c_void) {
    let entry = callback.map(|callback| Registered { callback, context: context as usize });
    *REGISTERED.lock().unwrap_or_else(|e| e.into_inner()) = entry;
}

/// What happened to the port's callback.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No callback registered.
    None,
    /// Already called once: never twice.
    AlreadyCalled,
    /// It returned, after this long.
    Returned(Duration),
    /// Still running when the wait ended; the process ends anyway.
    TimedOut,
    /// The thread for it could not be started.
    NoThread,
    /// Its thread ended without returning normally (a panic in it).
    Failed,
}

fn run_with(entry: Option<Registered>, called: &AtomicBool, exit_code: u32, timeout: Duration) -> Outcome {
    let Some(entry) = entry else {
        return Outcome::None;
    };
    if called.swap(true, Ordering::SeqCst) {
        return Outcome::AlreadyCalled;
    }
    let (done, finished) = mpsc::channel();
    let started = Instant::now();
    let spawned = std::thread::Builder::new().name("virage-pre-exit".into()).spawn(move || {
        // SAFETY: the port registered this function and its context for
        // exactly this call; it runs on its own thread so a stuck port only
        // costs the timeout.
        unsafe { (entry.callback)(exit_code, entry.context as *mut c_void) };
        let _ = done.send(());
    });
    if spawned.is_err() {
        return Outcome::NoThread;
    }
    match finished.recv_timeout(timeout) {
        Ok(()) => Outcome::Returned(started.elapsed()),
        Err(mpsc::RecvTimeoutError::Timeout) => Outcome::TimedOut,
        Err(mpsc::RecvTimeoutError::Disconnected) => Outcome::Failed,
    }
}

/// Calls the port's callback once, waiting at most [`TIMEOUT`].
pub fn run(exit_code: u32) -> Outcome {
    let entry = *REGISTERED.lock().unwrap_or_else(|e| e.into_inner());
    run_with(entry, &CALLED, exit_code, TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    static SEEN: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" fn quick(code: u32, context: *mut c_void) {
        SEEN.fetch_add(1, Ordering::SeqCst);
        // SAFETY: the tests pass a pointer to an AtomicU32.
        unsafe { &*(context as *const AtomicU32) }.store(code, Ordering::SeqCst);
    }

    static RELEASE: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" fn stuck(_code: u32, _context: *mut c_void) {
        while !RELEASE.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_callback_runs_once_with_the_exit_code() {
        let got = Box::leak(Box::new(AtomicU32::new(0)));
        let entry = Some(Registered { callback: quick, context: got as *const _ as usize });
        let called = AtomicBool::new(false);
        assert!(matches!(run_with(entry, &called, 21, TIMEOUT), Outcome::Returned(_)));
        assert_eq!(got.load(Ordering::SeqCst), 21);
        assert_eq!(run_with(entry, &called, 21, TIMEOUT), Outcome::AlreadyCalled);
        assert_eq!(SEEN.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_stuck_callback_costs_only_the_timeout() {
        let entry = Some(Registered { callback: stuck, context: 0 });
        let started = Instant::now();
        let outcome = run_with(entry, &AtomicBool::new(false), 0, Duration::from_millis(200));
        assert_eq!(outcome, Outcome::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
        RELEASE.store(true, Ordering::SeqCst);
    }

    #[test]
    fn register_sets_replaces_and_clears() {
        let current = || REGISTERED.lock().unwrap_or_else(|e| e.into_inner()).map(|r| r.context);
        // SAFETY: the callbacks are never called here.
        unsafe { register(Some(quick), std::ptr::without_provenance_mut(1)) };
        assert_eq!(current(), Some(1));
        // SAFETY: as above.
        unsafe { register(Some(stuck), std::ptr::without_provenance_mut(2)) };
        assert_eq!(current(), Some(2));
        // SAFETY: clearing calls nothing.
        unsafe { register(None, std::ptr::null_mut()) };
        assert_eq!(current(), None);
    }

    #[test]
    fn nothing_registered_means_nothing_to_wait_for() {
        assert_eq!(run_with(None, &AtomicBool::new(false), 0, TIMEOUT), Outcome::None);
    }
}
