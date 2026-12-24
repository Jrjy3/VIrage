// SPDX-License-Identifier: GPL-3.0-or-later
//! Finding and verifying the title image (build 1.0.2.1) in the address
//! space, without trusting any port-specific API.
//!
//! Search order:
//! 0. a port-supplied base hint from `victory_on_title_mapped` /
//!    `kelvaroq_on_title_mapped`, if one was received,
//! 1. the preferred base `0x140000000`,
//! 2. the process module handle (some ports return the game, some their own
//!    executable, some `NULL`),
//! 3. every allocation start (`VirtualQuery` walk) whose PE header carries the
//!    exact identity of the build (machine, timestamp, `SizeOfImage`,
//!    checksum, entry point),
//! 4. if no header matches (headers wiped or never mapped): the two code
//!    anchors at their fixed page offsets inside executable memory.
//!
//! A header alone is not enough: the code anchors must match too, otherwise
//! the image is mapped but not yet decrypted/relocated and the caller keeps
//! polling (roadmap A1, patient polling).

use std::time::Duration;

use crate::hook::{self, Collision};
use crate::mem::{self, Region};
use crate::title::{self, CodeSite};

/// Bytes read for a PE header probe.
const HEADER_BYTES: usize = 0x400;
const PAGE: usize = 0x1000;

/// Read access to an address space: the real process or a synthetic one.
pub trait Memory {
    fn read(&self, addr: usize, buf: &mut [u8]) -> bool;
    /// All regions in address order.
    fn regions(&self) -> Vec<Region>;
    fn writable(&self, addr: usize, len: usize) -> bool;
}

/// The running process.
pub struct Process;

impl Memory for Process {
    fn read(&self, addr: usize, buf: &mut [u8]) -> bool {
        mem::read_into(addr, buf)
    }
    fn regions(&self) -> Vec<Region> {
        mem::regions()
    }
    fn writable(&self, addr: usize, len: usize) -> bool {
        mem::range_writable(addr, len)
    }
}

/// Where the image base was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseSource {
    PortCallback,
    Preferred,
    ModuleHandle,
    AllocationScan,
    AnchorScan,
}

