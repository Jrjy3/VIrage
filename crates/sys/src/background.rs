// SPDX-License-Identifier: GPL-3.0-or-later
//! Load of every other process during a run or pre-flight check, as plain
//! numbers (see `virage_model::background` for the report side and the
//! verdict).
//!
//! Privacy by construction: no call in this module can return a process
//! name, window title, path or user name. Processes are enumerated with
//! `K32EnumProcesses`, which yields IDs only; the PDH GPU counters name
//! their instances `pid_<n>_luid_<hex>_<hex>_phys_<n>[_eng_<n>_engtype_<x>]`,
//! of which only the numbers are parsed and nothing is kept or logged. The
//! excluded process(es) are left out of every total; for in-game runs the
//! title's own CPU, working set and GPU engine shares are recorded beside them.
//!
//! Sources: `GlobalMemoryStatusEx` (RAM), `K32GetProcessMemoryInfo` (the
//! excluded processes' working sets), `GetSystemTimes` / `GetProcessTimes`
//! (CPU), PDH `\GPU Process Memory(*)\Local Usage` and
//! `\GPU Engine(*)\Utilization Percentage` (English counter paths, so any
//! Windows language works). A source that is missing gives `null`, never a
//! guessed 0. `pdh.dll` is loaded at run time from the Windows system folder
//! only (it is not in the import table: a `pdh.dll` beside the title is
//! never loaded).
//!
//! Both samplers also read the CPU load of three parts of Windows itself, the
//! `System`, `Memory Compression` and `dwm` processes, by asking PDH for
//! exactly these three instances of `\Process(*)\% Processor Time`. No other
//! instance is listed or read.
//!
//! Why `Local Usage` and not `Dedicated Usage`: measured on an RTX 4080
//! (16 GiB), one process reported 69 924 MiB of `Dedicated Usage` and the
//! sum over all processes was 74 550 MiB, while `Local Usage` summed to
//! 668 MiB and the adapter's own `\GPU Adapter Memory(*)\Dedicated Usage`
//! was 1 179 MiB. `Dedicated Usage` counts what a process committed for the
//! card, resident or not; `Local Usage` is what sits in the card's memory.

use std::sync::OnceLock;
use std::time::Instant;

