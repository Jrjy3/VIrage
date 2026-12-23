//! Starts the game straight into the world, with no save, by changing its code in memory.
//!
//! Addresses are RVAs in game_scarlett_master.exe 1.0.2.1. Each change first checks the
//! bytes it replaces and refuses any other build, leaving the game as it is. The exe on
//! disk is never touched, no key is pressed and no save is written.
//!
//! 1. Startup screens. The front-end graph (hash 0xBAAB6434: legal notices, landing,
//!    profile, "press Enter", setup) is put on the UI manager by one call; we drop that
//!    call, so none of those pages is ever created. Boot phases 3 and 13 then wait for the
//!    state machines those pages drive; we take each wait's exit at once (jne -> jmp).
//! 2. Prologue. story000 starts the opening cinematic and the prologue through the game's
//!    "start script by name hash" function, kept in a pointer set while the game starts
//!    up. We put our own function in that pointer: it refuses the prologue's scripts
//!    (thread id 0, as when a start fails) and passes every other start on.
//! 3. Fade. The story fades the screen out as it starts, and the refused prologue is what
//!    would fade it back in: script fade-outs return at once.
//! 4. Saves. The call that lists the saves found at boot returns none, so the game starts a
//!    new game whatever saves the port gives it. Every save write the game requests
//!    (autosaves included) is finished as a success by its worker, before any storage is
//!    opened: no save is written during a run, so no port needs a save fix and the
//!    game's "autosave failed" screen cannot stop a run. Profile writes go through.
//! 5. HUD. The HUD render stage is skipped: no area names, status bars or radar.

use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use crate::memory::{matches, write};

