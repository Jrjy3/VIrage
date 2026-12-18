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
    let (_hook, gate) = unsafe { hook::install_entry_gate(target, &title::ENTRY_POINT_BYTES, on_entry) }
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
    let _ = std::panic::catch_unwind(|| {
        let gate = *GATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(g) = gate else {
            return;
        };
        if boot::prepared().is_some() {
            info!("boot (entry_gate): the port callback prepared the title first; gate removed");
        }
        match boot::claim_discovered(g.img, BootTiming::EntryGate) {
            // The worker logs the patch summary from `prep.notes`.
            Ok(_) => {}
            Err(e) => warn!("boot (entry_gate): {e}"),
        }
        restore(&g);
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
    fn entry_constants_match_the_title_build() {
        assert!(title::ENTRY_POINT_RVA < title::PE_SIZE_OF_IMAGE as usize);
        // `sub rsp, 0x28` then the `call` opcode: the gate replaces exactly
        // these 5 bytes and never relocates the call.
        assert_eq!(title::ENTRY_POINT_BYTES, [0x48, 0x83, 0xEC, 0x28, 0xE8]);
    }
}
