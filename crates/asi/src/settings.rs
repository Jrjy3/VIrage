// SPDX-License-Identifier: GPL-3.0-or-later
//! The settings reader (F6): copies the title's settings in effect out of
//! its memory. It only reads, never writes, and runs only when the build
//! check matched every one of its code sites ([`BuildCheck::settings_ready`]).
//!
//! The path, every step from `title::settings` and proven by a code site:
//! the `.data` holder pointer, the manager at holder `+0x08` (its vtable must
//! be this build's manager vtable), the current block at manager `+0x848`
//! (`0x6F8` bytes, its vtable must be the block vtable), the two change flags
//! at `+0x2488` / `+0x248B`, then the applied output size, render size and
//! scaling mode from their `.data` globals. The title may apply a change on
//! its own thread meanwhile, so a copy counts only when two reads in a row
//! agree.

use std::time::Duration;

use benchflight_model::settings::{BLOCK_SIZE, Raw};

use crate::image::{BuildCheck, Memory};
use crate::mem;
use crate::title::settings as t;

/// Double reads tried before giving up, and the pause after a failed one.
const ATTEMPTS: u32 = 5;
const RETRY: Duration = Duration::from_millis(2);

/// Reads the settings of one checked image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reader {
    base: usize,
}

impl Reader {
    /// The reader of a checked image, or why it stays off.
    pub fn new(check: &BuildCheck) -> Result<Self, String> {
        if check.settings_ready() {
            Ok(Self { base: check.image.base })
        } else {
            Err(format!("settings reader off: {}", check.settings_problems().join("; ")))
        }
    }

    /// One consistent copy of the settings: two reads in a row that agree.
    pub fn read(&self, m: &impl Memory, mut sleep: impl FnMut(Duration)) -> Result<Raw, String> {
        for attempt in 1..=ATTEMPTS {
            let first = self.read_once(m)?;
            if self.read_once(m)? == first {
                return Ok(first);
            }
            if attempt < ATTEMPTS {
                sleep(RETRY);
            }
        }
        Err(format!("the settings changed during {ATTEMPTS} double reads"))
    }

    fn read_once(&self, m: &impl Memory) -> Result<Raw, String> {
        let base = self.base;
        let holder = u64_at(m, base + t::HOLDER).ok_or("settings holder pointer unreadable")?;
        if !mem::ptr_ok(holder) {
            return Err("settings holder not created yet".to_owned());
        }
        let mgr = u64_at(m, holder as usize + t::HOLDER_MANAGER).ok_or("settings holder unreadable")?;
        if !mem::ptr_ok(mgr) {
            return Err("settings manager not created yet".to_owned());
        }
        let mgr = mgr as usize;
        if u64_at(m, mgr) != Some((base + t::MANAGER_VTABLE) as u64) {
            return Err("the settings manager has an unexpected vtable".to_owned());
        }
        let mut block = vec![0u8; BLOCK_SIZE];
        if !m.read(mgr + t::CURRENT_BLOCK, &mut block) {
            return Err("settings block unreadable".to_owned());
        }
        if block[..8] != ((base + t::BLOCK_VTABLE) as u64).to_le_bytes() {
            return Err("the settings block has an unexpected vtable".to_owned());
        }
        let flag = |offset: usize, what: &str| match u8_at(m, mgr + offset) {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            Some(v) => Err(format!("settings flag {what} holds {v}, not 0 or 1")),
            None => Err(format!("settings flag {what} unreadable")),
        };
        let global = |rva: usize| u32_at(m, base + rva).ok_or_else(|| format!("settings global {rva:#x} unreadable"));
        Ok(Raw {
            block,
            pending_apply: flag(t::PENDING_APPLY, "pending apply")?,
            restart_pending: flag(t::RESTART_PENDING, "restart pending")?,
            output: [global(t::OUTPUT_W)?, global(t::OUTPUT_H)?],
            render: [global(t::RENDER_W)?, global(t::RENDER_H)?],
            scaling_applied: global(t::SCALING_APPLIED)?,
        })
    }
}