const PHASE3_WAIT: (usize, &[u8]) = (0x21B7097, &[0x84, 0xC0, 0x75, 0x18]); // test al, al; jne
const PHASE13_WAIT: (usize, &[u8]) = (0x21B75BD, &[0x84, 0xC0, 0x75, 0x22]);
/// The call that submits the front-end graph; also tells that the code is in place.
pub const SUBMIT_GRAPH: (usize, &[u8]) = (0x21B8E70, &[0xE8, 0x2B, 0x0A, 0x15, 0x00]);
const START_SCRIPT_SLOT: usize = 0x6C32278;
/// What the slot holds until the game sets it: `xor eax, eax; ret`.
const START_SCRIPT_STUB: (usize, &[u8]) = (0x4810, &[0x31, 0xC0, 0xC3]);
const SCRIPT_FADE_OUT: (usize, &[u8]) = (0x3CE15F0, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x70]);
const SAVE_CATALOG: (usize, &[u8]) = (0x28D12FB, &[0xE8, 0x2C, 0xE3, 0xD0, 0x02]);
// Save writes (Codex, mission 11). The shared request still queues its worker, as the
// game expects; each worker (Xbox container and file) first calls a small helper we put
// in the code's padding. For a SARC (story save) or GA name it marks the request finished
// (state 5) and returns success before any storage is opened; other names (profile)
// write as before. Completing at admission instead overflowed a stack at the autosave.
const XBOX_WORKER: (usize, &[u8]) = (
    0x28D1F3C,
    &[
        0xE8, 0xEF, 0x00, 0x00, 0x00, 0x84, 0xC0, 0x0F, 0x84, 0xAC, 0x00, 0x00, 0x00, 0x8B, 0x96,
        0x58, 0x07, 0x00, 0x00, 0x48, 0x8B, 0x8E, 0x48, 0x06, 0x00, 0x00, 0x45, 0x31, 0xC0, 0x31,
        0xFF, 0xE8, 0xA0, 0xF9, 0x4F, 0x02, 0x48, 0x8D, 0x5C, 0x24, 0x28, 0x48, 0x89, 0xD9, 0x89,
        0x43, 0x08,
    ],
);
// Written at 0x28D1F49, over `mov edx; mov rcx; xor r8d` only: `call helper;
// test al, al; jz +7; xor eax, eax; jmp`. `jz` lands on the title's own
// `xor edi, edi; call 0x144DD1900` at 0x28D1F59, left where it was, so a
// thread already inside that call returns to the instruction it expects even
// when the patch is written live or rolled back (#52).
const XBOX_WORKER_NEW: (usize, &[u8]) = (
    0x28D1F49,
    &[0xE8, 0xBA, 0xDD, 0xD2, 0x02, 0x84, 0xC0, 0x74, 0x07, 0x31, 0xC0, 0xE9, 0x95, 0x00, 0x00, 0x00],
);
const XBOX_HELPER: (usize, &[u8]) = (
    0x55FFD08,
    &[
        0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
    ],
);
const XBOX_HELPER_NEW: &[u8] = &[
    0x81, 0xBE, 0xD8, 0x03, 0x00, 0x00, 0x53, 0x41, 0x52, 0x43, 0x74, 0x1E, 0x66, 0x81, 0xBE, 0xD8,
    0x03, 0x00, 0x00, 0x47, 0x41, 0x74, 0x13, 0x8B, 0x96, 0x58, 0x07, 0x00, 0x00, 0x48, 0x8B, 0x8E,
    0x48, 0x06, 0x00, 0x00, 0x45, 0x31, 0xC0, 0x31, 0xC0, 0xC3, 0xC7, 0x06, 0x05, 0x00, 0x00, 0x00,
    0xB8, 0x01, 0x00, 0x00, 0x00, 0xC3,
];
const FILE_WORKER: (usize, &[u8]) = (
    0x28D2219,
    &[
        0x4C, 0x8B, 0x86, 0x98, 0x00, 0x00, 0x00, 0x4C, 0x8D, 0x8E, 0xD8, 0x03, 0x00, 0x00, 0x48,
        0x8D, 0x15, 0x71, 0xAB, 0xEA, 0x03, 0x48, 0x8D, 0x4C, 0x24, 0x40, 0xE8, 0xE8, 0xA9, 0x57,
        0x02,
    ],
);
// Written over the 26 bytes before the title's call at 0x28D2233, which stays
// in place for the same reason (#52): `call helper; test al, al; jz` to that
// call; `mov dword [rsi], 5; mov edi, 1; jmp`; a 4-byte NOP.
const FILE_WORKER_NEW: &[u8] = &[
    0xE8, 0x67, 0xD0, 0xD2, 0x02, 0x84, 0xC0, 0x74, 0x11, 0xC7, 0x06, 0x05, 0x00, 0x00, 0x00, 0xBF,
    0x01, 0x00, 0x00, 0x00, 0xEB, 0x2D, 0x0F, 0x1F, 0x40, 0x00,
];
const FILE_HELPER: (usize, &[u8]) = (
    0x55FF285,
    &[
        0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
        0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC,
    ],
);
const FILE_HELPER_NEW: &[u8] = &[
    0x81, 0xBE, 0xD8, 0x03, 0x00, 0x00, 0x53, 0x41, 0x52, 0x43, 0x74, 0x28, 0x66, 0x81, 0xBE, 0xD8,
    0x03, 0x00, 0x00, 0x47, 0x41, 0x74, 0x1D, 0x4C, 0x8B, 0x86, 0x98, 0x00, 0x00, 0x00, 0x4C, 0x8D,
    0x8E, 0xD8, 0x03, 0x00, 0x00, 0x48, 0x8D, 0x15, 0xEE, 0xDA, 0x17, 0x01, 0x48, 0x8D, 0x4C, 0x24,
    0x48, 0x31, 0xC0, 0xC3, 0xB8, 0x01, 0x00, 0x00, 0x00, 0xC3,
];
const HUD_RENDER: (usize, &[u8]) = (0xFDAD31, &[0xE8, 0x5A, 0xAC, 0x2D, 0x02]);