use virage_model::background::{BackgroundLoad, INTERVAL_S, Sample, cpu_without_windows};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    PDH_MORE_DATA,
};
use windows_sys::Win32::System::ProcessStatus::{K32EnumProcesses, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, GetSystemTimes, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

const MIB: f64 = 1024.0 * 1024.0;
const MEMORY_COUNTER: &str = r"\GPU Process Memory(*)\Local Usage";
const ENGINE_COUNTER: &str = r"\GPU Engine(*)\Utilization Percentage";
/// Windows' kernel work: paging, zeroing freed memory, drivers.
const SYSTEM_CPU_COUNTER: &str = r"\Process(System)\% Processor Time";
/// Windows compressing memory instead of paging it out when RAM runs low.
const COMPRESSION_CPU_COUNTER: &str = r"\Process(Memory Compression)\% Processor Time";
/// Windows' desktop compositor, which puts the title's frames on the screen.
/// With several users logged on there is one each, and only the first is read.
const DWM_CPU_COUNTER: &str = r"\Process(dwm)\% Processor Time";
/// `PDH_FMT_NOCAP100`: a process may use more than one processor.
const PDH_FMT_NOCAP100: u32 = 0x8000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn ft(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// The numbers of one PDH GPU instance name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Instance {
    pub pid: u32,
    /// Adapter LUID as `(low, high)`, as DXGI gives it.
    pub luid: (u32, i32),
    pub phys: u32,
    /// Engine index (engine counter only).
    pub eng: Option<u32>,
    /// Whether the engine is a 3D engine (`engtype_3D`).
    pub three_d: bool,
}

/// Parses `pid_1234_luid_0x00000000_0x0000C3C1_phys_0[_eng_3_engtype_3D]`.
/// The LUID's high part comes first. Anything else gives `None`.
pub fn parse_instance(name: &str) -> Option<Instance> {
    let t: Vec<&str> = name.split('_').collect();
    if t.len() < 7 || t[0] != "pid" || t[2] != "luid" || t[5] != "phys" {
        return None;
    }
    let hex = |s: &str| u32::from_str_radix(s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?, 16).ok();
    let pid = t[1].parse().ok()?;
    let (high, low) = (hex(t[3])?, hex(t[4])?);
    let phys = t[6].parse().ok()?;
    let eng = match t.get(7) {
        Some(&"eng") => Some(t.get(8)?.parse().ok()?),
        Some(_) => return None,
        None => None,
    };
    let three_d = t[7..].get(2..) == Some(&["engtype", "3D"][..]);
    Some(Instance { pid, luid: (low, high as i32), phys, eng, three_d })
}

/// An adapter LUID as the PDH instance names write it: `luid_0x00000000_0x000142db`.
pub fn luid_text((low, high): (u32, i32)) -> String {
    format!("luid_0x{:08x}_0x{low:08x}", high as u32)
}

/// The load (percent of an engine) the game must put on another GPU before
/// that one takes over as the game's GPU, so a moment when the render GPU
/// idles does not move the choice to the display GPU.
const RENDER_SWITCH_PCT: f64 = 10.0;

/// The GPU the processes `game` render on after one engine reading: the GPU of
/// their busiest engine, judged by the 3D engines when any is busy. Without a
/// single busiest GPU (no load, or a tie) the `current` choice stays, and a
/// known GPU gives way only to one the game loads by `RENDER_SWITCH_PCT`.
pub fn render_adapter(items: &[(Instance, f64)], game: &[u32], current: Option<(u32, i32)>) -> Option<(u32, i32)> {
    let busiest = |three_d: bool| {
        let mut top: Option<((u32, i32), f64)> = None;
        let mut tie = false;
        for &(i, pct) in items {
            if i.eng.is_none() || i.three_d != three_d || !game.contains(&i.pid) || !(pct > 0.0 && pct <= 100.0) {
                continue;
            }
            match top {
                Some((_, best)) if pct < best => {}
                Some((luid, best)) if pct == best => tie |= luid != i.luid,
                _ => (top, tie) = (Some((i.luid, pct)), false),
            }
        }
        top.map(|(luid, pct)| (luid, pct, tie))
    };
    match busiest(true).or_else(|| busiest(false)) {
        Some((luid, pct, false)) if current.is_none() || pct >= RENDER_SWITCH_PCT => Some(luid),
        _ => current,
    }
}

/// The background GPU load of one engine reading, `excluded` left out:
/// `(busiest engine on the render GPU, busiest engine on the other GPUs,
/// invalid readings)`. Every GPU counts as the render GPU while `render` is
/// unknown.
///
/// On a laptop whose screen hangs off another GPU, the compositor copies each
/// of the game's frames there: load the game itself causes, which does not
/// compete with it. So the two are kept apart.
pub fn background_gpu(items: &[(Instance, f64)], excluded: &[u32], render: Option<(u32, i32)>) -> (f64, f64, u32) {
    let (on_render, _, _, mut invalid) = gpu_split_excluding(items, None, excluded, render);
    let mut elsewhere = 0.0;
    if let Some(render) = render {
        let rest: Vec<_> = items.iter().copied().filter(|(i, _)| i.luid != render).collect();
        let (busiest, _, _, more) = gpu_split_excluding(&rest, None, excluded, None);
        elsewhere = busiest;
        invalid = invalid.saturating_add(more);
    }
    (on_render, elsewhere, invalid)
}

/// VRAM in use (MiB, the card's local memory) by every process except
/// `excluded`, on `adapter` (every adapter when unknown).
pub fn vram_other_mib(items: &[(Instance, f64)], excluded: &[u32], adapter: Option<(u32, i32)>) -> f64 {
    items
        .iter()
        .filter(|(i, bytes)| !excluded.contains(&i.pid) && adapter.is_none_or(|a| a == i.luid) && bytes.is_finite())
        .map(|(_, bytes)| bytes.max(0.0))
        .sum::<f64>()
        / MIB
}

/// The GPU engine shares of one reading on `adapter` (every adapter when
/// unknown), optionally separating `primary` (the title process) and excluding
/// any other PIDs in `excluded`.
///
/// Returns `(other_busiest_pct, primary_busiest_pct, contention_pct, invalid_gpu_counters)`:
/// - `other_busiest_pct`: others' busiest engine, capped at 100 (Task Manager's way).
/// - `primary_busiest_pct`: `primary`'s busiest engine (raw), or `None` when
///   `primary` is `None` or has no engine time.
/// - `contention_pct`: others' raw share on that same engine, so an overlap of
///   per-process counters stays visible (`virage_model::background::GPU_OVERLAP_MAX_PCT`).
/// - `invalid_gpu_counters`: count of non-excluded readings on matching adapters
///   whose PDH value was non-finite or outside `0.0..=100.0`.
pub fn gpu_split_excluding(
    items: &[(Instance, f64)],
    primary: Option<u32>,
    excluded: &[u32],
    adapter: Option<(u32, i32)>,
) -> (f64, Option<f64>, Option<f64>, u32) {
    /// One engine of one physical GPU of one adapter.
    struct Engine {
        key: ((u32, i32), u32, u32),
        primary: f64,
        others: f64,
    }
    let mut engines: Vec<Engine> = Vec::new();
    let mut invalid = 0u32;
    for &(i, pct) in items {
        let Some(eng) = i.eng else { continue };
        if adapter.is_some_and(|a| a != i.luid) {
            continue;
        }
        let is_primary = primary == Some(i.pid);
        if !is_primary && excluded.contains(&i.pid) {
            continue;
        }
        if !pct.is_finite() || !(0.0..=100.0).contains(&pct) {
            invalid = invalid.saturating_add(1);
            continue;
        }
        let key = (i.luid, i.phys, eng);
        let k = match engines.iter().position(|e| e.key == key) {
            Some(k) => k,
            None => {
                engines.push(Engine { key, primary: 0.0, others: 0.0 });
                engines.len() - 1
            }
        };
        if is_primary {
            engines[k].primary += pct;
        } else {
            engines[k].others += pct;
        }
    }
    let other = engines.iter().map(|e| e.others).fold(0.0, f64::max).min(100.0);
    let busiest = engines.iter().filter(|e| e.primary > 0.0).max_by(|a, b| a.primary.total_cmp(&b.primary));
    (other, busiest.map(|e| e.primary), busiest.map(|e| e.others), invalid)
}

/// The GPU engine shares of one reading on `adapter` (every adapter when
/// unknown), each the sum over the processes of one engine:
/// `(others' busiest engine (capped at 100, Task Manager's way), the
/// title's busiest engine, the others' share of that same engine)`. The
/// last two are raw, so an overlap of the per-process counters stays
/// visible (`virage_model::background::GPU_OVERLAP_MAX_PCT`); both are
/// `None` while the title has no engine time.
pub fn gpu_split(items: &[(Instance, f64)], game: u32, adapter: Option<(u32, i32)>) -> (f64, Option<f64>, Option<f64>) {
    let (other, title, contention, _) = gpu_split_excluding(items, Some(game), &[], adapter);
    (other, title, contention)
}

/// Process IDs running now, except 0 (the idle "process") and `excluded`:
/// a count only.
pub fn process_count(excluded: &[u32]) -> Option<u32> {
    let mut pids = vec![0u32; 1024];
    loop {
        let mut needed = 0u32;
        let bytes = (pids.len() * 4) as u32;
        // SAFETY: a buffer of `bytes` bytes.
        if unsafe { K32EnumProcesses(pids.as_mut_ptr(), bytes, &mut needed) } == 0 {
            return None;
        }
        if needed < bytes {
            let n = needed as usize / 4;
            return Some(pids[..n].iter().filter(|&&p| p != 0 && !excluded.contains(&p)).count() as u32);
        }
        pids.resize(pids.len() * 2, 0);
    }
}

/// `(total, available)` physical RAM in MiB.
pub fn ram_mib() -> Option<(f64, f64)> {
    // SAFETY: POD out-struct with its length set.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: as above.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0)
        .then(|| (m.ullTotalPhys as f64 / MIB, m.ullAvailPhys as f64 / MIB))
}

fn working_set_mib(process: HANDLE) -> Option<f64> {
    // SAFETY: POD out-struct with its size passed.
    let mut c: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    let cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    c.cb = cb;
    // SAFETY: as above; `process` is a valid handle.
    (unsafe { K32GetProcessMemoryInfo(process, &mut c, cb) } != 0).then(|| c.WorkingSetSize as f64 / MIB)
}

/// Kernel + user time of a process, 100 ns units.
fn process_time(process: HANDLE) -> Option<u64> {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut c, mut e, mut k, mut u) = (z, z, z, z);
    // SAFETY: valid handle and out pointers.
    (unsafe { GetProcessTimes(process, &mut c, &mut e, &mut k, &mut u) } != 0).then(|| ft(k) + ft(u))
}