impl BaseSource {
    pub fn name(self) -> &'static str {
        match self {
            Self::PortCallback => "port_callback",
            Self::Preferred => "preferred",
            Self::ModuleHandle => "module_handle",
            Self::AllocationScan => "allocation_scan",
            Self::AnchorScan => "anchor_scan",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image {
    pub base: usize,
    pub source: BaseSource,
    /// Header identity if the PE header is present.
    pub pe: Option<PeHeader>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeHeader {
    pub machine: u16,
    pub timestamp: u32,
    pub size_of_image: u32,
    pub checksum: u32,
    pub entry_rva: u32,
}

impl PeHeader {
    /// Exactly title build 1.0.2.1.
    pub fn is_title(&self) -> bool {
        self.machine == title::PE_MACHINE_AMD64
            && self.timestamp == title::PE_TIMESTAMP
            && self.size_of_image == title::PE_SIZE_OF_IMAGE
            && self.checksum == title::PE_CHECKSUM
            && self.entry_rva == title::PE_ENTRY_RVA
    }
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// Parses the identity fields of a PE32+ header (`None` for anything else).
pub fn parse_pe(h: &[u8]) -> Option<PeHeader> {
    if h.get(0..2)? != b"MZ" {
        return None;
    }
    let nt = u32_at(h, 0x3C)? as usize;
    if !(0x40..=0x300).contains(&nt) || h.get(nt..nt + 4)? != b"PE\0\0" {
        return None;
    }
    let coff = nt + 4;
    let opt = coff + 20;
    if u16_at(h, opt)? != 0x20B {
        return None;
    }
    Some(PeHeader {
        machine: u16_at(h, coff)?,
        timestamp: u32_at(h, coff + 4)?,
        entry_rva: u32_at(h, opt + 16)?,
        size_of_image: u32_at(h, opt + 56)?,
        checksum: u32_at(h, opt + 64)?,
    })
}

fn read_vec(m: &impl Memory, addr: usize, len: usize) -> Option<Vec<u8>> {
    let mut b = vec![0u8; len];
    m.read(addr, &mut b).then_some(b)
}

fn site_matches(m: &impl Memory, base: usize, s: &CodeSite) -> bool {
    base.checked_add(s.rva)
        .and_then(|a| read_vec(m, a, s.bytes.len()))
        .is_some_and(|b| b == s.bytes)
}

/// Both code anchors match at `base`.
pub fn anchors_match(m: &impl Memory, base: usize) -> bool {
    title::ANCHORS.iter().all(|a| site_matches(m, base, a))
}

fn header_at(m: &impl Memory, base: usize) -> Option<PeHeader> {
    read_vec(m, base, HEADER_BYTES)
        .and_then(|h| parse_pe(&h))
        .filter(PeHeader::is_title)
}

/// Result of one discovery pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Found(Image),
    /// The build's header is mapped but its code does not match (yet).
    HeaderOnly(usize),
    NotFound,
}

/// Probes a port-supplied image base (`victory_on_title_mapped` /
/// `kelvaroq_on_title_mapped`). Victory maps the title as a DLL, so its
/// header can differ from the original executable. Use the anchor scan's
/// identity rule at this known base. Preparation still verifies the build
/// and all required patch sites before writing anything.
pub fn probe_hint(m: &impl Memory, base: usize) -> Probe {
    if base == 0 {
        return Probe::NotFound;
    }
    let pe = header_at(m, base);
    if anchors_match(m, base) {
        Probe::Found(Image {
            base,
            source: BaseSource::PortCallback,
            pe,
        })
    } else if pe.is_some() {
        Probe::HeaderOnly(base)
    } else {
        Probe::NotFound
    }
}

/// One discovery pass over the address space, checking a port-supplied
/// `port_hint` first when available.
pub fn discover_with_hint(
    m: &impl Memory,
    port_hint: Option<usize>,
    module_handle: Option<usize>,
    anchor_scan: bool,
) -> Probe {
    let mut header_only = None;
    if let Some(hint) = port_hint.filter(|&h| h != 0) {
        match probe_hint(m, hint) {
            Probe::Found(img) => return Probe::Found(img),
            Probe::HeaderOnly(b) => {
                header_only.get_or_insert(b);
            }
            Probe::NotFound => {}
        }
    }
    let mut try_base = |base: usize, source: BaseSource| -> Option<Image> {
        let pe = header_at(m, base)?;
        if anchors_match(m, base) {
            Some(Image { base, source, pe: Some(pe) })
        } else {
            header_only.get_or_insert(base);
            None
        }
    };
    if Some(title::PREFERRED_BASE) != port_hint
        && let Some(img) = try_base(title::PREFERRED_BASE, BaseSource::Preferred)
    {
        return Probe::Found(img);
    }
    if let Some(h) = module_handle.filter(|&h| h != 0 && h != title::PREFERRED_BASE && Some(h) != port_hint)
        && let Some(img) = try_base(h, BaseSource::ModuleHandle)
    {
        return Probe::Found(img);
    }
    let regions = m.regions();
    for r in regions.iter().filter(|r| r.readable && r.base == r.alloc_base) {
        if r.base == title::PREFERRED_BASE || Some(r.base) == module_handle || Some(r.base) == port_hint {
            continue;
        }
        if let Some(img) = try_base(r.base, BaseSource::AllocationScan) {
            return Probe::Found(img);
        }
    }
    if anchor_scan && let Some(base) = scan_anchors(m, &regions) {
        return Probe::Found(Image {
            base,
            source: BaseSource::AnchorScan,
            pe: header_at(m, base),
        });
    }
    header_only.map_or(Probe::NotFound, Probe::HeaderOnly)
}

/// One discovery pass over the address space.
pub fn discover(m: &impl Memory, module_handle: Option<usize>, anchor_scan: bool) -> Probe {
    discover_with_hint(m, None, module_handle, anchor_scan)
}

/// A mapped image is at least page aligned, so the first anchor can only sit
/// at its fixed page offset: one short read per executable page.
fn scan_anchors(m: &impl Memory, regions: &[Region]) -> Option<usize> {
    let first = &title::ANCHORS[0];
    let page_off = first.rva % PAGE;
    let mut buf = vec![0u8; first.bytes.len()];
    for r in regions.iter().filter(|r| r.executable && r.readable) {
        let mut page = r.base & !(PAGE - 1);
        while page < r.base + r.size {
            let at = page + page_off;
            if at >= r.base
                && at + buf.len() <= r.base + r.size
                && at >= first.rva
                && m.read(at, &mut buf)
                && buf == first.bytes
            {
                let base = at - first.rva;
                if anchors_match(m, base) {
                    return Some(base);
                }
            }
            page += PAGE;
        }
    }
    None
}

/// State of one verified code site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteState {
    Ok,
    /// Another tool patched the entry.
    Hooked(Collision),
    /// Different bytes: not build 1.0.2.1 or modified code.
    Mismatch,
    Unreadable,
}

impl SiteState {
    pub fn describe(&self) -> String {
        match self {
            Self::Ok => "ok".to_owned(),
            Self::Hooked(c) => format!("hooked by another tool ({c})"),
            Self::Mismatch => "bytes differ".to_owned(),
            Self::Unreadable => "unreadable".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteCheck {
    pub name: &'static str,
    pub rva: usize,
    pub state: SiteState,
}

/// Everything known about the image before any hook is installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildCheck {
    pub image: Image,
    pub anchors: bool,
    pub sites: Vec<SiteCheck>,
    /// Every `.data` global the benchmark touches is committed and writable.
    pub data_ok: bool,
    /// The settings reader's sites (`title::settings::SITES`): a mismatch
    /// switches the settings reader off, never the benchmark.
    pub settings_sites: Vec<SiteCheck>,
    /// Both manager vtable slots point to their verified functions.
    pub settings_vtables_ok: bool,
    /// Every `.data` global the settings reader reads is readable.
    pub settings_globals_ok: bool,
    /// The start-up skip's sites (`title::startup::SITES`): a mismatch
    /// switches the start-up skip off, never the benchmark.
    pub startup_sites: Vec<SiteCheck>,
    /// Every `.data` global the start-up skip reads is readable.
    pub startup_globals_ok: bool,
}

impl BuildCheck {
    pub fn verified(&self) -> bool {
        let identity = self.image.pe.is_none_or(|p| p.is_title());
        identity && self.anchors && self.data_ok && self.sites.iter().all(|s| s.state == SiteState::Ok)
    }

    /// Human-readable problems (empty when verified).
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.anchors {
            out.push("code anchors do not match build 1.0.2.1".to_owned());
        }
        if !self.data_ok {
            out.push(".data globals are not writable".to_owned());
        }
        for s in self.sites.iter().filter(|s| s.state != SiteState::Ok) {
            out.push(format!("{} (rva {:#x}): {}", s.name, s.rva, s.state.describe()));
        }
        out
    }

    /// The settings reader may run: the build is verified and every
    /// settings site, vtable slot and global matches.
    pub fn settings_ready(&self) -> bool {
        self.verified()
            && self.settings_vtables_ok
            && self.settings_globals_ok
            && self.settings_sites.iter().all(|s| s.state == SiteState::Ok)
    }

    /// Why the settings reader stays off (empty when it may run).
    pub fn settings_problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.verified() {
            out.push("the build check failed".to_owned());
        }
        for s in self.settings_sites.iter().filter(|s| s.state != SiteState::Ok) {
            out.push(format!("{} (rva {:#x}): {}", s.name, s.rva, s.state.describe()));
        }
        if !self.settings_vtables_ok {
            out.push("the settings manager vtable does not point to the verified functions".to_owned());
        }
        if !self.settings_globals_ok {
            out.push("the settings globals are not readable".to_owned());
        }
        out
    }

    /// The start-up skip may run: the build is verified and every start-up
    /// site and global matches.
    pub fn startup_ready(&self) -> bool {
        self.verified() && self.startup_globals_ok && self.startup_sites.iter().all(|s| s.state == SiteState::Ok)
    }

    /// Why the start-up skip stays off (empty when it may run).
    pub fn startup_problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.verified() {
            out.push("the build check failed".to_owned());
        }
        for s in self.startup_sites.iter().filter(|s| s.state != SiteState::Ok) {
            out.push(format!("{} (rva {:#x}): {}", s.name, s.rva, s.state.describe()));
        }
        if !self.startup_globals_ok {
            out.push("the start-up globals are not readable".to_owned());
        }
        out
    }

    /// `(name, status)` pairs for the run document: the benchmark's sites,
    /// then the settings reader's, then the start-up skip's.
    pub fn site_list(&self) -> Vec<(String, String)> {
        self.sites
            .iter()
            .chain(&self.settings_sites)
            .chain(&self.startup_sites)
            .map(|s| (s.name.to_owned(), s.state.describe()))
            .collect()
    }
}

/// Every hooked and called site of the build.
pub fn all_sites() -> impl Iterator<Item = CodeSite> {
    [title::COMMIT_RENDERED_FRAME, title::SCR_THREAD_UPDATE_ALL]
        .into_iter()
        .chain(title::CALLED_SITES)
}

pub(crate) fn check_sites(m: &impl Memory, base: usize, sites: impl Iterator<Item = CodeSite>) -> Vec<SiteCheck> {
    sites
        .map(|s| {
            let state = match read_vec(m, base + s.rva, s.bytes.len()) {
                None => SiteState::Unreadable,
                Some(b) if b == s.bytes => SiteState::Ok,
                Some(b) => match hook::classify(base + s.rva, &b) {
                    Collision::Unknown => SiteState::Mismatch,
                    c => SiteState::Hooked(c),
                },
            };
            SiteCheck {
                name: s.name,
                rva: s.rva,
                state,
            }
        })
        .collect()
}

pub fn verify_build(m: &impl Memory, image: Image) -> BuildCheck {
    let base = image.base;
    let data_ok = title::DATA_GLOBALS
        .iter()
        .all(|&(rva, width)| m.writable(base + rva, width));
    // A slot holds `base + function` once the loader relocated `.rdata`.
    let settings_vtables_ok = title::settings::VTABLE_SLOTS.iter().all(|&(slot, f)| {
        read_vec(m, base + slot, 8).is_some_and(|b| b == ((base + f) as u64).to_le_bytes())
    });
    let settings_globals_ok = title::settings::GLOBALS
        .iter()
        .all(|&(rva, width)| read_vec(m, base + rva, width).is_some());
    let startup_globals_ok = title::startup::GLOBALS
        .iter()
        .all(|&(rva, width)| read_vec(m, base + rva, width).is_some());
    BuildCheck {
        image,
        anchors: anchors_match(m, base),
        sites: check_sites(m, base, all_sites()),
        data_ok,
        settings_sites: check_sites(m, base, title::settings::SITES.into_iter()),
        settings_vtables_ok,
        settings_globals_ok,
        startup_sites: check_sites(m, base, title::startup::SITES.into_iter()),
        startup_globals_ok,
    }
}

/// Fast polling window at start-up (seconds) and its delay between passes.
const EARLY_SCAN_S: f64 = 10.0;
const EARLY_DELAY_S: f64 = 0.01;

/// Patient polling (roadmap A1): repeats [`discover_with_hint`] until the
/// image is found, `wait_s` elapses (`0` = forever) or `stop()` is set. For
/// the first [`EARLY_SCAN_S`] seconds it polls every [`EARLY_DELAY_S`] with
/// the full anchor scan on every pass, so an entry gate (#68) lands before
/// the title starts; then the pause grows up to 2 s and the anchor scan runs
/// on every fourth pass only. `now_s` and `sleep` are injected for tests.
#[allow(clippy::too_many_arguments)]
pub fn wait_for_image(
    m: &impl Memory,
    port_hint: impl Fn() -> Option<usize>,
    module_handle: impl Fn() -> Option<usize>,
    wait_s: f64,
    stop: impl Fn() -> bool,
    mut now_s: impl FnMut() -> f64,
    mut sleep: impl FnMut(Duration),
    mut on_status: impl FnMut(&str),
) -> Result<Image, String> {
    let start = now_s();
    let mut delay = EARLY_DELAY_S;
    let mut pass = 0u32;
    let mut last = Probe::NotFound;
    loop {
        // The first seconds matter for ports without a mapped-title callback
        // (#68): scan often, so the entry gate lands before the title starts.
        let early = now_s() - start < EARLY_SCAN_S;
        let probe = discover_with_hint(m, port_hint(), module_handle(), early || pass.is_multiple_of(4));
        match probe {
            Probe::Found(img) => return Ok(img),
            p if p != last => {
                on_status(&match p {
                    Probe::HeaderOnly(b) => format!(
                        "title header found at {b:#x}, code not ready yet: waiting"
                    ),
                    _ => "title image not found yet: waiting".to_owned(),
                });
                last = p;
            }
            _ => {}
        }
        let waited = now_s() - start;
        if stop() {
            return Err("stopped while waiting for the title image".to_owned());
        }
        if wait_s > 0.0 && waited >= wait_s {
            return Err(match last {
                Probe::HeaderOnly(b) => format!(
                    "title header at {b:#x} but its code never matched build {} within {wait_s:.0} s",
                    title::BUILD_NAME
                ),
                _ => format!(
                    "title build {} not found in memory within {wait_s:.0} s",
                    title::BUILD_NAME
                ),
            });
        }
        sleep(Duration::from_secs_f64(delay));
        delay = if now_s() - start < EARLY_SCAN_S { EARLY_DELAY_S } else { (delay * 1.5).min(2.0) };
        pass += 1;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::BTreeMap;

    /// Sparse synthetic address space: page-granular chunks.
    #[derive(Default)]
    pub(crate) struct FakeMemory {
        pub chunks: BTreeMap<usize, Vec<u8>>,
        pub regions: Vec<Region>,
    }

    impl FakeMemory {
        pub(crate) fn map(&mut self, addr: usize, bytes: &[u8]) {
            for (i, b) in bytes.iter().enumerate() {
                let a = addr + i;
                let page = a & !(PAGE - 1);
                self.chunks.entry(page).or_insert_with(|| vec![0; PAGE])[a - page] = *b;
            }
        }

        pub(crate) fn region(&mut self, base: usize, alloc_base: usize, size: usize, exec: bool, write: bool) {
            self.regions.push(Region {
                base,
                alloc_base,
                size,
                readable: true,
                writable: write,
                executable: exec,
                free: false,
            });
            self.regions.sort_by_key(|r| r.base);
        }

        fn mapped(&self, a: usize) -> bool {
            self.regions.iter().any(|r| a >= r.base && a < r.base + r.size)
        }

        /// A complete synthetic copy of the build at `base`: header, both
        /// anchors, every verified site (the settings reader's included),
        /// the relocated settings vtable slots and writable `.data`.
        pub(crate) fn title_at(base: usize, with_header: bool) -> Self {
            let mut m = Self::default();
            m.region(base, base, PAGE, false, false);
            m.region(base + title::TEXT.0, base, title::TEXT.1 - title::TEXT.0, true, false);
            m.region(base + title::RDATA.0, base, title::RDATA.1 - title::RDATA.0, false, false);
            m.region(base + title::DATA.0, base, title::DATA.1 - title::DATA.0, false, true);
            if with_header {
                m.map(base, &synthetic_header());
            }
            for s in all_sites()
                .chain(title::ANCHORS)
                .chain(title::settings::SITES)
                .chain(title::startup::SITES)
            {
                m.map(base + s.rva, s.bytes);
            }
            for (slot, f) in title::settings::VTABLE_SLOTS {
                m.map(base + slot, &((base + f) as u64).to_le_bytes());
            }
            m
        }
    }

    impl Memory for FakeMemory {
        fn read(&self, addr: usize, buf: &mut [u8]) -> bool {
            for (i, b) in buf.iter_mut().enumerate() {
                let a = addr + i;
                if !self.mapped(a) {
                    return false;
                }
                let page = a & !(PAGE - 1);
                *b = self.chunks.get(&page).map_or(0, |c| c[a - page]);
            }
            true
        }
        fn regions(&self) -> Vec<Region> {
            self.regions.clone()
        }
        fn writable(&self, addr: usize, len: usize) -> bool {
            self.regions
                .iter()
                .any(|r| r.writable && addr >= r.base && addr + len <= r.base + r.size)
        }
    }

    pub(crate) fn synthetic_header() -> Vec<u8> {
        let mut h = vec![0u8; HEADER_BYTES];
        h[0..2].copy_from_slice(b"MZ");
        h[0x3C..0x40].copy_from_slice(&0x78u32.to_le_bytes());
        h[0x78..0x7C].copy_from_slice(b"PE\0\0");
        let coff = 0x7C;
        h[coff..coff + 2].copy_from_slice(&title::PE_MACHINE_AMD64.to_le_bytes());
        h[coff + 4..coff + 8].copy_from_slice(&title::PE_TIMESTAMP.to_le_bytes());
        let opt = coff + 20;
        h[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        h[opt + 16..opt + 20].copy_from_slice(&title::PE_ENTRY_RVA.to_le_bytes());
        h[opt + 56..opt + 60].copy_from_slice(&title::PE_SIZE_OF_IMAGE.to_le_bytes());
        h[opt + 64..opt + 68].copy_from_slice(&title::PE_CHECKSUM.to_le_bytes());
        h
    }

    #[test]
    fn pe_identity_parser_accepts_only_the_exact_build() {
        let h = synthetic_header();
        let pe = parse_pe(&h).unwrap();
        assert!(pe.is_title());
        assert_eq!(pe.timestamp, 0x6AF7_83D4);
        let mut other = h.clone();
        other[0x7C + 4] ^= 1; // timestamp
        assert!(!parse_pe(&other).unwrap().is_title());
        let mut pe32 = h.clone();
        pe32[0x7C + 20] = 0x0B; // PE32 magic 0x10B
        pe32[0x7C + 21] = 0x01;
        assert_eq!(parse_pe(&pe32), None);
        assert_eq!(parse_pe(&h[..0x80]), None, "truncated");
        assert_eq!(parse_pe(b"NOTAPE"), None);
        let mut bad_nt = h.clone();
        bad_nt[0x3C..0x40].copy_from_slice(&0x9000u32.to_le_bytes());
        assert_eq!(parse_pe(&bad_nt), None);
    }

    #[test]
    fn discovery_prefers_the_preferred_base_then_scans_allocations() {
        let m = FakeMemory::title_at(title::PREFERRED_BASE, true);
        let Probe::Found(img) = discover(&m, None, false) else { panic!() };
        assert_eq!((img.base, img.source), (title::PREFERRED_BASE, BaseSource::Preferred));

        // Relocated by the port: found by the allocation walk...
        let moved = 0x7FF6_1000_0000usize;
        let m = FakeMemory::title_at(moved, true);
        let Probe::Found(img) = discover(&m, None, false) else { panic!() };
        assert_eq!((img.base, img.source), (moved, BaseSource::AllocationScan));
        // ...or directly through the module handle.
        let Probe::Found(img) = discover(&m, Some(moved), false) else { panic!() };
        assert_eq!(img.source, BaseSource::ModuleHandle);
        // A module handle of some other executable is ignored.
        let Probe::Found(img) = discover(&m, Some(0x7FF7_0000_0000), false) else { panic!() };
        assert_eq!(img.source, BaseSource::AllocationScan);
    }

    #[test]
    fn wiped_headers_are_found_by_the_code_anchors_only() {
        let base = 0x2_3450_0000usize;
        let m = FakeMemory::title_at(base, false);
        assert_eq!(discover(&m, None, false), Probe::NotFound);
        let Probe::Found(img) = discover(&m, None, true) else { panic!() };
        assert_eq!((img.base, img.source, img.pe), (base, BaseSource::AnchorScan, None));
        // One anchor alone is not enough.
        let mut half = FakeMemory::title_at(base, false);
        half.map(base + title::ANCHOR_WEATHER.rva, &[0u8; 8]);
        assert_eq!(discover(&half, None, true), Probe::NotFound);
    }

    #[test]
    fn header_without_matching_code_keeps_waiting() {
        let mut m = FakeMemory::title_at(title::PREFERRED_BASE, true);
        m.map(title::PREFERRED_BASE + title::ANCHOR_SCR_BODY.rva, &[0u8; 34]);
        assert_eq!(discover(&m, None, true), Probe::HeaderOnly(title::PREFERRED_BASE));
    }

    #[test]
    fn build_check_reports_every_site_and_foreign_hooks() {
        let base = title::PREFERRED_BASE;
        let m = FakeMemory::title_at(base, true);
        let Probe::Found(img) = discover(&m, None, false) else { panic!() };
        let check = verify_build(&m, img);
        assert!(check.verified(), "{:?}", check.problems());
        assert_eq!(check.sites.len(), 8);
        assert!(check.problems().is_empty());
        assert!(check.settings_ready(), "{:?}", check.settings_problems());
        assert_eq!(check.settings_sites.len(), 12);
        assert!(check.startup_ready(), "{:?}", check.startup_problems());
        assert_eq!(check.startup_sites.len(), 7);
        assert_eq!(check.site_list().len(), 27);
        assert_eq!(check.site_list()[8], ("settings:holder-thunk".to_owned(), "ok".to_owned()));
        assert_eq!(
            check.site_list()[20],
            ("startup:scrThread::UpdateAll+0x31".to_owned(), "ok".to_owned())
        );

        // Another tool detoured the camera commit with `jmp rel32`.
        let mut hooked = FakeMemory::title_at(base, true);
        let at = base + title::COMMIT_RENDERED_FRAME.rva;
        hooked.map(at, &[0xE9, 0x00, 0x10, 0x00, 0x00]);
        let check = verify_build(&hooked, img);
        assert!(!check.verified());
        assert_eq!(
            check.sites[0].state,
            SiteState::Hooked(Collision::JmpRel32 { target: at + 5 + 0x1000 })
        );
        assert!(check.problems()[0].contains("hooked by another tool (jmp rel32"), "{:?}", check.problems());

        // A different build: plain mismatch.
        let mut other = FakeMemory::title_at(base, true);
        other.map(base + title::PED_TELEPORT.rva, &[0x48, 0x89, 0x5C, 0x24, 0x08]);
        let check = verify_build(&other, img);
        assert_eq!(check.sites[3].state, SiteState::Mismatch);
        assert_eq!(check.site_list()[3], ("CPed::Teleport".to_owned(), "bytes differ".to_owned()));

        // Read-only .data (e.g. a dump mapped for analysis) is refused.
        let mut ro = FakeMemory::title_at(base, true);
        for r in &mut ro.regions {
            r.writable = false;
        }
        assert!(!verify_build(&ro, img).verified());
        assert!(!verify_build(&ro, img).settings_ready(), "never without a verified build");
        assert!(!verify_build(&ro, img).startup_ready(), "never without a verified build");
    }

    #[test]
    fn a_startup_mismatch_switches_off_only_the_startup_skip() {
        let base = 0x7FF6_2000_0000usize;
        let img = Image { base, source: BaseSource::AllocationScan, pe: None };
        // Different code where the scheduler calls the kill entry.
        let mut m = FakeMemory::title_at(base, false);
        let site = title::startup::UPDATE_LOOP;
        m.map(base + site.rva + 97, &[0x90; 3]);
        let check = verify_build(&m, img);
        assert!(check.verified() && check.settings_ready(), "{:?}", check.problems());
        assert!(!check.startup_ready());
        assert_eq!(
            check.startup_problems(),
            [format!("startup:scrThread::UpdateAll+0x31 (rva {:#x}): bytes differ", site.rva)]
        );
        // Another tool detoured RENDER_SCRIPT_CAMS.
        let mut m = FakeMemory::title_at(base, false);
        let at = base + title::startup::RENDER_SCRIPT_CAMS.rva;
        m.map(at, &[0xE9, 0x00, 0x20, 0x00, 0x00]);
        let check = verify_build(&m, img);
        assert!(check.verified() && !check.startup_ready());
        assert!(check.startup_problems()[0].contains("hooked by another tool (jmp rel32"), "{:?}", check.startup_problems());
        // The thread list global outside every mapped region.
        let mut m = FakeMemory::title_at(base, false);
        m.regions.retain(|r| r.base != base + title::DATA.0);
        m.region(base + title::DATA.0, base, title::startup::THREADS - title::DATA.0, false, true);
        let check = verify_build(&m, img);
        assert!(!check.startup_globals_ok && !check.startup_ready());
        assert!(check.startup_problems().contains(&"the start-up globals are not readable".to_owned()));
    }

    #[test]
    fn a_settings_mismatch_switches_off_only_the_settings_reader() {
        let base = 0x7FF6_2000_0000usize;
        let img = Image { base, source: BaseSource::AllocationScan, pe: None };
        // Different code in the system part of the apply.
        let mut m = FakeMemory::title_at(base, false);
        let site = title::settings::APPLY_SYSTEM;
        m.map(base + site.rva + 139, &[0x90; 6]);
        let check = verify_build(&m, img);
        assert!(check.verified(), "the benchmark runs: {:?}", check.problems());
        assert!(!check.settings_ready());
        assert_eq!(
            check.settings_problems(),
            [format!("settings:apply-system (rva {:#x}): bytes differ", site.rva)]
        );
        assert!(check.site_list().contains(&("settings:apply-system".to_owned(), "bytes differ".to_owned())));
        // Another tool detoured the set function.
        let mut m = FakeMemory::title_at(base, false);
        let at = base + title::settings::SET.rva;
        m.map(at, &[0xE9, 0x00, 0x20, 0x00, 0x00]);
        let check = verify_build(&m, img);
        assert!(check.verified() && !check.settings_ready());
        assert!(check.settings_problems()[0].contains("hooked by another tool (jmp rel32"), "{:?}", check.settings_problems());
        // A vtable slot that is not relocated to this base (or points elsewhere).
        let mut m = FakeMemory::title_at(base, false);
        let (slot, f) = title::settings::VTABLE_SLOTS[1];
        m.map(base + slot, &((title::PREFERRED_BASE + f) as u64).to_le_bytes());
        let check = verify_build(&m, img);
        assert!(check.verified() && !check.settings_ready());
        assert_eq!(check.settings_problems(), ["the settings manager vtable does not point to the verified functions"]);
        // A global outside every mapped region.
        let mut m = FakeMemory::title_at(base, false);
        m.regions.retain(|r| r.base != base + title::DATA.0);
        m.region(base + title::DATA.0, base, title::settings::RENDER_W - title::DATA.0, false, true);
        let check = verify_build(&m, img);
        assert!(!check.settings_globals_ok && !check.settings_ready());
    }

    #[test]
    fn every_base_source_is_in_the_published_schema() {
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../../../docs/schema/run.v1.schema.json")).unwrap();
        let allowed = &schema["properties"]["build"]["properties"]["base_source"]["enum"];
        let names: Vec<&str> = [
            BaseSource::PortCallback,
            BaseSource::Preferred,
            BaseSource::ModuleHandle,
            BaseSource::AllocationScan,
            BaseSource::AnchorScan,
        ]
        .into_iter()
        .map(BaseSource::name)
        .collect();
        assert_eq!(allowed, &serde_json::json!(names));
    }

    #[test]
    fn port_callback_hint_is_probed_first_and_falls_through_when_bogus() {
        // Valid hint with PE header + anchors beats Preferred / AllocationScan.
        let moved = 0x7FF6_2500_0000usize;
        let m = FakeMemory::title_at(moved, true);
        let Probe::Found(img) = probe_hint(&m, moved) else { panic!() };
        assert_eq!((img.base, img.source), (moved, BaseSource::PortCallback));
        assert!(img.pe.is_some());
        let Probe::Found(img2) = discover_with_hint(&m, Some(moved), Some(moved), false) else {
            panic!()
        };
        assert_eq!((img2.base, img2.source), (moved, BaseSource::PortCallback));

        // Wiped headers at the hinted base: anchors alone suffice without a full scan.
        let wiped = FakeMemory::title_at(moved, false);
        let Probe::Found(img) = discover_with_hint(&wiped, Some(moved), None, false) else {
            panic!()
        };
        assert_eq!((img.base, img.source, img.pe), (moved, BaseSource::PortCallback, None));

        // Header mapped at the hinted base before code is ready -> HeaderOnly.
        let mut early = FakeMemory::title_at(moved, true);
        early.map(moved + title::ANCHOR_SCR_BODY.rva, &[0u8; 34]);
        assert_eq!(probe_hint(&early, moved), Probe::HeaderOnly(moved));
        assert_eq!(discover_with_hint(&early, Some(moved), None, true), Probe::HeaderOnly(moved));

        // Bogus hint (unmapped, zero, or foreign PE header) falls through to normal discovery.
        assert_eq!(probe_hint(&m, 0), Probe::NotFound);
        assert_eq!(probe_hint(&m, 0x7FF6_9999_0000), Probe::NotFound);
        let mut foreign = FakeMemory::title_at(moved, true);
        let foreign_base = 0x7FF6_8000_0000usize;
        foreign.region(foreign_base, foreign_base, PAGE, false, false);
        let mut wrong_hdr = synthetic_header();
        wrong_hdr[0x7C + 4] ^= 1; // different PE timestamp
        foreign.map(foreign_base, &wrong_hdr);
        assert_eq!(probe_hint(&foreign, foreign_base), Probe::NotFound);
        let Probe::Found(img) = discover_with_hint(&foreign, Some(foreign_base), None, false) else {
            panic!()
        };
        assert_eq!((img.base, img.source), (moved, BaseSource::AllocationScan));
    }

    #[test]
    fn patient_polling_waits_for_late_code_and_times_out_cleanly() {
        // The code appears on the fifth pass.
        let ready = FakeMemory::title_at(title::PREFERRED_BASE, true);
        let mut late = FakeMemory::title_at(title::PREFERRED_BASE, true);
        late.map(title::PREFERRED_BASE + title::ANCHOR_SCR_BODY.rva, &[0u8; 34]);
        let clock = Cell::new(0.0f64);
        let passes = Cell::new(0u32);
        let memory = std::cell::RefCell::new(late);
        struct Swap<'a>(&'a std::cell::RefCell<FakeMemory>);
        impl Memory for Swap<'_> {
            fn read(&self, a: usize, b: &mut [u8]) -> bool {
                self.0.borrow().read(a, b)
            }
            fn regions(&self) -> Vec<Region> {
                self.0.borrow().regions()
            }
            fn writable(&self, a: usize, l: usize) -> bool {
                self.0.borrow().writable(a, l)
            }
        }
        let mut statuses = Vec::new();
        let img = wait_for_image(
            &Swap(&memory),
            || None,
            || None,
            900.0,
            || false,
            || clock.get(),
            |d| {
                clock.set(clock.get() + d.as_secs_f64());
                passes.set(passes.get() + 1);
                if passes.get() == 4 {
                    *memory.borrow_mut() = FakeMemory::title_at(title::PREFERRED_BASE, true);
                }
            },
            |s| statuses.push(s.to_owned()),
        )
        .unwrap();
        assert_eq!(img.source, BaseSource::Preferred);
        assert_eq!(passes.get(), 4);
        assert_eq!(statuses.len(), 1, "status is logged once per change: {statuses:?}");
        assert!(statuses[0].contains("code not ready"));
        // Fast start-up polling (#68): 4 passes of EARLY_DELAY_S.
        assert!((clock.get() - 4.0 * EARLY_DELAY_S).abs() < 1e-9);
        drop(ready);

        // Nothing there: a clear error after `wait_s`, with backoff capped at 2 s.
        let empty = FakeMemory::default();
        let clock = Cell::new(0.0f64);
        let sleeps = Cell::new(0u32);
        let err = wait_for_image(
            &empty,
            || None,
            || None,
            30.0,
            || false,
            || clock.get(),
            |d| {
                assert!(d.as_secs_f64() <= 2.0);
                clock.set(clock.get() + d.as_secs_f64());
                sleeps.set(sleeps.get() + 1);
            },
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("not found in memory within 30 s"), "{err}");
        assert!(sleeps.get() > 10);
        // A stop request ends the wait at once.
        let err = wait_for_image(&empty, || None, || None, 0.0, || true, || 0.0, |_| {}, |_| {}).unwrap_err();
        assert!(err.contains("stopped"));
    }

    /// A synthetic copy of the build in real memory of this process: the
    /// full `SizeOfImage` reserved, only the pages that hold the header, the
    /// code sites, the settings vtable slots and the `.data` globals
    /// committed (header read only, code read + execute). Released on drop.
    /// One at a time: a scan of the process must find exactly this one.
    pub(crate) struct Reservation {
        pub base: usize,
        _one_at_a_time: std::sync::MutexGuard<'static, ()>,
    }

    static RESERVATION: std::sync::Mutex<()> = std::sync::Mutex::new(());

    impl Reservation {
        pub(crate) fn new() -> Self {
            Self::with_header(&synthetic_header())
        }

        pub(crate) fn with_header(header: &[u8]) -> Self {
            use windows_sys::Win32::System::Memory::{
                MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_NOACCESS, PAGE_READONLY, VirtualAlloc, VirtualProtect,
            };
            let guard = RESERVATION.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let size = title::PE_SIZE_OF_IMAGE as usize;
            // SAFETY: plain reservation, released by `drop`.
            let base = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE, PAGE_NOACCESS) } as usize;
            assert_ne!(base, 0);
            let r = Self { base, _one_at_a_time: guard };
            r.write(base, header);
            let code = || {
                all_sites()
                    .chain(title::ANCHORS)
                    .chain(title::settings::SITES)
                    .chain(title::startup::SITES)
            };
            for s in code() {
                r.write(base + s.rva, s.bytes);
            }
            for (slot, f) in title::settings::VTABLE_SLOTS {
                r.write(base + slot, &((base + f) as u64).to_le_bytes());
            }
            for (rva, width) in title::DATA_GLOBALS
                .into_iter()
                .chain(title::settings::GLOBALS)
                .chain(title::startup::GLOBALS)
            {
                r.commit(base + rva, width);
            }
            let protect = |addr: usize, len: usize, prot| {
                let start = addr & !(PAGE - 1);
                let end = (addr + len + PAGE - 1) & !(PAGE - 1);
                let mut old = 0;
                // SAFETY: committed pages of our reservation.
                assert_ne!(unsafe { VirtualProtect(start as _, end - start, prot, &mut old) }, 0);
            };
            protect(base, PAGE, PAGE_READONLY);
            for s in code() {
                protect(base + s.rva, s.bytes.len(), PAGE_EXECUTE_READ);
            }
            r
        }

