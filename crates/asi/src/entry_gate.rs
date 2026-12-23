// SPDX-License-Identifier: GPL-3.0-or-later
//! One-shot gate on the title's entry point (#68).
//!
//! Ports such as Victory and Kelvaroq call `*_on_title_mapped` between mapping
//! the title and running it, which is when the direct boot must patch. Ports
//! that only `LoadLibrary` their mods before mapping the title (VODKA and
//! other LARP-style loaders) never call anything: the worker then finds the
//! image on its own, and, while the title has not started yet, replaces the 5
//! first bytes of its entry point with a jump to a thunk. The first thread to
//! reach the entry runs the same preparation as the port callback
//! ([`BootTiming::EntryGate`]), puts the original bytes back, and continues
//! into the title's own code. The port has finished rewriting the image by
//! then, so the direct-boot sites are only patched at that moment.
//!
//! Fail-closed: no gate when a port callback already prepared the title, when
//! the entry bytes are not the expected ones, or when a thread already runs
//! title code; the worker then keeps its existing fallback path.
//!
//! Load-time gate (#131): a port may map the title first, load its mods, and
//! start the title right when `LoadLibrary` returns (LMB). The worker thread
//! cannot run before that moment (it waits on the loader lock), so the gate
//! is set from `DllMain` itself when the title is already mapped. That path
//! stays loader-lock-safe: memory queries and reads, one allocation for the
//! thunk, a plain 5-byte write; no thread suspension, no file, no log.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::boot::{self, BootTiming};
use crate::hook;
use crate::image::Image;
use crate::title;
use crate::{error, info, warn};

#[derive(Clone, Copy)]
struct Gate {
    img: Image,
    target: usize,
    gate: [u8; 5],
}

static GATE: Mutex<Option<Gate>> = Mutex::new(None);
/// Set by the first thread through the gate.
static FIRED: AtomicBool = AtomicBool::new(false);
/// Set once the original entry bytes are back.
static DONE: AtomicBool = AtomicBool::new(false);

/// Whether the gate fired and the entry point is the title's own again.
pub fn done() -> bool {
    DONE.load(Ordering::Acquire)
}

/// How far the first thread through the gate got: 0 not fired, 1 fired,
/// 2 session read, 3 title prepared, 4 entry restored. For the log.
pub static STAGE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether a gate is set (from `DllMain` or by the worker).
pub fn installed() -> bool {
    GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some()
}

/// What [`install_at_load`] did, for the worker to log once the log is open
/// (nothing is logged under the loader lock).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum LoadGate {
    /// Not tried: interactive session, or module not pinned.
    Skipped = 0,
    /// The title was not mapped yet: the worker path applies.
    NotMapped = 1,
    /// The title was mapped but is already running (late injection).
    TitleStarted = 2,
    /// The entry bytes are not the expected ones.
    EntryChanged = 3,
    /// Writing the gate failed.
    Failed = 4,
    /// The gate is set.
    Set = 5,
}

static LOAD_GATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(LoadGate::Skipped as u8);

/// Outcome of the load-time attempt.
pub fn load_gate() -> LoadGate {
    match LOAD_GATE.load(Ordering::Acquire) {
        1 => LoadGate::NotMapped,
        2 => LoadGate::TitleStarted,
        3 => LoadGate::EntryChanged,
        4 => LoadGate::Failed,
        5 => LoadGate::Set,
        _ => LoadGate::Skipped,
    }
}

/// Whether this session may run the direct boot, read from the environment
/// only (no ini under the loader lock). The gate is harmless when the ini
/// then disables it: `on_entry` only restores the entry.
fn unattended_hint() -> bool {
    if cfg!(not(feature = "interactive")) {
        return true;
    }
    let set = |a: &str, b: &str| flag_on(std::env::var_os(a), std::env::var_os(b));
    set("VIRAGE_AUTO", "BENCHFLIGHT_AUTO") && set("VIRAGE_EXIT", "BENCHFLIGHT_EXIT")
}