/// `(idle, kernel incl. idle, user)` of all processors, 100 ns units.
fn system_times() -> Option<(u64, u64, u64)> {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut i, mut k, mut u) = (z, z, z);
    // SAFETY: valid out pointers.
    (unsafe { GetSystemTimes(&mut i, &mut k, &mut u) } != 0).then(|| (ft(i), ft(k), ft(u)))
}

/// CPU shares (percent of all processors) between two readings:
/// `(other, game)`, where other = busy - game.
pub fn cpu_split(sys0: (u64, u64, u64), sys1: (u64, u64, u64), game: u64) -> Option<(f64, f64)> {
    let idle = sys1.0.checked_sub(sys0.0)?;
    let total = sys1.1.checked_sub(sys0.1)? + sys1.2.checked_sub(sys0.2)?;
    if total == 0 {
        return None;
    }
    let busy = total.saturating_sub(idle) as f64;
    let pct = |x: f64| (x / total as f64 * 100.0).clamp(0.0, 100.0);
    Some((pct((busy - game as f64).max(0.0)), pct(game as f64)))
}

type PdhOpenQueryFn = unsafe extern "system" fn(*const u16, usize, *mut isize) -> u32;
type PdhAddCounterFn = unsafe extern "system" fn(isize, *const u16, usize, *mut isize) -> u32;
type PdhQueryFn = unsafe extern "system" fn(isize) -> u32;
type PdhValueFn = unsafe extern "system" fn(isize, u32, *mut u32, *mut PDH_FMT_COUNTERVALUE) -> u32;
type PdhArrayFn = unsafe extern "system" fn(isize, u32, *mut u32, *mut u32, *mut PDH_FMT_COUNTERVALUE_ITEM_W) -> u32;

/// The six functions of `pdh.dll` in use, from the system folder's copy
/// (loaded once, kept for the life of the process).
struct PdhApi {
    open_query: PdhOpenQueryFn,
    add_english_counter: PdhAddCounterFn,
    collect_query_data: PdhQueryFn,
    close_query: PdhQueryFn,
    formatted_counter_array: PdhArrayFn,
    formatted_counter_value: PdhValueFn,
}

fn pdh_api() -> Option<&'static PdhApi> {
    static API: OnceLock<Option<PdhApi>> = OnceLock::new();
    API.get_or_init(|| {
        let lib = crate::system_library("pdh.dll");
        if lib.is_null() {
            return None;
        }
        // SAFETY: exports of pdh.dll with these documented signatures.
        unsafe {
            let f = |name: &std::ffi::CStr| GetProcAddress(lib, name.as_ptr().cast());
            type Raw = unsafe extern "system" fn() -> isize;
            Some(PdhApi {
                open_query: std::mem::transmute::<Raw, PdhOpenQueryFn>(f(c"PdhOpenQueryW")?),
                add_english_counter: std::mem::transmute::<Raw, PdhAddCounterFn>(f(c"PdhAddEnglishCounterW")?),
                collect_query_data: std::mem::transmute::<Raw, PdhQueryFn>(f(c"PdhCollectQueryData")?),
                close_query: std::mem::transmute::<Raw, PdhQueryFn>(f(c"PdhCloseQuery")?),
                formatted_counter_array: std::mem::transmute::<Raw, PdhArrayFn>(f(c"PdhGetFormattedCounterArrayW")?),
                formatted_counter_value: std::mem::transmute::<Raw, PdhValueFn>(f(c"PdhGetFormattedCounterValue")?),
            })
        }
    })
    .as_ref()
}

/// A PDH query over the two GPU counters.
struct Pdh {
    api: &'static PdhApi,
    query: isize,
    memory: Option<isize>,
    engine: Option<isize>,
}

impl Pdh {
    fn open() -> Result<Self, String> {
        let api = pdh_api().ok_or("pdh.dll of the system folder not loaded")?;
        let mut query = 0isize;
        // SAFETY: out pointer; closed in `drop`.
        let rc = unsafe { (api.open_query)(std::ptr::null(), 0, &mut query) };
        if rc != 0 {
            return Err(format!("PdhOpenQuery {rc:#x}"));
        }
        let add = |path: &str| {
            let mut c = 0isize;
            let p = wide(path);
            // SAFETY: our query, a NUL-terminated path, an out pointer.
            let rc = unsafe { (api.add_english_counter)(query, p.as_ptr(), 0, &mut c) };
            if rc == 0 { Ok(c) } else { Err(format!("{path}: PDH {rc:#x}")) }
        };
        let (memory, engine) = (add(MEMORY_COUNTER), add(ENGINE_COUNTER));
        if memory.is_err() && engine.is_err() {
            // SAFETY: our query.
            unsafe { (api.close_query)(query) };
            return Err(memory.err().unwrap_or_default());
        }
        Ok(Self { api, query, memory: memory.ok(), engine: engine.ok() })
    }

    fn collect(&self) -> bool {
        // SAFETY: our query.
        unsafe { (self.api.collect_query_data)(self.query) == 0 }
    }

    /// Every instance of a counter as `(numbers of its name, value)`; the
    /// names themselves are dropped with the buffer.
    fn read(&self, counter: isize) -> Option<Vec<(Instance, f64)>> {
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: size query with no buffer.
        let rc = unsafe {
            (self.api.formatted_counter_array)(counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut())
        };
        if rc != PDH_MORE_DATA || size == 0 {
            return (rc == 0).then(Vec::new);
        }
        // 8-aligned buffer of `size` bytes: the items, then their names.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let items = buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        // SAFETY: a buffer of the size PDH asked for.
        let rc = unsafe { (self.api.formatted_counter_array)(counter, PDH_FMT_DOUBLE, &mut size, &mut count, items) };
        if rc != 0 {
            return None;
        }
        let mut out = Vec::with_capacity(count as usize);
        for k in 0..count as usize {
            // SAFETY: PDH filled `count` items; each non-null name is a
            // NUL-terminated string inside `buf`.
            let (name, status, value) = unsafe {
                let it = &*items.add(k);
                if it.szName.is_null() {
                    continue;
                }
                let mut len = 0usize;
                while *it.szName.add(len) != 0 {
                    len += 1;
                }
                (
                    std::slice::from_raw_parts(it.szName, len),
                    it.FmtValue.CStatus,
                    it.FmtValue.Anonymous.doubleValue,
                )
            };
            if status != PDH_CSTATUS_VALID_DATA && status != PDH_CSTATUS_NEW_DATA {
                continue;
            }
            // Only the numbers of the name are kept.
            if let Some(inst) = parse_instance(&String::from_utf16_lossy(name)) {
                out.push((inst, value));
            }
        }
        Some(out)
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        // SAFETY: our query, closed once.
        unsafe { (self.api.close_query)(self.query) };
    }
}