        /// Commits the pages of `[addr, addr + len)` read-write (pages
        /// already committed keep their protection).
        pub(crate) fn commit(&self, addr: usize, len: usize) {
            use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
            assert!(addr >= self.base && addr + len <= self.base + title::PE_SIZE_OF_IMAGE as usize);
            let mut page = addr & !(PAGE - 1);
            while page < addr + len {
                // Every committed page of the reservation is readable.
                if !mem::query(page).is_some_and(|r| r.readable) {
                    // SAFETY: a page of our own reservation.
                    let p = unsafe { VirtualAlloc(page as _, PAGE, MEM_COMMIT, PAGE_READWRITE) };
                    assert!(!p.is_null());
                }
                page += PAGE;
            }
        }

        /// Writes `bytes` into committed read-write pages of the reservation.
        pub(crate) fn write(&self, addr: usize, bytes: &[u8]) {
            self.commit(addr, bytes.len());
            // SAFETY: committed above; pages that were made read-only or
            // executable are never written again (callers write `.data`).
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len()) };
        }
    }

    impl Drop for Reservation {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            // SAFETY: release our own reservation.
            let freed = unsafe { VirtualFree(self.base as _, 0, MEM_RELEASE) };
            assert_ne!(freed, 0);
        }
    }

    #[test]
    fn real_process_scan_finds_a_synthetic_title_in_reserved_memory() {
        let r = Reservation::new();
        let found = discover(&Process, None, false);
        let anchors = discover(&Process, None, true);
        let Probe::Found(img) = found else { panic!("{found:?}") };
        assert_eq!((img.base, img.source), (r.base, BaseSource::AllocationScan));
        assert!(matches!(anchors, Probe::Found(i) if i.base == r.base));
        // The build check over real memory: every site, writable .data, the
        // settings sites, relocated vtable slots and readable globals.
        let check = verify_build(&Process, img);
        assert!(check.verified(), "{:?}", check.problems());
        assert!(check.settings_ready(), "{:?}", check.settings_problems());
        assert!(check.startup_ready(), "{:?}", check.startup_problems());
    }
}