const NOP5: [u8; 5] = [0x0F, 0x1F, 0x44, 0x00, 0x00];
const JMP: [u8; 1] = [0xEB];
const RET: [u8; 1] = [0xC3];
const EMPTY_CATALOG: [u8; 5] = [0x31, 0xC0, 0x90, 0x90, 0x90]; // xor eax, eax

/// Image size the patches need, so a smaller image is refused before any read.
pub const NEEDED_IMAGE_SIZE: u64 = START_SCRIPT_SLOT as u64 + 8;

const PROLOGUE_SCRIPTS: [u32; 5] = [
    0xF024C932, // introcredits: the opening cinematic
    0xB5DDD565, // introprologue: the prologue mission
    0x889F3695, // compoundpttyhouselockup: the prison
    0xCBC14F15, // compoundpttyabandonedcommunitycenter
    0x71BD9CF7, // started with introprologue
];

type StartScript = unsafe extern "C" fn(u64, *mut core::ffi::c_void) -> u64;

static BASE: AtomicUsize = AtomicUsize::new(0);
static START_ORIGINAL: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(core::ptr::null_mut());

unsafe extern "C" fn start_script(name: u64, arguments: *mut core::ffi::c_void) -> u64 {
    if PROLOGUE_SCRIPTS.contains(&(name as u32)) {
        return 0;
    }
    let original = START_ORIGINAL.load(Ordering::Acquire);
    // SAFETY: set to the game's own function before this one is put in the slot.
    unsafe {
        core::mem::transmute::<*mut core::ffi::c_void, StartScript>(original)(name, arguments)
    }
}