/// A boolean switch: the VIRAGE_* value wins over the legacy BENCHFLIGHT_*
/// one, as in config.rs, and 1/true/yes/on match in any case.
fn flag_on(primary: Option<std::ffi::OsString>, legacy: Option<std::ffi::OsString>) -> bool {
    primary.or(legacy).is_some_and(|v| {
        v.to_str()
            .is_some_and(|s| ["1", "true", "yes", "on"].iter().any(|t| s.trim().eq_ignore_ascii_case(t)))
    })
}

/// No title frame yet. A DLL injected into a running game finds the frame
/// timestamp set and leaves the entry alone (its page must not lose execute
/// rights while other threads run it).
/// The engine's frame timestamp at load time, for the log.
pub static SEEN_FRAME_QPC: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// The engine has not drawn a frame: its frame timestamp is still zero.
/// (The start-script slot is no such sign: LMB fills it before the title
/// starts, and the direct boot redirects its writer anyway.)
fn title_untouched(img: Image) -> bool {
    let v = frame_qpc(img.base);
    SEEN_FRAME_QPC.store(v.unwrap_or(u64::MAX - 1), Ordering::Release);
    v == Some(0)
}

fn frame_qpc(base: usize) -> Option<u64> {
    base.checked_add(title::ENGINE_FRAME_QPC)
        .and_then(crate::mem::read::<8>)
        .map(u64::from_le_bytes)
}

/// Image base of the gate set at load time, 0 if none. Read without a lock
/// by the worker's idle wait.
static LOAD_BASE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The title drew a frame while the gate set at load time is still unfired:
/// it went past its entry point another way, the gate will never fire.
/// Lock-free and allocation-free (safe in the worker's idle wait).
pub fn load_gate_bypassed() -> bool {
    let base = LOAD_BASE.load(Ordering::Acquire);
    base != 0 && !FIRED.load(Ordering::Acquire) && frame_qpc(base).is_some_and(|v| v != 0)
}

/// Whether the title drew a frame (its frame timestamp is set).
pub fn frame_started(img: Image) -> bool {
    frame_qpc(img.base).is_some_and(|v| v != 0)
}

/// Takes back a gate that never fired, once the title is past its entry point
/// (`frame_started`): restores the entry bytes so the worker can fall back.
/// A thread reaching the thunk meanwhile waits for the restore, then runs the
/// original entry. Returns whether the gate was taken back.
pub fn abandon() -> bool {
    if FIRED.swap(true, Ordering::AcqRel) {
        return false;
    }
    let gate = *GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match gate {
        Some(g) => {
            restore(&g);
            true
        }
        None => false,
    }
}

/// Sets the gate from `DllMain` when the title is already mapped (#131).
/// Called under the loader lock, before the worker starts.
pub fn install_at_load() {
    if !unattended_hint() {
        return;
    }
    let outcome = match crate::image::discover(&crate::image::Process, None, true) {
        crate::image::Probe::Found(img) => install_now(img),
        _ => LoadGate::NotMapped,
    };
    LOAD_GATE.store(outcome as u8, Ordering::Release);
}

fn install_now(img: Image) -> LoadGate {
    let Some(target) = img.base.checked_add(title::ENTRY_POINT_RVA) else {
        return LoadGate::Failed;
    };
    if crate::mem::read::<5>(target) != Some(title::ENTRY_POINT_BYTES) {
        return LoadGate::EntryChanged;
    }
    if !title_untouched(img) {
        return LoadGate::TitleStarted;
    }
    // No other thread holds GATE: the worker is not started yet.
    let mut slot = GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_some() {
        return LoadGate::Failed;
    }
    // SAFETY: the title has not started (globals untouched, called before the
    // port returns from LoadLibrary); `on_entry` restores the original bytes.
    match unsafe {
        hook::install_entry_gate(target, &title::ENTRY_POINT_BYTES, on_entry, hook::GateWrite::LoaderLock)
    } {
        Ok((_hook, gate)) => {
            *slot = Some(Gate { img, target, gate });
            LOAD_BASE.store(img.base, Ordering::Release);
            LoadGate::Set
        }
        Err(_) => LoadGate::Failed,
    }
}

