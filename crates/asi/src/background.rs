// SPDX-License-Identifier: GPL-3.0-or-later
//! Load of every other process during a run, as plain numbers (see
//! `benchflight_model::background` for the report side and the verdict).
//!
//! Privacy by construction: no call in this module can return a process
//! name, window title, path or user name. Processes are enumerated with
//! `K32EnumProcesses`, which yields IDs only; the PDH GPU counters name
//! their instances `pid_<n>_luid_<hex>_<hex>_phys_<n>[_eng_<n>_engtype_<x>]`,
//! of which only the numbers are parsed and nothing is kept or logged. The
//! title's process (BenchFlight runs inside it) and the BenchFlight Runner
//! (its ID comes in `BENCHFLIGHT_RUNNER_PID`) are left out of every total.
//!
//! Sources: `GlobalMemoryStatusEx` (RAM), `K32GetProcessMemoryInfo` (the
//! excluded processes' working sets), `GetSystemTimes` / `GetProcessTimes`
//! (CPU), PDH `\GPU Process Memory(*)\Local Usage` and
//! `\GPU Engine(*)\Utilization Percentage` (English counter paths, so any
//! Windows language works). A source that is missing gives `null`, never a
//! guessed 0.
//!
//! Why `Local Usage` and not `Dedicated Usage`: measured on an RTX 4080
//! (16 GiB), one process reported 69 924 MiB of `Dedicated Usage` and the
//! sum over all processes was 74 550 MiB, while `Local Usage` summed to
//! 668 MiB and the adapter's own `\GPU Adapter Memory(*)\Dedicated Usage`
//! was 1 179 MiB. `Dedicated Usage` counts what a process committed for the
//! card, resident or not; `Local Usage` is what sits in the card's memory.

use std::time::Instant;

use benchflight_model::background::{BackgroundLoad, INTERVAL_S, Sample};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA,
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows_sys::Win32::System::ProcessStatus::{K32EnumProcesses, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, GetSystemTimes, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

const MIB: f64 = 1024.0 * 1024.0;
/// Environment variable through which the Runner names its process.
pub const RUNNER_PID_ENV: &str = "BENCHFLIGHT_RUNNER_PID";
const MEMORY_COUNTER: &str = r"\GPU Process Memory(*)\Local Usage";
const ENGINE_COUNTER: &str = r"\GPU Engine(*)\Utilization Percentage";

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
    Some(Instance { pid, luid: (low, high as i32), phys, eng })
}

/// VRAM in use (MiB, the card's local memory) by every process except
/// `excluded`, on `adapter` (every adapter when unknown).
pub fn vram_other_mib(items: &[(Instance, f64)], excluded: &[u32], adapter: Option<(u32, i32)>) -> f64 {
    items
        .iter()
        .filter(|(i, _)| !excluded.contains(&i.pid) && adapter.is_none_or(|a| a == i.luid))
        .map(|(_, bytes)| bytes.max(0.0))
        .sum::<f64>()
        / MIB
}