fn open_pdh() -> (Option<Pdh>, String, String) {
    match Pdh::open() {
        Ok(p) => {
            let st = |c: Option<isize>, path: &str| {
                if c.is_some() {
                    "ok".to_owned()
                } else {
                    format!("unavailable: PDH counter {path} missing")
                }
            };
            let (m, e) = (st(p.memory, MEMORY_COUNTER), st(p.engine, ENGINE_COUNTER));
            (Some(p), m, e)
        }
        Err(e) => (None, format!("unavailable: {e}"), format!("unavailable: {e}")),
    }
}

/// CPU load of Windows' `System`, `Memory Compression` and `dwm` processes,
/// each in percent of all processors; `None` where Windows gives no value
/// (`Memory Compression` does not run on every PC).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WindowsCpu {
    pub system_pct: Option<f64>,
    pub memory_compression_pct: Option<f64>,
    pub dwm_pct: Option<f64>,
}

/// A PDH query over the three counters of [`WindowsCpu`], of its own: it is read
/// right beside the system's CPU times, and works without the GPU counters.
struct WindowsCpuQuery {
    api: &'static PdhApi,
    query: isize,
    system: Option<isize>,
    compression: Option<isize>,
    dwm: Option<isize>,
}

impl WindowsCpuQuery {
    fn open() -> Option<Self> {
        let api = pdh_api()?;
        let mut query = 0isize;
        // SAFETY: out pointer; closed in `drop`.
        if unsafe { (api.open_query)(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        let add = |path: &str| {
            let mut c = 0isize;
            let p = wide(path);
            // SAFETY: our query, a NUL-terminated path, an out pointer.
            (unsafe { (api.add_english_counter)(query, p.as_ptr(), 0, &mut c) } == 0).then_some(c)
        };
        let (system, compression, dwm) = (add(SYSTEM_CPU_COUNTER), add(COMPRESSION_CPU_COUNTER), add(DWM_CPU_COUNTER));
        Some(Self { api, query, system, compression, dwm })
    }

    /// The load since the last call; no value on the first one.
    fn collect(&self) -> WindowsCpu {
        // SAFETY: our query.
        if unsafe { (self.api.collect_query_data)(self.query) } != 0 {
            return WindowsCpu::default();
        }
        let processors = f64::from(crate::logical_cores().max(1));
        let read = |counter: Option<isize>| {
            // SAFETY: POD out-struct.
            let mut v: PDH_FMT_COUNTERVALUE = unsafe { std::mem::zeroed() };
            let format = PDH_FMT_DOUBLE | PDH_FMT_NOCAP100;
            // SAFETY: a counter of our query; the type pointer may be null.
            let rc = unsafe { (self.api.formatted_counter_value)(counter?, format, std::ptr::null_mut(), &mut v) };
            if rc != 0 || (v.CStatus != PDH_CSTATUS_VALID_DATA && v.CStatus != PDH_CSTATUS_NEW_DATA) {
                return None;
            }
            // SAFETY: `PDH_FMT_DOUBLE` fills the double.
            let one_processor = unsafe { v.Anonymous.doubleValue };
            one_processor.is_finite().then(|| (one_processor / processors).clamp(0.0, 100.0))
        };
        WindowsCpu {
            system_pct: read(self.system),
            memory_compression_pct: read(self.compression),
            dwm_pct: read(self.dwm),
        }
    }
}

impl Drop for WindowsCpuQuery {
    fn drop(&mut self) {
        // SAFETY: our query, closed once.
        unsafe { (self.api.close_query)(self.query) };
    }
}

/// One reference point for the rates.
#[derive(Clone, Copy)]
struct Mark {
    sys: (u64, u64, u64),
    game: u64,
}

/// Samples the other processes' load for one run.
pub struct Sampler {
    own_pid: u32,
    pdh: Option<Pdh>,
    windows_cpu: Option<WindowsCpuQuery>,
    adapter: Option<(u32, i32)>,
    mark: Option<Mark>,
    next_t: f64,
    load: BackgroundLoad,
}

// SAFETY: the handles are process-wide kernel/PDH handles used from one
// thread at a time (the worker).
unsafe impl Send for Sampler {}

impl Sampler {
    /// `adapter`: the LUID of the GPU the title renders with and its
    /// dedicated VRAM (from the telemetry's adapter choice).
    pub fn new(adapter: Option<((u32, i32), f64)>) -> Self {
        // SAFETY: plain call.
        let own_pid = unsafe { GetCurrentProcessId() };
        let (pdh, vram_status, gpu_status) = open_pdh();
        let load = BackgroundLoad {
            ram_total_mib: ram_mib().map_or(0.0, |r| r.0),
            vram_total_mib: adapter.map(|a| a.1),
            vram_status,
            gpu_status,
            ..BackgroundLoad::default()
        };
        Self {
            own_pid,
            pdh,
            windows_cpu: WindowsCpuQuery::open(),
            adapter: adapter.map(|a| a.0),
            mark: None,
            next_t: f64::INFINITY,
            load,
        }
    }

    fn take_mark(&mut self) -> Option<Mark> {
        // SAFETY: the pseudo handle of this process.
        let game = process_time(unsafe { GetCurrentProcess() })?;
        Some(Mark { sys: system_times()?, game })
    }

    /// Starts a rate interval (CPU times, PDH engine rates).
    pub fn prime(&mut self) {
        if let Some(p) = &self.pdh {
            p.collect();
        }
        if let Some(w) = &self.windows_cpu {
            w.collect();
        }
        self.mark = self.take_mark();
    }

    /// One sample over the interval since `prime` or the last sample.
    pub fn sample(&mut self, t_s: f64) -> Option<Sample> {
        let started = Instant::now();
        let prev = self.mark?;
        // Right before the CPU times, so both cover the same interval.
        let windows = self.windows_cpu.as_ref().map(WindowsCpuQuery::collect).unwrap_or_default();
        let now = self.take_mark()?;
        self.mark = Some(now);
        let (cpu_other, cpu_game) = cpu_split(prev.sys, now.sys, now.game.saturating_sub(prev.game))?;
        let excluded = [self.own_pid];
        let (ram_total, ram_avail) = ram_mib()?;
        // SAFETY: the pseudo handle of this process.
        let game_ws = working_set_mib(unsafe { GetCurrentProcess() }).unwrap_or(0.0);
        let (mut vram, mut gpu) = (None, None);
        let (mut gpu_game, mut gpu_contention) = (None, None);
        if let Some(p) = &self.pdh
            && p.collect()
        {
            vram = p.memory.and_then(|c| p.read(c)).map(|v| vram_other_mib(&v, &excluded, self.adapter));
            if let Some(v) = p.engine.and_then(|c| p.read(c)) {
                let (other, game, contention) = gpu_split(&v, self.own_pid, self.adapter);
                (gpu, gpu_game, gpu_contention) = (Some(other), game, contention);
            }
        }
        let s = Sample {
            t_s,
            process_count: process_count(&excluded)?,
            ram_other_mib: (ram_total - ram_avail - game_ws).max(0.0),
            ram_game_mib: game_ws,
            ram_available_mib: ram_avail,
            cpu_other_pct: cpu_other,
            cpu_game_pct: cpu_game,
            vram_other_mib: vram,
            gpu_other_pct: gpu,
            gpu_game_pct: gpu_game,
            gpu_contention_pct: gpu_contention,
            windows_system_cpu_pct: windows.system_pct,
            windows_memory_compression_cpu_pct: windows.memory_compression_pct,
            windows_dwm_cpu_pct: windows.dwm_pct,
        };
        self.load.cost_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        Some(s)
    }

    /// The pre-run baseline: one second, taken by the caller as
    /// `prime`, a one-second wait, then this.
    pub fn set_baseline(&mut self) {
        self.load.baseline = self.sample(-INTERVAL_S);
    }

    /// The verdict of the baseline alone (logged and shown before a run).
    pub fn baseline_verdict(&self) -> String {
        match self.load.baseline_cleanliness() {
            Some((v, r)) if r.is_empty() => v.to_owned(),
            Some((v, r)) => format!("{v} ({})", r.join(", ")),
            None => "n/a (no baseline sample)".into(),
        }
    }

    /// Called at the start of the measured window.
    pub fn start_measurement(&mut self) {
        self.prime();
        self.next_t = INTERVAL_S;
    }

    /// Samples when `t_s` (seconds since the measurement start) reached the
    /// next whole second.
    pub fn poll(&mut self, t_s: f64) {
        if t_s + 1e-9 < self.next_t {
            return;
        }
        if let Some(s) = self.sample(t_s) {
            self.load.samples.push(s);
        }
        self.next_t = ((t_s / INTERVAL_S).floor() + 1.0) * INTERVAL_S;
    }

    pub fn finish(self) -> BackgroundLoad {
        self.load
    }
}

/// One background-load sample taken by [`HostSampler`], excluding the sampler
/// process itself and any caller-specified PIDs. Plain numbers and fixed
/// status strings only.
#[derive(Debug, Clone, PartialEq)]
pub struct IdleSample {
    pub qpc_ticks: u64,
    pub qpc_hz: u64,
    pub qpc_ns: Option<u64>,
    pub interval_s: f64,
    /// Every process but the excluded ones; with the game known, also without
    /// `windows_cpu`.
    pub background_cpu_pct: f64,
    /// Windows' own load, always reported.
    pub windows_cpu: WindowsCpu,
    /// Busiest engine on the GPU the game renders on; on every GPU while that
    /// one is unknown.
    pub background_gpu_pct: Option<f64>,
    /// Busiest engine on the other GPUs (0 while the render GPU is unknown).
    pub background_gpu_other_adapters_pct: Option<f64>,
    /// LUID of the GPU the game renders on, once one sample showed it.
    pub render_adapter: Option<(u32, i32)>,
    pub vram_other_mib: Option<f64>,
    pub ram_total_mib: f64,
    pub ram_other_mib: f64,
    pub ram_available_mib: f64,
    pub process_count: u32,
    pub gpu_status: String,
    pub vram_status: String,
    pub invalid_gpu_counters: u32,
    pub sampling_cost_ms: f64,
}

/// Owned `PROCESS_QUERY_LIMITED_INFORMATION` handle for one excluded process.
struct ExcludedProcess {
    handle: HANDLE,
    last_cpu: Option<u64>,
}

impl Drop for ExcludedProcess {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: handle returned by `OpenProcess` in `HostSampler::new`,
            // closed once.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

/// External host background-load sampler that excludes the calling process plus
/// any caller-supplied PIDs (for `VIrage-App check-idle` and external
/// runners).
pub struct HostSampler {
    excluded_pids: Vec<u32>,
    game_pids: Vec<u32>,
    excluded_handles: Vec<ExcludedProcess>,
    pdh: Option<Pdh>,
    windows_cpu: Option<WindowsCpuQuery>,
    /// The GPU `game_pids` render on, kept across samples.
    render_adapter: Option<(u32, i32)>,
    vram_status: String,
    gpu_status: String,
    last_sys: Option<(u64, u64, u64)>,
    last_own_cpu: Option<u64>,
    last_instant: Instant,
}

// SAFETY: process and PDH handles are owned exclusively by this sampler and
// used from one thread at a time through `&mut self`.
unsafe impl Send for HostSampler {}

impl HostSampler {
    /// Creates a host sampler excluding the current process and every PID in
    /// `excluded_pids` and `game_pids`, and immediately primes CPU and PDH rate
    /// counters. Once `game_pids` use a GPU, only that GPU counts in
    /// `background_gpu_pct` (see [`render_adapter`]). With `game_pids`,
    /// `background_cpu_pct` leaves out Windows' own load ([`WindowsCpu`]): most
    /// of it is then work for the game, such as paging its data in and
    /// presenting its frames.
    pub fn new(excluded_pids: Vec<u32>, game_pids: Vec<u32>) -> Self {
        // SAFETY: plain query.
        let own_pid = unsafe { GetCurrentProcessId() };
        let mut unique_pids = Vec::with_capacity(excluded_pids.len() + game_pids.len() + 1);
        unique_pids.push(own_pid);
        for pid in excluded_pids.into_iter().chain(game_pids.iter().copied()) {
            if pid != 0 && !unique_pids.contains(&pid) {
                unique_pids.push(pid);
            }
        }
        let mut excluded_handles = Vec::new();
        for &pid in &unique_pids {
            if pid == own_pid {
                continue;
            }
            // SAFETY: read-only limited query access; owned by `ExcludedProcess`
            // and closed in `Drop`.
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if !handle.is_null() {
                excluded_handles.push(ExcludedProcess { handle, last_cpu: None });
            }
        }
        let (pdh, vram_status, gpu_status) = open_pdh();
        let mut sampler = Self {
            excluded_pids: unique_pids,
            game_pids,
            excluded_handles,
            pdh,
            windows_cpu: WindowsCpuQuery::open(),
            render_adapter: None,
            vram_status,
            gpu_status,
            last_sys: None,
            last_own_cpu: None,
            last_instant: Instant::now(),
        };
        sampler.prime();
        sampler
    }

    /// Resets the baseline for rate counters (CPU times and PDH GPU engines).
    pub fn prime(&mut self) {
        if let Some(p) = &self.pdh {
            p.collect();
        }
        if let Some(w) = &self.windows_cpu {
            w.collect();
        }
        self.last_sys = system_times();
        // SAFETY: the pseudo handle of this process.
        self.last_own_cpu = process_time(unsafe { GetCurrentProcess() });
        for entry in &mut self.excluded_handles {
            entry.last_cpu = process_time(entry.handle);
        }
        self.last_instant = Instant::now();
    }

    /// Takes one background-load sample over the interval since `new`, `prime`,
    /// or the previous successful `sample`.
    pub fn sample(&mut self) -> Result<IdleSample, String> {
        let started = Instant::now();
        let Some(prev_sys) = self.last_sys else {
            return Err("system CPU times unavailable".to_owned());
        };
        let now_instant = Instant::now();
        let interval_s = now_instant.duration_since(self.last_instant).as_secs_f64();
        // Right before the system's times, so both cover the same interval.
        let windows_cpu = self.windows_cpu.as_ref().map(WindowsCpuQuery::collect).unwrap_or_default();
        let now_sys = system_times().ok_or_else(|| "GetSystemTimes failed".to_owned())?;

        // SAFETY: the pseudo handle of this process.
        let now_own_cpu = process_time(unsafe { GetCurrentProcess() });
        let mut excluded_cpu = match (self.last_own_cpu, now_own_cpu) {
            (Some(prev), Some(now)) => now.saturating_sub(prev),
            _ => 0,
        };
        let mut next_handle_cpus = Vec::with_capacity(self.excluded_handles.len());
        for entry in &self.excluded_handles {
            let now_t = process_time(entry.handle);
            if let (Some(prev), Some(now)) = (entry.last_cpu, now_t) {
                excluded_cpu = excluded_cpu.saturating_add(now.saturating_sub(prev));
            }
            next_handle_cpus.push(now_t);
        }

        let (mut background_cpu_pct, _) = cpu_split(prev_sys, now_sys, excluded_cpu)
            .ok_or_else(|| "system CPU time did not advance over the sampling interval".to_owned())?;
        if !self.game_pids.is_empty() {
            background_cpu_pct = cpu_without_windows(
                background_cpu_pct,
                &[windows_cpu.system_pct, windows_cpu.memory_compression_pct, windows_cpu.dwm_pct],
            );
        }

        let (ram_total_mib, ram_available_mib) =
            ram_mib().ok_or_else(|| "GlobalMemoryStatusEx failed".to_owned())?;
        // SAFETY: the pseudo handle of this process.
        let mut excluded_ws = working_set_mib(unsafe { GetCurrentProcess() }).unwrap_or(0.0);
        for entry in &self.excluded_handles {
            excluded_ws += working_set_mib(entry.handle).unwrap_or(0.0);
        }
        let ram_other_mib = (ram_total_mib - ram_available_mib - excluded_ws).max(0.0);

        let proc_count = process_count(&self.excluded_pids)
            .ok_or_else(|| "K32EnumProcesses failed".to_owned())?;

        let (mut vram, mut invalid_gpu_counters) = (None, 0u32);
        let (mut background_gpu_pct, mut background_gpu_other_adapters_pct) = (None, None);
        let mut gpu_status = self.gpu_status.clone();
        let mut vram_status = self.vram_status.clone();
        if let Some(p) = &self.pdh {
            if p.collect() {
                if let Some(c) = p.memory {
                    match p.read(c) {
                        Some(v) => vram = Some(vram_other_mib(&v, &self.excluded_pids, None)),
                        None => vram_status = "error: PDH memory counter read failed".to_owned(),
                    }
                }
                if let Some(c) = p.engine {
                    match p.read(c) {
                        Some(v) => {
                            self.render_adapter = render_adapter(&v, &self.game_pids, self.render_adapter);
                            let (on_render, elsewhere, invalid) =
                                background_gpu(&v, &self.excluded_pids, self.render_adapter);
                            background_gpu_pct = Some(on_render);
                            background_gpu_other_adapters_pct = Some(elsewhere);
                            invalid_gpu_counters = invalid;
                        }
                        None => gpu_status = "error: PDH engine counter read failed".to_owned(),
                    }
                }
            } else {
                if p.engine.is_some() {
                    gpu_status = "error: PdhCollectQueryData failed".to_owned();
                }
                if p.memory.is_some() {
                    vram_status = "error: PdhCollectQueryData failed".to_owned();
                }
            }
        }

        self.last_sys = Some(now_sys);
        self.last_own_cpu = now_own_cpu;
        for (entry, next_cpu) in self.excluded_handles.iter_mut().zip(next_handle_cpus) {
            entry.last_cpu = next_cpu;
        }
        self.last_instant = now_instant;

        let qpc_hz = crate::qpc_frequency();
        let qpc_ticks = crate::qpc_now();
        let qpc_ns = crate::qpc_ticks_to_ns(qpc_ticks, qpc_hz);
        let sampling_cost_ms = started.elapsed().as_secs_f64() * 1000.0;

        Ok(IdleSample {
            qpc_ticks,
            qpc_hz,
            qpc_ns,
            interval_s,
            background_cpu_pct,
            windows_cpu,
            background_gpu_pct,
            background_gpu_other_adapters_pct,
            render_adapter: self.render_adapter,
            vram_other_mib: vram,
            ram_total_mib,
            ram_other_mib,
            ram_available_mib,
            process_count: proc_count,
            gpu_status,
            vram_status,
            invalid_gpu_counters,
            sampling_cost_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_names_give_numbers_only() {
        let m = parse_instance("pid_1234_luid_0x00000000_0x0000C3C1_phys_0").unwrap();
        assert_eq!(m, Instance { pid: 1234, luid: (0xC3C1, 0), phys: 0, eng: None, three_d: false });
        let e = parse_instance("pid_88_luid_0x00000001_0x0000D1F6_phys_0_eng_3_engtype_VideoDecode").unwrap();
        assert_eq!(e, Instance { pid: 88, luid: (0xD1F6, 1), phys: 0, eng: Some(3), three_d: false });
        assert_eq!(luid_text(e.luid), "luid_0x00000001_0x0000d1f6");
        for (name, three_d) in [
            ("pid_88_luid_0x00000000_0x0000D1F6_phys_0_eng_0_engtype_3D", true),
            ("pid_88_luid_0x00000000_0x0000D1F6_phys_0_eng_0_engtype_Compute_0", false),
            ("pid_88_luid_0x00000000_0x0000D1F6_phys_0_eng_0_engtype_", false),
            ("pid_88_luid_0x00000000_0x0000D1F6_phys_0_eng_0", false),
        ] {
            assert_eq!(parse_instance(name).unwrap().three_d, three_d, "{name}");
        }
        for bad in ["", "pid_x_luid_0x0_0x0_phys_0", "luid_0x0_0x0", "pid_1_luid_0x0_0x0_phys_0_foo_1", "_Total"] {
            assert_eq!(parse_instance(bad), None, "{bad}");
        }
    }

    #[test]
    fn totals_leave_out_the_excluded_processes_and_other_adapters() {
        let gpu = (0xC3C1u32, 0i32);
        let igpu = (0xD1F6u32, 0i32);
        let i = |pid, luid, eng| Instance { pid, luid, phys: 0, eng, three_d: false };
        let mem = vec![
            (i(10, gpu, None), 512.0 * MIB),  // the title
            (i(20, gpu, None), 256.0 * MIB),  // a browser, say
            (i(30, gpu, None), 128.0 * MIB),  // excluded as well
            (i(40, igpu, None), 999.0 * MIB), // on the other adapter
        ];
        assert_eq!(vram_other_mib(&mem, &[10, 30], Some(gpu)), 256.0);
        assert_eq!(vram_other_mib(&mem, &[10, 30], None), 256.0 + 999.0);
        let eng = vec![
            (i(10, gpu, Some(0)), 90.0), // the title's 3D engine
            (i(10, gpu, Some(2)), 20.0), // the title's copy engine
            (i(20, gpu, Some(0)), 3.0),
            (i(21, gpu, Some(0)), 2.5),
            (i(20, gpu, Some(4)), 7.0), // video decode engine: busiest of the others
            (i(40, igpu, Some(0)), 50.0),
        ];
        // Others' busiest engine 7 %; on the title's busiest engine (3D)
        // the others have 3 + 2.5 %.
        assert_eq!(gpu_split(&eng, 10, Some(gpu)), (7.0, Some(90.0), Some(5.5)));
        // Every adapter: the other adapter's engine is a separate engine.
        assert_eq!(gpu_split(&eng, 10, None), (50.0, Some(90.0), Some(5.5)));
        // No engine time of the title: no title engine, no contention (and
        // every process counts as another: 90 + 3 + 2.5 on the 3D engine).
        assert_eq!(gpu_split(&eng, 99, Some(gpu)), (95.5, None, None));
        assert_eq!(gpu_split(&[], 10, Some(gpu)), (0.0, None, None));
    }

    #[test]
    fn gpu_split_excluding_drops_excluded_pids_and_counts_invalid_values() {
        let gpu = (0xC3C1u32, 0i32);
        let i = |pid, eng| Instance { pid, luid: gpu, phys: 0, eng: Some(eng), three_d: false };
        let items = vec![
            (i(10, 0), 80.0),        // excluded runner/game PID
            (i(11, 0), 150.0),       // excluded PID with invalid value: ignored, not counted
            (i(20, 0), 4.0),         // valid background
            (i(21, 0), 2.5),         // valid background on same engine -> 6.5
            (i(22, 1), -0.5),        // invalid negative
            (i(23, 1), 100.1),       // invalid > 100
            (i(24, 1), f64::NAN),    // invalid NaN
            (i(25, 1), f64::INFINITY), // invalid Inf
            (i(26, 2), 0.0),         // valid lower bound
            (i(27, 3), 100.0),       // valid upper bound
        ];
        assert_eq!(gpu_split_excluding(&items, None, &[10, 11], Some(gpu)), (100.0, None, None, 4));
        assert_eq!(gpu_split_excluding(&items, None, &[10, 11, 27], Some(gpu)), (6.5, None, None, 4));
    }

    const RTX: (u32, i32) = (0x142DB, 0);
    const IGPU: (u32, i32) = (0x13DF6, 0);
    const GAME: u32 = 4242;
    const DWM: u32 = 2116;

    fn engine(pid: u32, luid: (u32, i32), pct: f64) -> (Instance, f64) {
        (Instance { pid, luid, phys: 0, eng: Some(0), three_d: true }, pct)
    }

    fn copy_engine(pid: u32, luid: (u32, i32), pct: f64) -> (Instance, f64) {
        (Instance { pid, luid, phys: 0, eng: Some(1), three_d: false }, pct)
    }

    /// The choice after `items`, and the background load it leads to.
    fn hybrid(items: &[(Instance, f64)], current: Option<(u32, i32)>) -> (Option<(u32, i32)>, (f64, f64, u32)) {
        let render = render_adapter(items, &[GAME], current);
        (render, background_gpu(items, &[GAME], render))
    }

    #[test]
    fn background_gpu_counts_only_the_games_gpu() {
        // The game's own present copy on the display GPU does not make that its GPU.
        let game = [engine(GAME, RTX, 99.0), engine(GAME, IGPU, 5.0)];
        let on_display = [game[0], game[1], engine(DWM, IGPU, 30.0)];
        assert_eq!(hybrid(&on_display, None), (Some(RTX), (0.0, 30.0, 0)));
        let on_render = [game[0], game[1], engine(DWM, RTX, 30.0)];
        assert_eq!(hybrid(&on_render, None), (Some(RTX), (30.0, 0.0, 0)));
        // Invalid readings are counted on either GPU.
        let broken = [game[0], engine(DWM, IGPU, 150.0), engine(DWM, RTX, -1.0)];
        assert_eq!(hybrid(&broken, None), (Some(RTX), (0.0, 0.0, 2)));
    }

    #[test]
    fn every_gpu_counts_until_the_games_gpu_is_known() {
        // No game, a game not on a GPU yet, an idle one, a tie, an invalid reading.
        let others = [engine(DWM, IGPU, 30.0), engine(DWM, RTX, 4.0)];
        assert_eq!(render_adapter(&others, &[], None), None);
        for game in [
            vec![],
            vec![engine(GAME, IGPU, 0.0), engine(GAME, RTX, 0.0)],
            vec![engine(GAME, IGPU, 5.0), engine(GAME, RTX, 5.0)],
            vec![engine(GAME, RTX, 150.0)],
            vec![engine(GAME, RTX, f64::NAN)],
        ] {
            let items: Vec<_> = game.into_iter().chain(others).collect();
            assert_eq!(hybrid(&items, None), (None, (30.0, 0.0, 0)), "{items:?}");
        }
    }

    #[test]
    fn the_games_gpu_survives_a_quiet_second_and_light_display_work() {
        // The render GPU idles for a second while the present copy shows on the other.
        let quiet = [engine(GAME, RTX, 0.0), engine(GAME, IGPU, 2.0), engine(DWM, RTX, 30.0)];
        assert_eq!(hybrid(&quiet, Some(RTX)), (Some(RTX), (30.0, 0.0, 0)));
        let tie = [engine(GAME, RTX, 50.0), engine(GAME, IGPU, 50.0), engine(DWM, IGPU, 30.0)];
        assert_eq!(hybrid(&tie, Some(RTX)), (Some(RTX), (0.0, 30.0, 0)));
        // A GPU that carries the game's load takes over; just below the limit it does not.
        assert_eq!(render_adapter(&[engine(GAME, RTX, 9.9)], &[GAME], Some(IGPU)), Some(IGPU));
        assert_eq!(render_adapter(&[engine(GAME, RTX, 10.0)], &[GAME], Some(IGPU)), Some(RTX));
    }

    #[test]
    fn the_games_3d_engines_decide_its_gpu() {
        let items = [copy_engine(GAME, IGPU, 40.0), engine(GAME, RTX, 20.0)];
        assert_eq!(render_adapter(&items, &[GAME], None), Some(RTX));
        // No 3D engine busy: the others decide.
        let items = [copy_engine(GAME, IGPU, 40.0), engine(GAME, RTX, 0.0)];
        assert_eq!(render_adapter(&items, &[GAME], None), Some(IGPU));
        // A tie of two engines of one GPU is no tie; a later, busier GPU ends one.
        let items = [engine(GAME, RTX, 20.0), engine(GAME, RTX, 20.0)];
        assert_eq!(render_adapter(&items, &[GAME], None), Some(RTX));
        let items = [engine(GAME, RTX, 20.0), engine(GAME, IGPU, 20.0), engine(GAME, RTX, 60.0)];
        assert_eq!(render_adapter(&items, &[GAME], None), Some(RTX));
    }

    #[test]
    fn cpu_split_is_a_share_of_all_processors() {
        // 4 s of processor time over the interval (e.g. 4 cores x 1 s),
        // 1 s idle -> 75 % busy; the title used 2 s (50 %), the others 25 %.
        let s0 = (0, 0, 0);
        let s1 = (10_000_000, 25_000_000, 15_000_000); // idle, kernel (incl. idle), user
        let (other, game) = cpu_split(s0, s1, 20_000_000).unwrap();
        assert!((game - 50.0).abs() < 1e-9 && (other - 25.0).abs() < 1e-9, "{other} {game}");
        assert_eq!(cpu_split(s0, s0, 0), None);
        // Never negative when the processes' clocks run ahead of the system's.
        assert_eq!(cpu_split(s0, s1, 40_000_000).unwrap().0, 0.0);
    }

    #[test]
    fn real_sampler_measures_this_machine() {
        let mut s = Sampler::new(None);
        s.prime();
        // Some CPU work of our own ("the title") during the interval.
        let t = Instant::now();
        let mut x = 0u64;
        while t.elapsed().as_millis() < 300 {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
        }
        std::hint::black_box(x);
        let sample = s.sample(0.3).expect("sample");
        let (total, avail) = ram_mib().unwrap();
        println!(
            "processes {} | RAM total {total:.0} avail {avail:.0} other {:.0} game {:.1} MiB | CPU other {:.2} % game {:.2} % | VRAM other {:?} MiB ({}) | GPU other {:?} % title {:?} % contention {:?} % ({}) | cost {:.2} ms",
            sample.process_count,
            sample.ram_other_mib,
            sample.ram_game_mib,
            sample.cpu_other_pct,
            sample.cpu_game_pct,
            sample.vram_other_mib,
            s.load.vram_status,
            sample.gpu_other_pct,
            sample.gpu_game_pct,
            sample.gpu_contention_pct,
            s.load.gpu_status,
            s.load.cost_ms[0]
        );
        assert!(sample.process_count > 10);
        assert!(sample.ram_other_mib > 0.0 && sample.ram_other_mib < total);
        assert!(sample.ram_game_mib > 0.0);
        assert!((0.0..=100.0).contains(&sample.cpu_other_pct) && sample.cpu_game_pct > 0.0);
        // The test itself spun one processor for the whole interval.
        assert!(sample.cpu_game_pct >= 100.0 / crate::logical_cores() as f64 * 0.5);
        assert!((0.0..=100.0).contains(&sample.windows_system_cpu_pct.expect("CPU load of the System process")));
        if s.load.vram_status == "ok" {
            assert!(sample.vram_other_mib.is_some());
        }
        let load = s.finish();
        assert_eq!(load.ram_total_mib.round(), total.round());
    }

    #[test]
    fn host_sampler_measures_this_machine() {
        let mut s = HostSampler::new(vec![0, u32::MAX], vec![u32::MAX - 1]);
        std::thread::sleep(std::time::Duration::from_millis(120));
        let sample = s.sample().expect("host idle sample");
        assert!(sample.qpc_hz > 0);
        assert!(sample.qpc_ticks > 0);
        assert!(sample.qpc_ns.is_some());
        assert!(sample.interval_s > 0.0);
        assert!(sample.process_count > 5);
        assert!(sample.ram_total_mib > 0.0);
        assert!(sample.ram_other_mib >= 0.0 && sample.ram_other_mib <= sample.ram_total_mib);
        assert!((0.0..=100.0).contains(&sample.background_cpu_pct));
        // Every Windows has a `System` process; `Memory Compression` is
        // optional, and `dwm` needs a desktop.
        let system = sample.windows_cpu.system_pct.expect("CPU load of the System process");
        assert!((0.0..=100.0).contains(&system));
        for v in [sample.windows_cpu.memory_compression_pct, sample.windows_cpu.dwm_pct] {
            assert!(v.is_none_or(|v| (0.0..=100.0).contains(&v)));
        }
        assert!(sample.sampling_cost_ms >= 0.0);
        if sample.gpu_status == "ok" {
            assert!(sample.background_gpu_pct.is_some());
            assert_eq!(sample.background_gpu_other_adapters_pct, Some(0.0));
        }
        assert_eq!(sample.render_adapter, None);
    }

    #[test]
    fn poll_samples_once_a_second_after_the_measurement_starts() {
        let mut s = Sampler::new(None);
        s.poll(0.5); // before start_measurement: nothing
        s.start_measurement();
        for t in [0.2, 0.99, 1.0, 1.4, 2.05, 2.5, 3.9] {
            // Real time must pass: the system's CPU times advance with the
            // clock tick (about 15.6 ms), and an empty interval is no sample.
            std::thread::sleep(std::time::Duration::from_millis(40));
            s.poll(t);
        }
        let load = s.finish();
        let times: Vec<f64> = load.samples.iter().map(|x| x.t_s).collect();
        assert_eq!(times, vec![1.0, 2.05, 3.9]);
    }
}