fn u64_at(m: &impl Memory, addr: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    m.read(addr, &mut b).then(|| u64::from_le_bytes(b))
}

fn u32_at(m: &impl Memory, addr: usize) -> Option<u32> {
    let mut b = [0u8; 4];
    m.read(addr, &mut b).then(|| u32::from_le_bytes(b))
}

fn u8_at(m: &impl Memory, addr: usize) -> Option<u8> {
    let mut b = [0u8; 1];
    m.read(addr, &mut b).then_some(b[0])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;

    use benchflight_model::settings::{BASE_PROFILE_OFFSET, FIELDS, Preset, SERIES_X_PROFILE, Snapshot, snapshot_problems};

    use crate::image::tests::{FakeMemory, Reservation};
    use crate::image::{BaseSource, Image, Process, verify_build};
    use crate::mem::Region;
    use crate::title;

    /// Where the fake title keeps its settings holder and manager.
    const HEAP: usize = 0x2_0000_0000;
    const MANAGER: usize = HEAP + 0x1000;

    pub(crate) fn put(block: &mut [u8], key: &str, bytes: &[u8]) {
        let f = FIELDS.iter().find(|f| f.key() == key).unwrap();
        block[f.offset..f.offset + bytes.len()].copy_from_slice(bytes);
    }

    /// A settings block as the title holds it: Series X, 2560x1440,
    /// `Mode2o3`, motion blur off, high hair, low RT shadows.
    pub(crate) fn sample_block(base: usize) -> Vec<u8> {
        let mut b = vec![0u8; BLOCK_SIZE];
        b[..8].copy_from_slice(&((base + t::BLOCK_VTABLE) as u64).to_le_bytes());
        b[BASE_PROFILE_OFFSET..BASE_PROFILE_OFFSET + 4].copy_from_slice(&SERIES_X_PROFILE.to_le_bytes());
        put(&mut b, "video.resolutionFullscreen", &[2560u32.to_le_bytes(), 1440u32.to_le_bytes()].concat());
        put(&mut b, "advanced.scalingMode", &2u32.to_le_bytes());
        put(&mut b, "graphics.hairQuality", &2u32.to_le_bytes());
        b
    }

    /// The applied values that go with [`sample_block`].
    pub(crate) const APPLIED: [(usize, u32); 5] = [
        (t::OUTPUT_W, 2560),
        (t::OUTPUT_H, 1440),
        (t::RENDER_W, 1706),
        (t::RENDER_H, 960),
        (t::SCALING_APPLIED, 2),
    ];

    /// A verified title at `base` whose settings manager holds `block`.
    pub(crate) fn fake_title(base: usize, block: &[u8]) -> FakeMemory {
        let mut m = FakeMemory::title_at(base, true);
        m.region(HEAP, HEAP, 0x10000, false, true);
        m.map(base + t::HOLDER, &(HEAP as u64).to_le_bytes());
        m.map(HEAP + t::HOLDER_MANAGER, &(MANAGER as u64).to_le_bytes());
        m.map(MANAGER, &((base + t::MANAGER_VTABLE) as u64).to_le_bytes());
        m.map(MANAGER + t::CURRENT_BLOCK, block);
        for (rva, v) in APPLIED {
            m.map(base + rva, &v.to_le_bytes());
        }
        m
    }

    /// Changes one field of the block in effect, as the title's apply does.
    pub(crate) fn set_live_field(m: &mut FakeMemory, key: &str, bytes: &[u8]) {
        let f = FIELDS.iter().find(|f| f.key() == key).unwrap();
        m.map(MANAGER + t::CURRENT_BLOCK + f.offset, bytes);
    }

    /// The reader of a title at `base`, as `worker::setup` creates it.
    pub(crate) fn reader(m: &impl Memory, base: usize) -> Reader {
        Reader::new(&verify_build(m, Image { base, source: BaseSource::Preferred, pe: None })).unwrap()
    }

    fn no_retry(_: Duration) {
        panic!("a quiet title needs no second double read");
    }

    #[test]
    fn reads_the_block_in_effect_and_the_applied_values() {
        let base = title::PREFERRED_BASE;
        let mut m = fake_title(base, &sample_block(base));
        let r = reader(&m, base);
        let raw = r.read(&m, no_retry).unwrap();
        assert_eq!(raw.block, sample_block(base));
        assert_eq!((raw.pending_apply, raw.restart_pending), (false, false));
        assert_eq!((raw.output, raw.render, raw.scaling_applied), ([2560, 1440], [1706, 960], 2));
        let s = Snapshot::decode(&raw).unwrap();
        let label = s.label("FG:Off");
        assert!(label.starts_with("1440p | Render 1706x960 | Base:X | RT:Low | Hair:High | MB:Off | FG:Off | cfg#"), "{label}");
        assert!(snapshot_problems(&s, Preset::High1440).is_empty());
        // Both change flags, as the title sets them.
        m.map(MANAGER + t::PENDING_APPLY, &[1]);
        m.map(MANAGER + t::RESTART_PENDING, &[1]);
        let raw = r.read(&m, no_retry).unwrap();
        assert_eq!((raw.pending_apply, raw.restart_pending), (true, true));
        let s = Snapshot::decode(&raw).unwrap();
        assert_eq!(
            snapshot_problems(&s, Preset::High1440),
            ["settings changes wait for a game restart", "a settings change was being applied"]
        );
        // A relocated image: every pointer and vtable follows the base.
        let moved = 0x7FF6_3000_0000usize;
        let m = fake_title(moved, &sample_block(moved));
        assert_eq!(reader(&m, moved).read(&m, no_retry).unwrap().block, sample_block(moved));
    }

    #[test]
    fn refuses_anything_but_this_builds_settings_manager() {
        let base = title::PREFERRED_BASE;
        let fails = |edit: &dyn Fn(&mut FakeMemory), why: &str| {
            let mut m = fake_title(base, &sample_block(base));
            edit(&mut m);
            let err = reader(&m, base).read(&m, no_retry).unwrap_err();
            assert!(err.contains(why), "{err}");
        };
        fails(&|m| m.map(base + t::HOLDER, &[0; 8]), "holder not created yet");
        fails(&|m| m.map(HEAP + t::HOLDER_MANAGER, &[0; 8]), "manager not created yet");
        fails(&|m| m.map(HEAP + t::HOLDER_MANAGER, &(MANAGER as u64 + 4).to_le_bytes()), "manager not created yet");
        fails(&|m| m.map(MANAGER, &((base + t::BLOCK_VTABLE) as u64).to_le_bytes()), "manager has an unexpected vtable");
        fails(&|m| m.map(MANAGER + t::CURRENT_BLOCK, &[0; 8]), "block has an unexpected vtable");
        fails(&|m| m.map(MANAGER + t::RESTART_PENDING, &[2]), "restart pending holds 2");
        // The manager pointer leads into unmapped memory.
        fails(&|m| m.map(HEAP + t::HOLDER_MANAGER, &0x3_0000_0000u64.to_le_bytes()), "manager has an unexpected vtable");
        let mut m = fake_title(base, &sample_block(base));
        m.regions.retain(|r: &Region| r.base != HEAP);
        m.region(HEAP, HEAP, 0x1000 + t::CURRENT_BLOCK + 0x100, false, true);
        assert_eq!(reader(&m, base).read(&m, no_retry).unwrap_err(), "settings block unreadable");
    }

    /// The title applying a change while the reader copies: the block reads
    /// differently `changes` times.
    struct Changing<'a> {
        inner: &'a FakeMemory,
        block_reads: Cell<u32>,
        changes: u32,
    }

    impl Memory for Changing<'_> {
        fn read(&self, addr: usize, buf: &mut [u8]) -> bool {
            let ok = self.inner.read(addr, buf);
            if ok && addr == MANAGER + t::CURRENT_BLOCK {
                let n = self.block_reads.get() + 1;
                self.block_reads.set(n);
                if n <= self.changes {
                    buf[0x500] = n as u8;
                }
            }
            ok
        }
        fn regions(&self) -> Vec<Region> {
            self.inner.regions()
        }
        fn writable(&self, addr: usize, len: usize) -> bool {
            self.inner.writable(addr, len)
        }
    }

    #[test]
    fn a_change_during_the_copy_is_read_again() {
        let base = title::PREFERRED_BASE;
        let m = fake_title(base, &sample_block(base));
        let r = reader(&m, base);
        // The first double read sees two different blocks, the second agrees.
        let changing = Changing { inner: &m, block_reads: Cell::new(0), changes: 2 };
        let pauses = Cell::new(0);
        let raw = r.read(&changing, |d| {
            assert_eq!(d, RETRY);
            pauses.set(pauses.get() + 1);
        });
        assert_eq!(raw.unwrap().block, sample_block(base));
        assert_eq!((changing.block_reads.get(), pauses.get()), (4, 1));
        // A title that never stops changing: a clear error, no endless loop.
        let changing = Changing { inner: &m, block_reads: Cell::new(0), changes: u32::MAX };
        let pauses = Cell::new(0);
        let err = r.read(&changing, |_| pauses.set(pauses.get() + 1)).unwrap_err();
        assert_eq!(err, "the settings changed during 5 double reads");
        assert_eq!((changing.block_reads.get(), pauses.get()), (2 * ATTEMPTS, ATTEMPTS - 1));
    }

    #[test]
    fn the_reader_stays_off_without_its_sites() {
        let base = title::PREFERRED_BASE;
        let mut m = fake_title(base, &sample_block(base));
        m.map(base + t::UPDATE.rva, &[0x90]);
        let check = verify_build(&m, Image { base, source: BaseSource::Preferred, pe: None });
        assert!(check.verified());
        let err = Reader::new(&check).unwrap_err();
        assert_eq!(err, format!("settings reader off: settings:update (rva {:#x}): bytes differ", t::UPDATE.rva));
    }

    /// The same read through `ReadProcessMemory` on real pages of this
    /// process: a synthetic image plus a holder and a manager in its `.data`.
    #[test]
    fn reads_real_memory_of_this_process() {
        let r = Reservation::new();
        let base = r.base;
        let heap = base + 0x0690_0000;
        let manager = heap + 0x1000;
        let mut used = title::DATA_GLOBALS.iter().chain(&t::GLOBALS);
        assert!(used.all(|&(rva, _)| base + rva < heap || base + rva >= manager + 0x3000));
        let check = verify_build(&Process, Image { base, source: BaseSource::AllocationScan, pe: None });
        let reader = Reader::new(&check).unwrap();
        assert_eq!(reader.read(&Process, no_retry).unwrap_err(), "settings holder not created yet");
        r.write(base + t::HOLDER, &(heap as u64).to_le_bytes());
        r.write(heap + t::HOLDER_MANAGER, &(manager as u64).to_le_bytes());
        r.write(manager, &((base + t::MANAGER_VTABLE) as u64).to_le_bytes());
        r.write(manager + t::CURRENT_BLOCK, &sample_block(base));
        r.write(manager + t::PENDING_APPLY, &[0, 0, 0, 0]);
        for (rva, v) in APPLIED {
            r.write(base + rva, &v.to_le_bytes());
        }
        let raw = reader.read(&Process, no_retry).unwrap();
        assert_eq!(raw.block, sample_block(base));
        assert_eq!((raw.output, raw.render, raw.scaling_applied), ([2560, 1440], [1706, 960], 2));
        let s = Snapshot::decode(&raw).unwrap();
        assert!(s.label("FG:?").starts_with("1440p | Render 1706x960 | Base:X | "));
    }
}