/// GPU load of every process except `excluded` on `adapter`: per engine the
/// sum of their utilization, then the busiest engine (Task Manager's way),
/// capped at 100.
pub fn gpu_other_pct(items: &[(Instance, f64)], excluded: &[u32], adapter: Option<(u32, i32)>) -> f64 {
    let mut engines: Vec<((u32, i32), u32, u32, f64)> = Vec::new();
    for (i, pct) in items {
        let Some(eng) = i.eng else { continue };
        if excluded.contains(&i.pid) || adapter.is_some_and(|a| a != i.luid) {
            continue;
        }
        match engines.iter_mut().find(|e| e.0 == i.luid && e.1 == i.phys && e.2 == eng) {
            Some(e) => e.3 += pct.max(0.0),
            None => engines.push((i.luid, i.phys, eng, pct.max(0.0))),
        }
    }
    engines.iter().map(|e| e.3).fold(0.0, f64::max).min(100.0)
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
/// `(other, game)`, where other = busy - game - runner.
pub fn cpu_split(
    sys0: (u64, u64, u64),
    sys1: (u64, u64, u64),
    game: u64,
    runner: u64,
) -> Option<(f64, f64)> {
    let idle = sys1.0.checked_sub(sys0.0)?;
    let total = sys1.1.checked_sub(sys0.1)? + sys1.2.checked_sub(sys0.2)?;
    if total == 0 {
        return None;
    }
    let busy = total.saturating_sub(idle) as f64;
    let pct = |x: f64| (x / total as f64 * 100.0).clamp(0.0, 100.0);
    Some((pct((busy - game as f64 - runner as f64).max(0.0)), pct(game as f64)))
}

/// A PDH query over the two GPU counters.
struct Pdh {
    query: isize,
    memory: Option<isize>,
    engine: Option<isize>,
}

impl Pdh {
    fn open() -> Result<Self, String> {
        let mut query = 0isize;
        // SAFETY: out pointer; closed in `drop`.
        let rc = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) };
        if rc != 0 {
            return Err(format!("PdhOpenQuery {rc:#x}"));
        }
        let add = |path: &str| {
            let mut c = 0isize;
            let p = wide(path);
            // SAFETY: our query, a NUL-terminated path, an out pointer.
            let rc = unsafe { PdhAddEnglishCounterW(query, p.as_ptr(), 0, &mut c) };
            if rc == 0 { Ok(c) } else { Err(format!("{path}: PDH {rc:#x}")) }
        };
        let (memory, engine) = (add(MEMORY_COUNTER), add(ENGINE_COUNTER));
        if memory.is_err() && engine.is_err() {
            // SAFETY: our query.
            unsafe { PdhCloseQuery(query) };
            return Err(memory.err().unwrap_or_default());
        }
        Ok(Self { query, memory: memory.ok(), engine: engine.ok() })
    }

    fn collect(&self) -> bool {
        // SAFETY: our query.
        unsafe { PdhCollectQueryData(self.query) == 0 }
    }

    /// Every instance of a counter as `(numbers of its name, value)`; the
    /// names themselves are dropped with the buffer.
    fn read(&self, counter: isize) -> Option<Vec<(Instance, f64)>> {
        let (mut size, mut count) = (0u32, 0u32);
        // SAFETY: size query with no buffer.
        let rc = unsafe {
            PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut())
        };
        if rc != PDH_MORE_DATA || size == 0 {
            return (rc == 0).then(Vec::new);
        }
        // 8-aligned buffer of `size` bytes: the items, then their names.
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let items = buf.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        // SAFETY: a buffer of the size PDH asked for.
        let rc = unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, items) };
        if rc != 0 {
            return None;
        }
        let mut out = Vec::with_capacity(count as usize);
        for k in 0..count as usize {
            // SAFETY: PDH filled `count` items; each name is a NUL-terminated
            // string inside `buf`.
            let (name, status, value) = unsafe {
                let it = &*items.add(k);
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
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// The BenchFlight Runner's process, if it named itself.
struct Runner {
    pid: u32,
    handle: HANDLE,
}

impl Runner {
    fn from_env(own_pid: u32) -> Option<Self> {
        let pid: u32 = std::env::var(RUNNER_PID_ENV).ok()?.trim().parse().ok()?;
        if pid == 0 || pid == own_pid {
            return None;
        }
        // SAFETY: plain call; the handle is closed in `drop`.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid) };
        (!handle.is_null()).then_some(Self { pid, handle })
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        // SAFETY: our handle, closed once.
        unsafe { CloseHandle(self.handle) };
    }
}

/// One reference point for the rates.
#[derive(Clone, Copy)]
struct Mark {
    sys: (u64, u64, u64),
    game: u64,
    runner: u64,
}

/// Samples the other processes' load for one run.
pub struct Sampler {
    own_pid: u32,
    runner: Option<Runner>,
    pdh: Option<Pdh>,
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
        let (pdh, vram_status, gpu_status) = match Pdh::open() {
            Ok(p) => {
                let st = |c: Option<isize>, path: &str| {
                    if c.is_some() { "ok".to_owned() } else { format!("unavailable: PDH counter {path} missing") }
                };
                let (m, e) = (st(p.memory, MEMORY_COUNTER), st(p.engine, ENGINE_COUNTER));
                (Some(p), m, e)
            }
            Err(e) => (None, format!("unavailable: {e}"), format!("unavailable: {e}")),
        };
        let load = BackgroundLoad {
            ram_total_mib: ram_mib().map_or(0.0, |r| r.0),
            vram_total_mib: adapter.map(|a| a.1),
            vram_status,
            gpu_status,
            ..BackgroundLoad::default()
        };
        Self {
            own_pid,
            runner: Runner::from_env(own_pid),
            pdh,
            adapter: adapter.map(|a| a.0),
            mark: None,
            next_t: f64::INFINITY,
            load,
        }
    }

    fn excluded(&self) -> Vec<u32> {
        let mut v = vec![self.own_pid];
        v.extend(self.runner.as_ref().map(|r| r.pid));
        v
    }

    fn take_mark(&mut self) -> Option<Mark> {
        // SAFETY: the pseudo handle of this process.
        let game = process_time(unsafe { GetCurrentProcess() })?;
        let runner = self.runner.as_ref().and_then(|r| process_time(r.handle)).unwrap_or(0);
        Some(Mark { sys: system_times()?, game, runner })
    }

    /// Starts a rate interval (CPU times, PDH engine rates).
    pub fn prime(&mut self) {
        if let Some(p) = &self.pdh {
            p.collect();
        }
        self.mark = self.take_mark();
    }

    /// One sample over the interval since `prime` or the last sample.
    pub fn sample(&mut self, t_s: f64) -> Option<Sample> {
        let started = Instant::now();
        let prev = self.mark?;
        let now = self.take_mark()?;
        self.mark = Some(now);
        let (cpu_other, cpu_game) = cpu_split(
            prev.sys,
            now.sys,
            now.game.saturating_sub(prev.game),
            now.runner.saturating_sub(prev.runner),
        )?;
        let excluded = self.excluded();
        let (ram_total, ram_avail) = ram_mib()?;
        // SAFETY: the pseudo handle of this process.
        let game_ws = working_set_mib(unsafe { GetCurrentProcess() }).unwrap_or(0.0);
        let runner_ws = self.runner.as_ref().and_then(|r| working_set_mib(r.handle)).unwrap_or(0.0);
        let (mut vram, mut gpu) = (None, None);
        if let Some(p) = &self.pdh
            && p.collect()
        {
            vram = p.memory.and_then(|c| p.read(c)).map(|v| vram_other_mib(&v, &excluded, self.adapter));
            gpu = p.engine.and_then(|c| p.read(c)).map(|v| gpu_other_pct(&v, &excluded, self.adapter));
        }
        let s = Sample {
            t_s,
            process_count: process_count(&excluded)?,
            ram_other_mib: (ram_total - ram_avail - game_ws - runner_ws).max(0.0),
            ram_game_mib: game_ws,
            ram_available_mib: ram_avail,
            cpu_other_pct: cpu_other,
            cpu_game_pct: cpu_game,
            vram_other_mib: vram,
            gpu_other_pct: gpu,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_names_give_numbers_only() {
        let m = parse_instance("pid_1234_luid_0x00000000_0x0000C3C1_phys_0").unwrap();
        assert_eq!(m, Instance { pid: 1234, luid: (0xC3C1, 0), phys: 0, eng: None });
        let e = parse_instance("pid_88_luid_0x00000001_0x0000D1F6_phys_0_eng_3_engtype_VideoDecode").unwrap();
        assert_eq!(e, Instance { pid: 88, luid: (0xD1F6, 1), phys: 0, eng: Some(3) });
        for bad in ["", "pid_x_luid_0x0_0x0_phys_0", "luid_0x0_0x0", "pid_1_luid_0x0_0x0_phys_0_foo_1", "_Total"] {
            assert_eq!(parse_instance(bad), None, "{bad}");
        }
    }

    #[test]
    fn totals_leave_out_the_excluded_processes_and_other_adapters() {
        let gpu = (0xC3C1u32, 0i32);
        let igpu = (0xD1F6u32, 0i32);
        let i = |pid, luid, eng| Instance { pid, luid, phys: 0, eng };
        let mem = vec![
            (i(10, gpu, None), 512.0 * MIB),  // the title
            (i(20, gpu, None), 256.0 * MIB),  // a browser, say
            (i(30, gpu, None), 128.0 * MIB),  // the runner
            (i(40, igpu, None), 999.0 * MIB), // on the other adapter
        ];
        assert_eq!(vram_other_mib(&mem, &[10, 30], Some(gpu)), 256.0);
        assert_eq!(vram_other_mib(&mem, &[10, 30], None), 256.0 + 999.0);
        let eng = vec![
            (i(10, gpu, Some(0)), 90.0),
            (i(20, gpu, Some(0)), 3.0),
            (i(21, gpu, Some(0)), 2.5),
            (i(20, gpu, Some(4)), 7.0), // video decode engine: busiest of the others
            (i(40, igpu, Some(0)), 50.0),
        ];
        assert_eq!(gpu_other_pct(&eng, &[10], Some(gpu)), 7.0);
        assert_eq!(gpu_other_pct(&eng, &[10, 20], Some(gpu)), 2.5);
        assert_eq!(gpu_other_pct(&[], &[10], Some(gpu)), 0.0);
    }

    #[test]
    fn cpu_split_is_a_share_of_all_processors() {
        // 4 s of processor time over the interval (e.g. 4 cores x 1 s),
        // 1 s idle -> 75 % busy; the title used 2 s (50 %), the runner 0.2 s.
        let s0 = (0, 0, 0);
        let s1 = (10_000_000, 25_000_000, 15_000_000); // idle, kernel (incl. idle), user
        let (other, game) = cpu_split(s0, s1, 20_000_000, 2_000_000).unwrap();
        assert!((game - 50.0).abs() < 1e-9 && (other - 20.0).abs() < 1e-9, "{other} {game}");
        assert_eq!(cpu_split(s0, s0, 0, 0), None);
        // Never negative when the processes' clocks run ahead of the system's.
        assert_eq!(cpu_split(s0, s1, 40_000_000, 0).unwrap().0, 0.0);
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
            "processes {} | RAM total {total:.0} avail {avail:.0} other {:.0} game {:.1} MiB | CPU other {:.2} % game {:.2} % | VRAM other {:?} MiB ({}) | GPU other {:?} % ({}) | cost {:.2} ms",
            sample.process_count,
            sample.ram_other_mib,
            sample.ram_game_mib,
            sample.cpu_other_pct,
            sample.cpu_game_pct,
            sample.vram_other_mib,
            s.load.vram_status,
            sample.gpu_other_pct,
            s.load.gpu_status,
            s.load.cost_ms[0]
        );
        assert!(sample.process_count > 10);
        assert!(sample.ram_other_mib > 0.0 && sample.ram_other_mib < total);
        assert!(sample.ram_game_mib > 0.0);
        assert!((0.0..=100.0).contains(&sample.cpu_other_pct) && sample.cpu_game_pct > 0.0);
        // The test itself spun one processor for the whole interval.
        assert!(sample.cpu_game_pct >= 100.0 / crate::sysinfo::logical_cores() as f64 * 0.5);
        if s.load.vram_status == "ok" {
            assert!(sample.vram_other_mib.is_some());
        }
        let load = s.finish();
        assert_eq!(load.ram_total_mib.round(), total.round());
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