/// Installs the gate on the entry point of `img`.
pub fn install(img: Image) -> Result<(), String> {
    let mut slot = GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_some() {
        return Err("entry gate already installed".into());
    }
    let target = img
        .base
        .checked_add(title::ENTRY_POINT_RVA)
        .ok_or("entry point address overflows")?;
    // SAFETY: the worker checked that no thread runs title code yet; the
    // callback restores the original bytes before returning.
    let (_hook, gate) =
        unsafe { hook::install_entry_gate(target, &title::ENTRY_POINT_BYTES, on_entry, hook::GateWrite::SuspendOthers) }
        .map_err(|e| format!("cannot set the gate on the entry point: {e}"))?;
    *slot = Some(Gate { img, target, gate });
    Ok(())
}

/// Thunk callback: runs on the title's start-up thread, before its first
/// instruction.
unsafe extern "system" fn on_entry(_regs: *mut hook::Regs) {
    let first = !FIRED.swap(true, Ordering::AcqRel);
    if !first {
        // Another thread reached the entry while the first one prepares: it
        // waits here, off the patched bytes, so the restore can succeed, then
        // jumps back to the original entry. Bounded: after 5 s it goes back
        // through the gate as before.
        let start = std::time::Instant::now();
        while !DONE.load(Ordering::Acquire) && start.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        return;
    }
    STAGE.store(1, Ordering::Release);
    let _ = std::panic::catch_unwind(|| {
        let gate = *GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(g) = gate else {
            return;
        };
        // A gate set at load time can fire before the worker read the
        // session: load it here (off the loader lock) so the direct boot is
        // registered when this session asks for it.
        let _ = crate::worker::session_config();
        STAGE.store(2, Ordering::Release);
        if boot::prepared().is_some() {
            info!("boot (entry_gate): the port callback prepared the title first; gate removed");
        }
        match boot::claim_discovered(g.img, BootTiming::EntryGate) {
            // The worker logs the patch summary from `prep.notes`.
            Ok(_) => {}
            Err(e) => warn!("boot (entry_gate): {e}"),
        }
        STAGE.store(3, Ordering::Release);
        restore(&g);
        STAGE.store(4, Ordering::Release);
    });
    if !DONE.load(Ordering::Acquire) {
        // A panic before the restore: put the bytes back anyway, or the jump
        // back would loop through the gate forever.
        // Copy out first: the lock must not be held while restore() suspends
        // the other threads.
        let gate = *GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(g) = gate {
            restore(&g);
        }
    }
}

fn restore(g: &Gate) {
    for attempt in 0..2000u32 {
        if hook::remove_entry_gate(g.target, &title::ENTRY_POINT_BYTES, &g.gate).is_ok() {
            DONE.store(true, Ordering::Release);
            if attempt > 0 {
                info!("boot (entry_gate): entry point restored after {} attempt(s)", attempt + 1);
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    error!("boot (entry_gate): could not restore the title's entry point");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virage_switch_wins_over_the_legacy_name() {
        let v = |s: &str| Some(std::ffi::OsString::from(s));
        assert!(!flag_on(v("0"), v("1")));
        assert!(flag_on(v("TRUE"), None));
        assert!(flag_on(None, v("Yes")));
        assert!(!flag_on(None, None));
        assert!(!flag_on(v("off"), None));
    }

    #[test]
    fn entry_constants_match_the_title_build() {
        assert!(title::ENTRY_POINT_RVA < title::PE_SIZE_OF_IMAGE as usize);
        // `sub rsp, 0x28` then the `call` opcode: the gate replaces exactly
        // these 5 bytes and never relocates the call.
        assert_eq!(title::ENTRY_POINT_BYTES, [0x48, 0x83, 0xEC, 0x28, 0xE8]);
    }
}