/// The pointer is filled while the game starts up: wait for it, then take its place.
fn wrap_start_script() {
    let base = BASE.load(Ordering::Acquire);
    let slot = (base + START_SCRIPT_SLOT) as *mut usize;
    let stub = base + START_SCRIPT_STUB.0;
    for _ in 0..600_000 {
        // SAFETY: inside the title's image (size checked by the caller).
        let current = unsafe { core::ptr::read_volatile(slot) };
        if current != 0 && current != stub {
            START_ORIGINAL.store(current as *mut _, Ordering::Release);
            unsafe { core::ptr::write_volatile(slot, start_script as *const () as usize) };
            eprintln!("virage: prologue scripts refused");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    eprintln!("virage: start-script pointer never set; prologue not refused");
}

/// Selects whether the file-save worker can be patched without taking over a
/// code cave used by another module. `None` means the title is not the build we
/// support; `Some(false)` is the LMB-compatible path.
fn file_save_patch_mode(file_worker_available: bool, file_helper_available: bool) -> Option<bool> {
    if !file_worker_available {
        None
    } else {
        Some(file_helper_available)
    }
}

/// Patches the title mapped at `base`.
///
/// LMB uses the title's padding as a private replacement room. That room overlaps
/// VIrage's file-save helper, so the helper is optional: if LMB owns it, keep the
/// startup patches and leave file writes to the title instead of aborting the
/// complete boot patch.
pub fn install(base: usize) -> bool {
    BASE.store(base, Ordering::Release);
    let file_helper_available = matches(base + FILE_HELPER.0, FILE_HELPER.1);
    let file_worker_available = matches(base + FILE_WORKER.0, FILE_WORKER.1);
    let Some(patch_file_saves) = file_save_patch_mode(file_worker_available, file_helper_available)
    else {
        eprintln!("virage: file worker and helper are not the expected build; nothing patched");
        return false;
    };
    let sites = [
        ("phase 3 wait", PHASE3_WAIT),
        ("phase 13 wait", PHASE13_WAIT),
        ("front-end graph", SUBMIT_GRAPH),
        ("start-script stub", START_SCRIPT_STUB),
        ("script fade out", SCRIPT_FADE_OUT),
        ("save catalogue", SAVE_CATALOG),
        ("xbox worker", XBOX_WORKER),
        ("xbox helper", XBOX_HELPER),
        ("HUD render", HUD_RENDER),
    ];
    // Check every site first, so another build is left entirely as it is.
    for (name, (rva, bytes)) in sites {
        if !matches(base + rva, bytes) {
            eprintln!("virage: {name}: unexpected code, nothing patched (another build?)");
            return false;
        }
    }
    if !patch_file_saves {
        eprintln!(
            "virage: file helper is occupied by another module; skipping file-save worker patch; the title's own save writes stay on"
        );
    }
    let written = write(base + PHASE3_WAIT.0 + 2, &JMP)
        && write(base + PHASE13_WAIT.0 + 2, &JMP)
        && write(base + SUBMIT_GRAPH.0, &NOP5)
        && write(base + SCRIPT_FADE_OUT.0, &RET)
        && write(base + SAVE_CATALOG.0, &EMPTY_CATALOG)
        && write(base + XBOX_HELPER.0, XBOX_HELPER_NEW)
        && write(base + XBOX_WORKER_NEW.0, XBOX_WORKER_NEW.1)
        && write(base + HUD_RENDER.0, &NOP5)
        && (!patch_file_saves
            || (write(base + FILE_HELPER.0, FILE_HELPER_NEW)
                && write(base + FILE_WORKER.0, FILE_WORKER_NEW)));
    if !written {
        return false;
    }
    std::thread::spawn(wrap_start_script);
    eprintln!("virage: startup screens, script fade-outs, saves and HUD disabled");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a short `jz` at offset `jz` of `patch` lands, as an offset.
    fn short_jump_target(patch: &[u8], jz: usize) -> usize {
        assert_eq!(patch[jz], 0x74, "jz rel8 expected");
        jz + 2 + usize::from(patch[jz + 1])
    }

    #[test]
    fn the_worker_patches_leave_the_titles_calls_where_they_were() {
        // XBOX worker: the title's `xor edi, edi; call 0x144DD1900` at 0x28D1F59.
        let (site, original) = XBOX_WORKER;
        let (at, patch) = XBOX_WORKER_NEW;
        let call = 0x28D1F59 - site;
        assert_eq!(&original[call..call + 3], &[0x31, 0xFF, 0xE8]);
        assert!(at >= site && at - site + patch.len() <= call, "the patch overwrites the call");
        assert_eq!(at - site + short_jump_target(patch, 7), call);
        assert_eq!(&patch[..5], &[0xE8, 0xBA, 0xDD, 0xD2, 0x02]);
        // The helper the patch calls: 0x28D1F4E + rel32 = XBOX_HELPER.
        let rel = i32::from_le_bytes(patch[1..5].try_into().unwrap());
        assert_eq!((at + 5).wrapping_add_signed(rel as isize), XBOX_HELPER.0);

        // File worker: the title's call at 0x28D2233 (offset 26).
        let (site, original) = FILE_WORKER;
        let call = 0x28D2233 - site;
        assert_eq!(original[call], 0xE8);
        assert!(FILE_WORKER_NEW.len() <= call, "the patch overwrites the call");
        assert_eq!(short_jump_target(FILE_WORKER_NEW, 7), call);
        let rel = i32::from_le_bytes(FILE_WORKER_NEW[1..5].try_into().unwrap());
        assert_eq!((site + 5).wrapping_add_signed(rel as isize), FILE_HELPER.0);
        // The jump past the save load still lands at the same place.
        assert_eq!(FILE_WORKER_NEW[20], 0xEB);
        assert_eq!(20 + 2 + usize::from(FILE_WORKER_NEW[21]), 67);
    }

    #[test]
    fn an_occupied_file_helper_only_disables_the_file_save_patch() {
        assert_eq!(file_save_patch_mode(true, true), Some(true));
        assert_eq!(file_save_patch_mode(true, false), Some(false));
        assert_eq!(file_save_patch_mode(false, true), None);
        assert_eq!(file_save_patch_mode(false, false), None);
    }
}
