// SPDX-License-Identifier: GPL-3.0-or-later
//! The worker thread: everything that may block or touch files.
//!
//! Setup: log, INI + environment, route, system info, integrity hashes,
//! patient image search, build verification, hooks. Then either the
//! interactive loop (hotkey starts a series, again cancels) or the harness
//! (`auto_start` / `BENCHFLIGHT_AUTO=1`: wait for a live world, fly the
//! series, optionally exit with a status code).
//!
//! Every run is written as `prewarm.*` / `run_NN.*` (CSV first, parsed back,
//! then JSON + TXT computed from exactly those rows), a series ends with
//! `series_summary.json/.txt` and `report.html` (every run read back from
//! disk and checked by the verifier first). Files are written atomically
//! (temp + rename).

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use benchflight_model::background::BackgroundLoad;
use benchflight_model::config::{Config, RunKind, SHIPPED_INI};
use benchflight_model::framegen::FrameGenCheck;
use benchflight_model::report::{
    BuildInfo, Integrity, RouteInfo, RunReport, SystemInfo, Telemetry, finish_run, series_folder_name, sha256_hex,
    utc_iso8601, validate_run,
};
use benchflight_model::route::{ArcSpline, FlightRoute, MAX_ROUTE_BYTES, SHIPPED_ROUTES};
use benchflight_model::settings::{PrewarmRef, Preset, SettingsRecord, Snapshot, snapshot_problems};
use benchflight_model::{MOD_VERSION, html, series};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::background as bg;
use crate::engine::{Engine, Phase, Plan, RunResult};
use crate::envlock::EnvTarget;
use crate::image::{self, BuildCheck, Process};
use crate::presents::{PresentTrace, TraceError};
use crate::runtime::{self, Runtime};
use crate::settings::Reader;
use crate::sysinfo::{self, Dxgi};
use crate::telemetry::Sampler;
use crate::title;
use crate::{error, info, log, warn};

/// Set when the module is unloaded; every wait loop checks it.
pub static STOP: AtomicBool = AtomicBool::new(false);

/// Exit codes of the harness (`exit_after_run`).
pub const EXIT_OK: u32 = 0;
pub const EXIT_INVALID_RUN: u32 = 2;
pub const EXIT_SETUP_FAILED: u32 = 3;

/// No engine frame for this long ends an active run (watchdog).
const STALL_S: f64 = 15.0;
/// A run waits this long for a live world before it is skipped.
const WORLD_WAIT_S: f64 = 120.0;
const POLL: Duration = Duration::from_millis(20);
/// The background baseline: this long before every run.
const BASELINE: Duration = Duration::from_secs(1);
/// Longest wait for the ETW session to deliver the measured window.
const PRESENT_COUNT_WAIT: Duration = Duration::from_secs(3);

/// Lowers the calling thread below the title's threads (samplers, ETW
/// consumer): they must never compete with the frames being measured.
pub fn below_normal_priority() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    // SAFETY: the pseudo handle of the calling thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

/// Where the mod lives and writes.
#[derive(Clone, Debug)]
pub struct Paths {
    pub module: PathBuf,
    pub root: PathBuf,
    pub ini: PathBuf,
    pub log: PathBuf,
    pub host_exe: PathBuf,
}

fn module_file_name(h: windows_sys::Win32::Foundation::HMODULE) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    let mut cap = 512usize;
    loop {
        let mut buf = vec![0u16; cap];
        // SAFETY: buffer of `cap` UTF-16 units.
        let n = unsafe { GetModuleFileNameW(h, buf.as_mut_ptr(), cap as u32) } as usize;
        if n < cap || cap >= 32_768 {
            buf.truncate(n);
            return PathBuf::from(std::ffi::OsString::from_wide(&buf));
        }
        cap *= 2;
    }
}

impl Paths {
    /// Paths of the module containing this code (the `.asi`) and of the
    /// process executable. Long and Unicode paths are handled natively.
    pub fn detect() -> Self {
        use windows_sys::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
        };
        static ANCHOR: u8 = 0;
        let mut h = std::ptr::null_mut();
        // SAFETY: address inside this module; no reference is added.
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                (&raw const ANCHOR).cast(),
                &mut h,
            )
        };
        let module = module_file_name(h);
        let host_exe = module_file_name(std::ptr::null_mut());
        Self::for_module(module, host_exe)
    }

    pub fn for_module(module: PathBuf, host_exe: PathBuf) -> Self {
        let root = module.parent().map(Path::to_path_buf).unwrap_or_default();
        let stem = module.file_stem().map_or_else(|| "BenchFlight".into(), |s| s.to_os_string());
        let mut ini_name = stem;
        ini_name.push(".ini");
        Self {
            ini: root.join(ini_name),
            log: root.join("BenchFlight").join("BenchFlight.log"),
            module,
            root,
            host_exe,
        }
    }
}

/// `BenchFlight.ini` (missing file: shipped defaults + a warning).
pub fn load_config(ini: &Path, warnings: &mut Vec<String>) -> Config {
    match std::fs::read(ini) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            Config::parse(&text, warnings)
        }
        Err(_) => {
            warnings.push(format!("{} not found: using the built-in defaults", ini.display()));
            Config::parse(SHIPPED_INI, warnings)
        }
    }
}

/// A parsed route with the exact bytes it came from.
#[derive(Clone, Debug)]
pub struct LoadedRoute {
    pub route: FlightRoute,
    pub spline: ArcSpline,
    pub bytes: Vec<u8>,
    pub file_name: String,
    pub sha256: String,
    pub note: Option<String>,
}

pub fn load_route(root: &Path, config: &Config) -> Result<LoadedRoute, String> {
    let path = config.resolve(root, &config.route);
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("route path has no file name: {}", path.display()))?;
    let (bytes, note) = match std::fs::metadata(&path) {
        Ok(m) if m.len() > MAX_ROUTE_BYTES => {
            return Err(format!("route file {} is larger than {MAX_ROUTE_BYTES} bytes", path.display()));
        }
        Ok(_) => (
            std::fs::read(&path).map_err(|e| format!("cannot read route {}: {e}", path.display()))?,
            None,
        ),
        Err(_) => match SHIPPED_ROUTES.iter().find(|(n, _)| n.eq_ignore_ascii_case(&file_name)) {
            // A shipped route missing on disk: the identical built-in copy.
            // The note goes into every report: the file name, not the path.
            Some((_, text)) => (
                text.as_bytes().to_vec(),
                Some(format!("route file {file_name} not found on disk: flew the identical built-in copy")),
            ),
            None => return Err(format!("route file not found: {}", path.display())),
        },
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| format!("route {file_name} is not UTF-8"))?;
    let route = FlightRoute::parse(text).map_err(|e| format!("route {file_name}: {e}"))?;
    let spline = ArcSpline::build(&route.waypoints).map_err(|e| format!("route {file_name}: {e}"))?;
    Ok(LoadedRoute {
        sha256: sha256_hex(&bytes),
        route,
        spline,
        bytes,
        file_name,
        note,
    })
}

/// Time, weather and DoF after INI overrides.
pub fn effective_env(config: &Config, route: &FlightRoute) -> EnvTarget {
    EnvTarget {
        time: config.time_of_day.resolve(route.time_of_day),
        weather: config.weather.resolve(route.weather.clone()),
        disable_dof: config.disable_dof.resolve(Some(route.disable_dof)).unwrap_or(false),
    }
}

/// SHA-256 of a file, streamed (the host executable can be large).
pub fn file_sha256(path: &Path) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes `<path>.tmp`, flushes it to the disk, then renames it over
/// `path`: a reader sees the old file or the complete new one, also after
/// a power loss. A failed write leaves no `.tmp` file behind.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let written = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    let result = written.and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub fn now_utc() -> String {
    utc_iso8601(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

/// Immutable per-session data.
pub struct Context {
    pub config: Config,
    pub paths: Paths,
    pub route: LoadedRoute,
    pub env: EnvTarget,
    pub build: BuildInfo,
    pub system: SystemInfo,
    pub mod_sha256: String,
    pub port_sha256: String,
    pub notes: Vec<String>,
    /// One DXGI factory for the whole session (adapter choice for the
    /// telemetry and the background sampler of every run).
    pub dxgi: Option<Dxgi>,
    /// The settings reader, or why the build check left it off.
    pub settings: Result<Reader, String>,
}

/// What a run measured besides its frames.
#[derive(Clone, Debug, Default)]
pub struct Extras {
    pub telemetry: Telemetry,
    pub background: Option<BackgroundLoad>,
    pub frame_generation: FrameGenCheck,
    /// The title's settings at the start and the end of the measurement,
    /// and the prewarm run this run follows.
    pub settings: SettingsRecord,
}

impl Context {
    pub fn plan(&self, kind: RunKind) -> Plan {
        let route = self.route.route.clone();
        Plan {
            kind,
            max_frames: Plan::frame_capacity(&route, self.config.max_streaming_pause_ms),
            route,
            spline: self.route.spline.clone(),
            env: self.env.clone(),
            strict_sys_pause: self.config.strict_sys_pause,
            max_streaming_pause_ms: self.config.max_streaming_pause_ms,
        }
    }

    fn route_info(&self, weather_applied: bool) -> RouteInfo {
        let r = &self.route.route;
        let len = self.route.spline.total_len();
        RouteInfo {
            name: r.name.clone(),
            file: self.route.file_name.clone(),
            sha256: self.route.sha256.clone(),
            mode: if r.player_flight { "player_flight" } else { "camera" }.to_owned(),
            warmup_s: r.warmup_s,
            duration_s: r.duration_s,
            speed_kmh: r.speed_mps(len) * 3.6,
            length_m: len,
            waypoints: r.waypoints.len(),
            time_of_day: self.env.time,
            weather: self.env.weather.clone().filter(|_| weather_applied),
            disable_dof: self.env.disable_dof,
        }
    }

    /// The run document of one finished run, before its frames are added
    /// (see [`finish_run`]).
    pub fn report(&self, result: &RunResult, extras: Extras, series_id: &str, started_utc: &str) -> RunReport {
        let restore = result.restore.unwrap_or_default();
        let mut notes = self.notes.clone();
        notes.extend(result.notes.iter().cloned());
        RunReport {
            run_index: result.kind.index(),
            is_warmup_run: result.kind == RunKind::Prewarm,
            runs_planned: self.config.measured_runs,
            series_id: series_id.to_owned(),
            started_utc: started_utc.to_owned(),
            label: self.config.label.clone(),
            route: self.route_info(result.weather_applied),
            build: self.build.clone(),
            system: self.system.clone(),
            valid: result.valid(),
            invalid_reason: result.invalid_reason.clone(),
            warmup: result.warmup,
            route_time_s: result.route_time_s,
            duplicate_commits: result.duplicate_commits,
            restore_error_m: restore.error_m,
            player_restored: restore.player,
            environment_restored: restore.environment,
            telemetry: extras.telemetry,
            frame_generation: extras.frame_generation,
            background: extras.background,
            settings: extras.settings,
            notes,
            integrity: Integrity {
                mod_sha256: self.mod_sha256.clone(),
                port_binary_sha256: self.port_sha256.clone(),
                route_sha256: self.route.sha256.clone(),
                csv_sha256: String::new(),
            },
            ..RunReport::default()
        }
    }

    /// Writes `<stem>.csv/.json/.txt` (CSV first: the JSON and the TXT are
    /// computed from exactly its rows); returns `(json file name, document)`.
    pub fn write_run(
        &self,
        dir: &Path,
        result: &RunResult,
        extras: Extras,
        series_id: &str,
        started_utc: &str,
    ) -> Result<(String, Value), String> {
        let stem = result.kind.stem();
        let mut report = self.report(result, extras, series_id, started_utc);
        let (csv, mut doc) = finish_run(&mut report, &result.frames, &self.config)?;
        let io = |e: std::io::Error| format!("cannot write {stem} files in {}: {e}", dir.display());
        write_atomic(&dir.join(format!("{stem}.csv")), csv.as_bytes()).map_err(io)?;
        if let Err(problems) = validate_run(&doc) {
            // Notes are outside the report hash: the document stays verifiable.
            let n = format!("schema self-check failed: {}", problems.join("; "));
            error!("{n}");
            report.notes.push(n.clone());
            if let Some(a) = doc.get_mut("notes").and_then(Value::as_array_mut) {
                a.push(Value::String(n));
            }
        }
        let json = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
        write_atomic(&dir.join(format!("{stem}.json")), json.as_bytes()).map_err(io)?;
        write_atomic(&dir.join(format!("{stem}.txt")), report.to_txt(&self.config).as_bytes()).map_err(io)?;
        Ok((format!("{stem}.json"), doc))
    }
}

/// `series_summary.json/.txt` over the run documents of this series.
pub fn write_series(dir: &Path, docs: &[(String, Value)], planned: u32, notes: Vec<String>) -> Result<Value, String> {
    let sum = series::series_summary(docs, planned, notes);
    let json = serde_json::to_string_pretty(&sum).map_err(|e| e.to_string())?;
    let io = |e: std::io::Error| format!("cannot write the series summary: {e}");
    write_atomic(&dir.join("series_summary.json"), json.as_bytes()).map_err(io)?;
    write_atomic(&dir.join("series_summary.txt"), series::series_txt(&sum).as_bytes()).map_err(io)?;
    Ok(sum)
}

/// `report.html` over the runs of this series. Every run is read back from
/// disk (JSON, CSV, the route file of the folder) and checked by the
/// verifier, so the report shows exactly the files a reader receives;
/// returns how many runs pass.
pub fn write_report(dir: &Path, docs: &[(String, Value)], group: &str, route_file: &str) -> Result<usize, String> {
    let route = std::fs::read(dir.join(route_file)).ok();
    let mut runs = Vec::with_capacity(docs.len());
    for (file, _) in docs {
        let json = std::fs::read_to_string(dir.join(file)).map_err(|e| format!("cannot read {file}: {e}"))?;
        let csv = std::fs::read(dir.join(file).with_extension("csv")).ok();
        let files = html::RunFiles {
            file,
            json: &json,
            csv: csv.as_deref(),
            route: route.as_deref(),
        };
        runs.push(html::report_run(group, &files)?);
    }
    let page = html::render(&runs, &now_utc())?;
    write_atomic(&dir.join("report.html"), page.as_bytes()).map_err(|e| format!("cannot write report.html: {e}"))?;
    Ok(runs.iter().filter(|r| r.verified == Some(true)).count())
}

// ---------------------------------------------------------------------------
// Live part (game process only).

fn sleep(d: Duration) {
    std::thread::sleep(d);
}

fn beep(on: bool, pattern: &[(u32, u32)]) {
    if on {
        for &(f, ms) in pattern {
            // SAFETY: plain kernel32 call on the worker thread.
            unsafe { windows_sys::Win32::System::Diagnostics::Debug::Beep(f, ms) };
        }
    }
}

const BEEP_START: &[(u32, u32)] = &[(880, 90)];
const BEEP_OK: &[(u32, u32)] = &[(1320, 70), (1760, 90)];
const BEEP_FAIL: &[(u32, u32)] = &[(330, 250), (220, 350)];

/// Edge-triggered hotkey, only while the title window has the focus.
struct Hotkey {
    vk: u16,
    down: bool,
}

impl Hotkey {
    fn pressed(&mut self) -> bool {
        use windows_sys::Win32::System::Threading::GetCurrentProcessId;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        // SAFETY: plain user32 queries.
        let now = unsafe {
            let mut pid = 0u32;
            let fg = GetForegroundWindow();
            GetWindowThreadProcessId(fg, &mut pid);
            pid == GetCurrentProcessId() && (GetAsyncKeyState(i32::from(self.vk)) as u16 & 0x8000) != 0
        };
        let edge = now && !self.down;
        self.down = now;
        edge
    }
}

fn exit_process(code: u32) -> ! {
    info!("exiting the process with code {code}");
    log::flush();
    // Files are complete and flushed: a hard exit avoids shutdown deadlocks
    // in title threads that are still running.
    // SAFETY: terminates our own process.
    unsafe {
        windows_sys::Win32::System::Threading::TerminateProcess(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            code,
        )
    };
    loop {
        sleep(Duration::from_secs(1));
    }
}

/// Entry of the worker thread.
pub fn run() {
    log::install_panic_hook();
    let paths = Paths::detect();
    let log_ok = log::open(&paths.log).is_ok();
    info!(
        "BenchFlight {MOD_VERSION} (GPL-3.0-or-later) loaded from {} into {}",
        paths.module.display(),
        paths.host_exe.display()
    );
    let mut warnings = Vec::new();
    let mut config = load_config(&paths.ini, &mut warnings);
    config.apply_env(|k| std::env::var(k).ok(), &mut warnings);
    for w in &warnings {
        warn!("{w}");
    }
    if !log_ok {
        // Nothing else can report this: try the system temp folder.
        let _ = log::open(&std::env::temp_dir().join("BenchFlight.log"));
        warn!("cannot write {}: logging to the temp folder", paths.log.display());
    }
    log::flush();
    // Only a harness run ends the process: an interactive session with a
    // leftover `exit_after_run` keeps playing when BenchFlight cannot start.
    let exit_on_fail = config.auto_start && config.exit_after_run;
    match setup(paths, config, warnings) {
        Ok((ctx, rt)) => main_loop(&ctx, rt),
        Err(e) => {
            error!("setup failed: {e}");
            error!("BenchFlight is inactive for this session; it does not change the title");
            log::flush();
            if exit_on_fail {
                exit_process(EXIT_SETUP_FAILED);
            }
        }
    }
    log::flush();
}

fn setup(paths: Paths, config: Config, warnings: Vec<String>) -> Result<(Context, &'static Runtime), String> {
    let mut notes: Vec<String> = warnings.iter().map(|w| format!("config: {w}")).collect();
    let route = load_route(&paths.root, &config)?;
    if let Some(n) = &route.note {
        warn!("{n}");
        notes.push(n.clone());
    }
    for d in &route.route.ignored {
        info!("route directive ignored (Legend-only): {d}");
    }
    let env = effective_env(&config, &route.route);
    info!(
        "route {} ({}, {:.0} m, {:.1} km/h, {} s, warm-up {} s), time {:?}, weather {:?}, dof off {}",
        route.route.name,
        route.file_name,
        route.spline.total_len(),
        route.route.speed_mps(route.spline.total_len()) * 3.6,
        route.route.duration_s,
        route.route.warmup_s,
        env.time,
        env.weather,
        env.disable_dof
    );
    let dxgi = Dxgi::open();
    let host_name = paths
        .host_exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let system = sysinfo::collect(dxgi.as_ref(), &host_name);
    info!(
        "system: {} {} | {} ({} threads) | {} MB | {}",
        system.os,
        system.os_build,
        system.cpu,
        system.logical_cores,
        system.ram_mb,
        system
            .gpus
            .iter()
            .map(|g| format!("{} driver {}", g.name, g.driver_version))
            .collect::<Vec<_>>()
            .join("; ")
    );
    let mod_sha256 = file_sha256(&paths.module).unwrap_or_default();
    let port_sha256 = file_sha256(&paths.host_exe).unwrap_or_default();
    info!("sha256: mod {mod_sha256}, host {port_sha256}");
    log::flush();

    let module_handle = || {
        // SAFETY: plain query; may legitimately return NULL.
        let h = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) };
        (!h.is_null()).then_some(h as usize)
    };
    let started = Instant::now();
    let img = image::wait_for_image(
        &Process,
        module_handle,
        config.image_wait_s,
        || STOP.load(Ordering::Relaxed),
        || started.elapsed().as_secs_f64(),
        |d| {
            log::flush();
            sleep(d);
        },
        |s| info!("{s}"),
    )?;
    let check: BuildCheck = image::verify_build(&Process, img);
    info!(
        "title image at {:#x} (found via {}), build {} verification: {}",
        img.base,
        img.source.name(),
        title::BUILD_NAME,
        if check.verified() { "passed" } else { "FAILED" }
    );
    if !check.verified() {
        return Err(format!("build check failed: {}", check.problems().join("; ")));
    }
    let settings = Reader::new(&check);
    match &settings {
        Ok(_) => info!("settings reader on: all {} settings sites match", title::settings::SITES.len()),
        Err(e) => warn!("{e}: every run records its settings as unavailable"),
    }
    if !crate::module_pinned() {
        return Err("BenchFlight.asi could not be pinned in memory, so no hook is installed (an unload would leave the title jumping into freed code)".into());
    }
    // SAFETY: the image and every site were verified just above.
    let title_access = unsafe { crate::game::Title::new(img.base) };
    let rt = runtime::init(title_access)?;
    for (site, cb) in [
        (title::SCR_THREAD_UPDATE_ALL, runtime::on_script_tick as crate::hook::Callback),
        (title::COMMIT_RENDERED_FRAME, runtime::on_commit_frame as crate::hook::Callback),
    ] {
        // SAFETY: verified entry of the verified image; callbacks are static
        // functions of this pinned module.
        let h = unsafe { crate::hook::install(img.base + site.rva, site.bytes, cb) }.map_err(|e| {
            // A hook installed before stays in place (the detour cannot be
            // removed safely) but its callback returns at once from now on.
            rt.disabled.store(true, Ordering::SeqCst);
            format!("cannot hook {}: {e} (any hook installed before is inert)", site.name)
        })?;
        info!(
            "hooked {} at {:#x} (thunk {:#x}, {} bytes, unwind data {})",
            site.name,
            h.target,
            h.thunk,
            h.stolen,
            if h.unwind_registered { "registered" } else { "NOT registered" }
        );
    }
    let build = BuildInfo {
        title_build: title::BUILD_NAME.to_owned(),
        verified: true,
        image_base: img.base as u64,
        base_source: img.source.name().to_owned(),
        pe_timestamp: img.pe.map(|p| p.timestamp),
        sites: check.site_list(),
    };
    let ctx = Context {
        config,
        paths,
        route,
        env,
        build,
        system,
        mod_sha256,
        port_sha256,
        notes,
        dxgi,
        settings,
    };
    Ok((ctx, rt))
}

fn main_loop(ctx: &Context, rt: &'static Runtime) {
    let c = &ctx.config;
    let mut hotkey = Hotkey {
        vk: c.hotkey_vk,
        down: false,
    };
    if c.auto_start {
        info!(
            "harness mode: waiting for a live world, then {} s settle time",
            c.auto_start_delay_s
        );
        let mut live_since: Option<Instant> = None;
        loop {
            if STOP.load(Ordering::Relaxed) {
                return;
            }
            log::flush();
            if rt.title.live().world_live() {
                let since = *live_since.get_or_insert_with(Instant::now);
                if since.elapsed().as_secs_f64() >= c.auto_start_delay_s {
                    break;
                }
            } else {
                live_since = None;
            }
            sleep(Duration::from_millis(100));
        }
        let ok = run_series(ctx, rt, &mut hotkey);
        if c.exit_after_run {
            exit_process(if ok { EXIT_OK } else { EXIT_INVALID_RUN });
        }
    } else {
        info!("ready: press {} in game to start a series, again to cancel", c.hotkey_name);
    }
    loop {
        if STOP.load(Ordering::Relaxed) {
            return;
        }
        log::flush();
        if hotkey.pressed() {
            if let Some(why) = runtime_fault(rt) {
                warn!("{} ignored: {why}; restart the game to benchmark again", c.hotkey_name);
                beep(c.beep, BEEP_FAIL);
            } else if rt.title.live().world_live() {
                run_series(ctx, rt, &mut hotkey);
            } else {
                warn!("{} ignored: the world is not live (menu, pause or loading)", c.hotkey_name);
                beep(c.beep, BEEP_FAIL);
            }
        }
        sleep(Duration::from_millis(50));
    }
}

/// Why no new run may start in this session (a hook was disabled after an
/// internal error), `None` if the hooks work.
pub(crate) fn runtime_fault(rt: &Runtime) -> Option<&'static str> {
    if rt.frame_faulted.load(Ordering::Relaxed) {
        Some("the camera hook was disabled after an internal error (see the PANIC line in the log)")
    } else if rt.script_faulted.load(Ordering::Relaxed) {
        Some("the script hook was disabled after an internal error (see the PANIC line in the log)")
    } else {
        None
    }
}

/// Skip reasons after which the rest of a series cannot succeed.
const FATAL_SKIPS: [&str; 2] = ["internal_error", "previous_run_not_restored"];

/// A finished run with everything measured beside it.
struct Flight {
    result: RunResult,
    extras: Extras,
}

/// What `fly` gives back: a finished run (boxed: it carries the frame
/// buffer) or the reason it never started.
enum Flown {
    Result(Box<Flight>),
    Skipped(String),
}

/// Flies the run plan; `true` if every measured run is valid.
fn run_series(ctx: &Context, rt: &'static Runtime, hotkey: &mut Hotkey) -> bool {
    let c = &ctx.config;
    let started = now_utc();
    let series_id = series_folder_name(&started, &ctx.route.route.name, &c.label);
    let dir = c.series_dir.clone().unwrap_or_else(|| {
        c.resolve(&ctx.paths.root, &c.output_dir).join(&series_id)
    });
    if let Err(e) = std::fs::create_dir_all(&dir) {
        error!("cannot create {}: {e}", dir.display());
        beep(c.beep, BEEP_FAIL);
        return false;
    }
    let _ = write_atomic(&dir.join(&ctx.route.file_name), &ctx.route.bytes);
    let plan = c.run_plan();
    info!(
        "series {series_id}: {} run(s) ({} prewarm + {} measured) into {}",
        plan.len(),
        c.warmup_runs_effective(),
        c.measured_runs,
        dir.display()
    );
    // The prewarm run the measured runs follow: this session's, or in the
    // runner's fresh-process mode the prewarm.json already in the folder.
    let mut prewarm = if plan.contains(&RunKind::Prewarm) { None } else { folder_prewarm(ctx, &dir) };
    let mut docs: Vec<(String, Value)> = Vec::new();
    let mut all_valid = true;
    let mut cancelled = false;
    // Set by any press of the hotkey during the series, whatever phase the
    // engine is in: the series stops after the run in flight.
    let mut cancel = false;
    for (i, kind) in plan.iter().copied().enumerate() {
        if i > 0 && !pause_between(c.between_runs_pause_s, hotkey) {
            info!("series cancelled during the pause");
            cancelled = true;
            break;
        }
        let run_started = now_utc();
        let flown = fly(ctx, rt, kind, hotkey, &mut cancel);
        let flight = match flown {
            Flown::Result(flight) => *flight,
            Flown::Skipped(reason) => {
                warn!("{}: skipped ({reason})", kind.stem());
                Flight {
                    result: skipped_result(kind, &reason),
                    extras: Extras {
                        frame_generation: FrameGenCheck::unavailable("run not flown"),
                        settings: SettingsRecord::unavailable("run not flown"),
                        ..Extras::default()
                    },
                }
            }
        };
        let result = &flight.result;
        let reason = result.invalid_reason.clone();
        let user_abort = reason.as_deref() == Some("user_abort");
        let fatal = reason.as_deref().is_some_and(|r| FATAL_SKIPS.contains(&r));
        if kind != RunKind::Prewarm {
            all_valid &= result.valid();
        }
        let mut extras = flight.extras;
        if kind != RunKind::Prewarm {
            extras.settings.prewarm = prewarm.clone();
        }
        match ctx.write_run(&dir, result, extras, &series_id, &run_started) {
            Ok((file, doc)) => {
                if kind == RunKind::Prewarm {
                    prewarm = prewarm_ref(ctx, &file, &doc, PrewarmRef::THIS_SESSION);
                }
                info!(
                    "{}: {} | frames {} | avg {} fps | {} | background {} | settings {} | written {file}",
                    kind.stem(),
                    if result.valid() { "VALID".to_owned() } else { format!("INVALID ({})", reason.as_deref().unwrap_or("?")) },
                    result.frames.len(),
                    doc["avg_fps"].as_f64().map_or("-".into(), |v| format!("{v:.1}")),
                    doc.get("frame_generation").and_then(FrameGenCheck::from_json).map_or("FG:?".into(), |f| f.describe()),
                    doc.get("background")
                        .filter(|b| !b.is_null())
                        .map_or("n/a".into(), benchflight_model::background::verdict_from_json),
                    benchflight_model::settings::seal_of(&doc).unwrap_or("n/a"),
                );
                docs.push((file, doc));
            }
            Err(e) => {
                error!("{e}");
                all_valid = false;
            }
        }
        log::flush();
        // A press while the files were written counts too.
        cancel |= hotkey.pressed();
        if user_abort || cancel {
            cancelled = true;
            break;
        }
        if fatal {
            error!("series aborted: {} cannot succeed after {}", kind.stem(), reason.as_deref().unwrap_or("?"));
            cancelled = true;
            break;
        }
    }
    if c.series_dir.is_none() && !docs.is_empty() {
        let mut notes = Vec::new();
        if cancelled {
            notes.push("series cancelled before all planned runs were flown".to_owned());
        }
        match write_series(&dir, &docs, c.measured_runs, notes) {
            Ok(sum) => info!("series summary written: {}", series::series_txt(&sum).lines().next().unwrap_or("")),
            Err(e) => error!("{e}"),
        }
        let group = if c.label.is_empty() { series_id.as_str() } else { c.label.as_str() };
        match write_report(&dir, &docs, group, &ctx.route.file_name) {
            Ok(n) => info!("report.html written: {n} of {} run(s) pass the verifier", docs.len()),
            Err(e) => error!("report.html not written: {e}"),
        }
    }
    let ok = all_valid && !cancelled;
    beep(c.beep, if ok { BEEP_OK } else { BEEP_FAIL });
    log::flush();
    ok
}

/// The prewarm reference of a written prewarm document (`None`, with a
/// warning, if it cannot rate the runs: other route, other port, edited).
fn prewarm_ref(ctx: &Context, file: &str, doc: &Value, source: &str) -> Option<PrewarmRef> {
    PrewarmRef::from_doc(file, doc, source, &ctx.route.sha256, &ctx.port_sha256)
        .map_err(|e| warn!("the prewarm run cannot rate the measured runs: {e}"))
        .ok()
}

/// The runner's fresh-process mode: the prewarm run flown by an earlier
/// process into the same series folder, if there is one.
fn folder_prewarm(ctx: &Context, dir: &Path) -> Option<PrewarmRef> {
    let file = format!("{}.json", RunKind::Prewarm.stem());
    let text = std::fs::read_to_string(dir.join(&file)).ok()?;
    let doc: Value = serde_json::from_str(&text)
        .map_err(|e| warn!("{file} in the series folder is not JSON ({e}): runs are not rated against it"))
        .ok()?;
    let found = prewarm_ref(ctx, &file, &doc, PrewarmRef::SERIES_FOLDER);
    if found.is_some() {
        info!("measured runs follow {file} of the series folder");
    }
    found
}

/// The settings in effect now, decoded; the status text on failure.
fn read_settings(reader: &Result<Reader, String>, m: &impl image::Memory) -> Result<Snapshot, String> {
    let reader = reader.as_ref().map_err(|e| format!("unavailable: {e}"))?;
    let raw = reader.read(m, sleep).map_err(|e| format!("read failed: {e}"))?;
    Snapshot::decode(&raw).map_err(|e| format!("read failed: {e}"))
}

/// The settings of one run: read on the worker thread at the first poll in
/// the measuring phase and at the first poll after it, so within one poll
/// interval of the start and of the end of the measurement.
#[derive(Default)]
struct SettingsReads {
    start: Option<Result<Snapshot, String>>,
    end: Option<Result<Snapshot, String>>,
}

impl SettingsReads {
    fn poll(&mut self, measuring: bool, read: impl FnOnce() -> Result<Snapshot, String>) {
        if self.start.is_none() {
            if measuring {
                self.start = Some(read());
            }
        } else if self.end.is_none() && !measuring {
            self.end = Some(read());
        }
    }

    /// The record of the run (its prewarm reference is set by the series).
    fn record(self) -> SettingsRecord {
        let missing = |what: &str| Err(format!("unavailable: {what}"));
        SettingsRecord {
            start: self.start.unwrap_or_else(|| missing("the run never reached its measurement")),
            end: self.end.unwrap_or_else(|| missing("the end of the measurement was not seen")),
            prewarm: None,
        }
    }
}

fn skipped_result(kind: RunKind, reason: &str) -> RunResult {
    RunResult {
        run_id: 0,
        kind,
        frames: Vec::new(),
        warmup: Default::default(),
        invalid_reason: Some(reason.to_owned()),
        notes: vec![format!("run not flown: {reason}")],
        route_time_s: 0.0,
        duplicate_commits: 0,
        restore: None,
        weather_applied: false,
        measure_start_qpc: None,
        measure_end_qpc: None,
    }
}

/// Waits between runs; `false` if the user cancelled or BenchFlight stops.
fn pause_between(seconds: f64, hotkey: &mut Hotkey) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(seconds.max(0.0));
    while Instant::now() < end {
        if hotkey.pressed() || STOP.load(Ordering::Relaxed) {
            return false;
        }
        log::flush();
        sleep(POLL);
    }
    true
}

/// Memory telemetry (every 0.5 s) and background load (every 1 s) of one
/// run, sampled on their own below-normal thread. The thread reads the
/// engine status copy and never the engine lock, so a slow PDH query can
/// neither delay an engine call nor stall the render thread.
struct Samplers {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<(Telemetry, Option<BackgroundLoad>)>,
}

impl Samplers {
    fn spawn(
        rt: &'static Runtime,
        run_id: u64,
        mut telemetry: Sampler,
        mut background: Option<bg::Sampler>,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let thread = std::thread::Builder::new().name("benchflight-sampler".into()).spawn(move || {
            below_normal_priority();
            let mut measuring = false;
            while !flag.load(Ordering::Relaxed) {
                let st = rt.status();
                if st.run_id == run_id
                    && st.phase == Phase::Measuring
                    && let Some(q0) = st.measure_start_qpc
                {
                    let t = runtime::qpc_now().saturating_sub(q0) as f64 / rt.qpc_freq as f64;
                    telemetry.poll(t);
                    if let Some(b) = background.as_mut() {
                        if !measuring {
                            b.start_measurement();
                        }
                        b.poll(t);
                    }
                    measuring = true;
                }
                std::thread::sleep(POLL);
            }
            (telemetry.finish(), background.map(bg::Sampler::finish))
        })?;
        Ok(Self { stop, thread })
    }

    fn finish(self) -> (Telemetry, Option<BackgroundLoad>) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.join().unwrap_or_else(|_| {
            error!("internal error in the sampler thread (see the PANIC line): no telemetry for this run");
            (Telemetry::default(), None)
        })
    }
}

/// The frame-generation check of a finished run: presents of the process in
/// the measured QPC window against the title frames recorded in it.
fn frame_generation_check(trace: &Result<PresentTrace, TraceError>, result: &RunResult) -> FrameGenCheck {
    let trace = match trace {
        Ok(t) => t,
        Err(e) => return FrameGenCheck::unavailable(e.status()),
    };
    let (Some(start), Some(end)) = (result.measure_start_qpc, result.measure_end_qpc) else {
        return FrameGenCheck::unavailable("no measured window");
    };
    let c = trace.count(start as i64, end as i64, PRESENT_COUNT_WAIT);
    if c.lost == u64::MAX {
        return FrameGenCheck::unavailable("the ETW session could not be queried for lost events");
    }
    if !c.complete() {
        return FrameGenCheck::unavailable(format!(
            "the ETW session lost events ({} dropped, {} lost)",
            c.dropped, c.lost
        ));
    }
    FrameGenCheck::measured(c.presented, c.swap_chains, result.frames.len() as u64)
}

/// Flies one run. Everything that allocates, enumerates or starts a session
/// happens before the engine starts; during the run the worker only reads
/// the status copy and takes the engine lock for cancel, watchdog and the
/// result.
fn fly(ctx: &Context, rt: &'static Runtime, kind: RunKind, hotkey: &mut Hotkey, cancel: &mut bool) -> Flown {
    let c = &ctx.config;
    if let Some(why) = runtime_fault(rt) {
        error!("{}: not flown: {why}", kind.stem());
        return Flown::Skipped("internal_error".into());
    }
    // A restore left over from a watchdog-ended run must happen first.
    let t0 = Instant::now();
    while rt.status().restore_pending {
        if STOP.load(Ordering::Relaxed) {
            return Flown::Skipped("unloaded".into());
        }
        if t0.elapsed().as_secs_f64() > WORLD_WAIT_S {
            return Flown::Skipped("previous_run_not_restored".into());
        }
        if hotkey.pressed() {
            *cancel = true;
            return Flown::Skipped("user_abort".into());
        }
        log::flush();
        sleep(Duration::from_millis(100));
    }
    let t0 = Instant::now();
    while !rt.title.live().world_live() {
        if t0.elapsed().as_secs_f64() > WORLD_WAIT_S || STOP.load(Ordering::Relaxed) {
            return Flown::Skipped("world_not_live".into());
        }
        if hotkey.pressed() {
            *cancel = true;
            return Flown::Skipped("user_abort".into());
        }
        log::flush();
        sleep(Duration::from_millis(100));
    }

    // Prepared before the start: the plan (a copy of the route spline), the
    // adapter choice, the PDH query and the ETW session.
    let plan = ctx.plan(kind);
    let telemetry = Sampler::new(ctx.dxgi.as_ref());
    let mut background = bg::Sampler::new(telemetry.adapter_identity());
    let trace = PresentTrace::start();
    if let Err(e) = &trace {
        warn!("frame-generation check: {}", e.status());
    }
    background.prime();
    if !pause_between(BASELINE.as_secs_f64(), hotkey) {
        if STOP.load(Ordering::Relaxed) {
            return Flown::Skipped("unloaded".into());
        }
        *cancel = true;
        return Flown::Skipped("user_abort".into());
    }
    background.set_baseline();
    let before = background.baseline_verdict();
    info!("background before {}: {before}", kind.stem());
    match read_settings(&ctx.settings, &Process) {
        Ok(s) => {
            info!("settings before {}: {}", kind.stem(), s.label("FG:?"));
            if kind != RunKind::Prewarm && c.preset != Preset::Custom {
                match snapshot_problems(&s, c.preset).as_slice() {
                    [] => info!("preset {}: the settings in effect match it", c.preset.key()),
                    problems => warn!("preset {}: {}", c.preset.key(), problems.join("; ")),
                }
            }
        }
        Err(e) => warn!("settings before {}: not read ({e})", kind.stem()),
    }

    let started = rt.with_engine(|e| e.start(plan));
    let run_id = match started {
        Ok(s) => {
            // Freed here, outside the engine lock.
            drop(s.previous_plan);
            s.run_id
        }
        Err(e) => return Flown::Skipped(e.into()),
    };
    beep(c.beep, BEEP_START);
    info!(
        "{} started{} (hook calls so far: {} camera commits, {} script ticks)",
        kind.stem(),
        if kind == RunKind::Prewarm { " (prewarm, not measured)" } else { "" },
        rt.frame_calls.load(Ordering::Relaxed),
        rt.script_calls.load(Ordering::Relaxed)
    );
    let samplers = Samplers::spawn(rt, run_id, telemetry, Some(background))
        .map_err(|e| warn!("cannot start the sampler thread ({e}): no telemetry for this run"))
        .ok();
    let mut last_frames = 0u64;
    let mut last_progress = Instant::now();
    let mut next_report = 10.0f64;
    let mut settings = SettingsReads::default();
    loop {
        sleep(POLL);
        log::flush();
        if hotkey.pressed() {
            // Sticky: also a press during the restore or the release ends
            // the series after this run.
            *cancel = true;
            info!("cancel requested");
            rt.with_engine(|e| e.cancel("user_abort"));
        }
        if STOP.load(Ordering::Relaxed) {
            rt.with_engine(|e| e.cancel("unloaded"));
        }
        let st = rt.status();
        if st.run_id != run_id {
            return Flown::Skipped("run replaced".into());
        }
        settings.poll(st.phase == Phase::Measuring, || read_settings(&ctx.settings, &Process));
        if st.frames_seen != last_frames {
            last_frames = st.frames_seen;
            last_progress = Instant::now();
        } else if st.phase.active() && last_progress.elapsed().as_secs_f64() > STALL_S {
            warn!("no engine frames for {STALL_S} s: ending the run");
            rt.with_engine(|e| e.force_finish("engine_stall"));
            last_progress = Instant::now();
        }
        if st.phase == Phase::Measuring && st.route_t_s >= next_report {
            info!("{}: {:.0} / {:.0} s", kind.stem(), st.route_t_s, st.duration_s);
            next_report += 10.0;
        }
        if !st.result_ready {
            continue;
        }
        let Some(result) = rt.with_engine(Engine::take_result) else {
            continue;
        };
        let (telemetry, background) = samplers.map_or_else(|| (Telemetry::default(), None), Samplers::finish);
        let frame_generation = frame_generation_check(&trace, &result);
        drop(trace);
        let settings = settings.record();
        for (edge, read) in [("start", &settings.start), ("end", &settings.end)] {
            if let Err(e) = read {
                warn!("{}: settings at the {edge} of the measurement: {e}", kind.stem());
            }
        }
        return Flown::Result(Box::new(Flight {
            result,
            extras: Extras {
                telemetry,
                background,
                frame_generation,
                settings,
            },
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::{Sim, plan};
    use benchflight_model::report::GpuInfo;
    use benchflight_model::verify;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bf-worker-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn context(root: &Path, config: Config) -> Context {
        let route = load_route(root, &config).unwrap();
        Context {
            env: effective_env(&config, &route.route),
            paths: Paths::for_module(root.join("BenchFlight.asi"), root.join("Port.exe")),
            route,
            build: BuildInfo {
                title_build: title::BUILD_NAME.into(),
                verified: true,
                image_base: title::PREFERRED_BASE as u64,
                base_source: "preferred".into(),
                pe_timestamp: Some(title::PE_TIMESTAMP),
                sites: image::all_sites()
                    .chain(title::settings::SITES)
                    .map(|s| (s.name.to_owned(), "ok".to_owned()))
                    .collect(),
            },
            system: SystemInfo {
                os: "Windows 11 Pro 23H2".into(),
                os_build: "22631.4602".into(),
                cpu: "Test CPU".into(),
                logical_cores: 16,
                ram_mb: 32_768,
                gpus: vec![GpuInfo {
                    name: "Test GPU".into(),
                    vendor_id: 0x10DE,
                    device_id: 0x2684,
                    driver_version: "32.0.15.6094".into(),
                    dedicated_vram_mb: 16_376,
                    shared_memory_mb: 16_350,
                }],
                host_exe: "Port.exe".into(),
            },
            mod_sha256: "1".repeat(64),
            port_sha256: "2".repeat(64),
            notes: Vec::new(),
            dxgi: None,
            settings: Err("settings reader off in this test".into()),
            config,
        }
    }

    #[test]
    fn paths_follow_the_module_name_including_unicode_folders() {
        let p = Paths::for_module(
            PathBuf::from(r"D:\Spiele\Größe 端末\mods\BenchFlight.asi"),
            PathBuf::from(r"D:\Spiele\Port.exe"),
        );
        assert_eq!(p.ini, PathBuf::from(r"D:\Spiele\Größe 端末\mods\BenchFlight.ini"));
        assert_eq!(p.log, PathBuf::from(r"D:\Spiele\Größe 端末\mods\BenchFlight\BenchFlight.log"));
        let renamed = Paths::for_module(PathBuf::from(r"C:\m\bench.asi"), PathBuf::new());
        assert_eq!(renamed.ini, PathBuf::from(r"C:\m\bench.ini"));
        // The live detection finds this test binary and its folder.
        let live = Paths::detect();
        assert!(live.module.is_file() && live.host_exe.is_file());
    }

    #[test]
    fn missing_ini_and_missing_shipped_route_fall_back_with_notes() {
        let dir = temp_dir("fallback");
        let mut w = Vec::new();
        let c = load_config(&dir.join("BenchFlight.ini"), &mut w);
        assert_eq!(c, Config::default());
        assert!(w[0].contains("not found"), "{w:?}");
        // routes\city_60s.flight is not on disk: the built-in copy is flown.
        let r = load_route(&dir, &c).unwrap();
        assert_eq!(r.route.name, "city_60s");
        assert_eq!(r.sha256, sha256_hex(SHIPPED_ROUTES[0].1.as_bytes()));
        assert!(r.note.unwrap().contains("built-in copy"));
        // A custom route that is missing is an error, never silently replaced.
        let mut custom = c.clone();
        custom.route = PathBuf::from(r"routes\my_route.flight");
        assert!(load_route(&dir, &custom).unwrap_err().contains("not found"));
        // Broken and oversized files are refused with the reason.
        std::fs::create_dir_all(dir.join("routes")).unwrap();
        std::fs::write(dir.join(r"routes\my_route.flight"), "name x\nwp 0 0 0\n").unwrap();
        assert!(load_route(&dir, &custom).unwrap_err().contains("my_route.flight"));
        std::fs::write(dir.join(r"routes\my_route.flight"), vec![b'#'; (MAX_ROUTE_BYTES + 1) as usize]).unwrap();
        assert!(load_route(&dir, &custom).unwrap_err().contains("larger than"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ini_overrides_reach_the_environment() {
        let route = FlightRoute::parse(SHIPPED_ROUTES[0].1).unwrap();
        let c = Config::default();
        let e = effective_env(&c, &route);
        assert_eq!((e.time, e.weather.as_deref(), e.disable_dof), (Some((15, 0)), Some("am_clear"), true));
        let mut w = Vec::new();
        let c = Config::parse("time_of_day = 21:30\nweather = keep\ndisable_dof = false\n", &mut w);
        let e = effective_env(&c, &route);
        assert_eq!((e.time, e.weather, e.disable_dof), (Some((21, 30)), None, false));
    }

    /// The whole offline chain: simulated title -> engine -> CSV/JSON/TXT
    /// files -> independent verifier, for a prewarm run plus two measured
    /// runs, and the series summary. The settings come from a simulated
    /// title memory through the settings reader, read at the edges of each
    /// measurement as `fly` does, against the 1440p-high preset.
    #[test]
    fn simulated_series_writes_files_that_pass_the_verifier() {
        use crate::settings::tests::{fake_title, reader, sample_block};
        let dir = temp_dir("series");
        let config = Config { measured_runs: 2, preset: Preset::High1440, ..Config::default() };
        let mut ctx = context(&dir, config);
        let base = title::PREFERRED_BASE;
        let memory = fake_title(base, &sample_block(base));
        ctx.settings = Ok(reader(&memory, base));
        let route_bytes = ctx.route.bytes.clone();
        std::fs::write(dir.join(&ctx.route.file_name), &route_bytes).unwrap();
        let mut docs: Vec<(String, Value)> = Vec::new();
        let mut prewarm = None;
        for (i, kind) in ctx.config.run_plan().into_iter().enumerate() {
            let mut sim = Sim::new();
            let mut p = ctx.plan(kind);
            p.max_frames = plan(SHIPPED_ROUTES[0].1).max_frames;
            sim.engine.start(p).unwrap();
            let mut reads = SettingsReads::default();
            // A cold first run: one 300 ms compile hitch after 3 s.
            for n in 0..20_000 {
                let dt = if kind == RunKind::Prewarm && n == 900 { 300.0 } else { 16.0 + (n % 7) as f64 * 0.3 };
                let streaming = if (2000..2006).contains(&n) { crate::title::SYS_PAUSE_STREAMING } else { 0 };
                sim.frame(dt, streaming, false, 1);
                reads.poll(sim.engine.phase() == Phase::Measuring, || read_settings(&ctx.settings, &memory));
                if sim.engine.phase() == Phase::Done {
                    break;
                }
            }
            let result = sim.engine.take_result().unwrap();
            assert!(result.valid(), "{:?}", result.invalid_reason);
            let mut sampler_tel = Telemetry {
                source: "psapi".into(),
                ..Telemetry::default()
            };
            for k in 0..120 {
                sampler_tel.samples.push(benchflight_model::report::TelemetrySample {
                    t_s: f64::from(k) * 0.5,
                    vram_mb: None,
                    shared_vram_mb: None,
                    process_ram_mb: 9000.0 + f64::from(k),
                    commit_mb: 14_000.0,
                });
            }
            // The real background sampler of this machine: a baseline and
            // three one-second slots (short real intervals, see the poll test).
            let mut background = bg::Sampler::new(None);
            background.prime();
            std::thread::sleep(Duration::from_millis(40));
            background.set_baseline();
            background.start_measurement();
            for t in [1.0, 2.0, 3.0] {
                std::thread::sleep(Duration::from_millis(40));
                background.poll(t);
            }
            let background = background.finish();
            assert!(background.baseline.is_some() && background.samples.len() == 3);
            let frames = result.frames.len() as u64;
            let mut extras = Extras {
                telemetry: sampler_tel,
                background: Some(background),
                frame_generation: FrameGenCheck::measured(frames, 1, frames),
                settings: reads.record(),
            };
            if kind != RunKind::Prewarm {
                extras.settings.prewarm = prewarm.clone();
            }
            let (file, doc) = ctx
                .write_run(&dir, &result, extras, "20261213-101500Z_city_60s", &now_utc())
                .unwrap();
            if kind == RunKind::Prewarm {
                prewarm = prewarm_ref(&ctx, &file, &doc, PrewarmRef::THIS_SESSION);
                assert!(prewarm.as_ref().is_some_and(|p| p.valid && p.fingerprint.is_some()), "{prewarm:?}");
                assert_eq!(doc["settings"]["seal"], Value::String("NOT RATED (prewarm run)".into()));
            } else {
                let seal = "VALIDATED \u{b7} 1440P-HIGH";
                assert_eq!(doc["settings"]["seal"], Value::String(seal.into()), "{:#}", doc["settings"]);
                assert_eq!(doc["settings"]["prewarm"]["source"], Value::String("this_session".into()));
                assert_eq!(doc["settings"]["prewarm"]["report_sha256"], docs[0].1["integrity"]["report_sha256"]);
                let txt = std::fs::read_to_string(dir.join(format!("{}.txt", kind.stem()))).unwrap();
                assert!(txt.contains(&format!("\nSettings: {seal} | 1440p | Render 1706x960 | Base:X | ")), "{txt}");
            }
            assert_eq!(doc["settings"]["status"], Value::String("ok".into()));
            assert_eq!(doc["settings"]["changed_during_run"], serde_json::json!([]));
            assert_eq!(file, format!("{}.json", kind.stem()));
            assert_eq!(doc["is_warmup_run"], Value::Bool(kind == RunKind::Prewarm), "run {i}");
            validate_run(&doc).unwrap();
            // Re-read from disk and verify independently.
            let json = std::fs::read_to_string(dir.join(&file)).unwrap();
            let csv = std::fs::read(dir.join(format!("{}.csv", kind.stem()))).unwrap();
            let check = verify::verify_run(&verify::RunInputs {
                json: &json,
                csv: Some(&csv),
                route: Some(&route_bytes),
                official_mod_sha256: &[],
                restore_tolerance_m: None,
            });
            assert!(check.passed(), "{}:\n{}", kind.stem(), check.to_text());
            let txt = std::fs::read_to_string(dir.join(format!("{}.txt", kind.stem()))).unwrap();
            assert!(txt.contains("city_60s"));
            assert!(txt.contains("Frame generation: FG:Off (presented "), "{txt}");
            assert!(txt.contains("Background: "), "{txt}");
            assert!(String::from_utf8_lossy(&csv).starts_with("# benchflight_csv: 1\n"));
            assert!(doc["background"]["system_cleanliness"].is_string(), "{:#}", doc["background"]);
            assert_eq!(doc["frame_generation"]["status"], Value::String("ok".into()));
            docs.push((file, doc));
        }
        assert_eq!(docs.len(), 3);
        assert_eq!(docs[0].1["suspected_cold_cache"], Value::Bool(true), "the prewarm run saw the hitch");
        let sum = write_series(&dir, &docs, 2, Vec::new()).unwrap();
        assert_eq!(sum["runs_valid"].as_u64(), Some(2), "{sum:#}");
        assert_eq!(sum["comparability"]["settings"], Value::String(benchflight_model::settings::FAIR_MATCH.into()));
        let text = std::fs::read_to_string(dir.join("series_summary.json")).unwrap();
        let v = verify::verify_series(&text, &docs);
        assert!(v.passed(), "{}", v.to_text());
        assert_eq!(v.checks.iter().filter(|c| c.name == "prewarm_reference" && c.ok == Some(true)).count(), 2);
        // The runner's fresh-process mode: a later process in the same
        // folder, without a prewarm run of its own, follows this prewarm run.
        let mut fresh = ctx.config.clone();
        (fresh.series_dir, fresh.warmup_runs, fresh.measured_runs, fresh.first_run_index) = (Some(dir.clone()), Some(0), 1, 3);
        assert_eq!(fresh.run_plan(), vec![RunKind::Measured(3)]);
        let later = context(&dir, fresh);
        let p = folder_prewarm(&later, &dir).unwrap();
        assert_eq!((p.source.as_str(), p.file.as_str()), (PrewarmRef::SERIES_FOLDER, "prewarm.json"));
        assert_eq!((p.report_sha256.clone(), p.fingerprint.clone()), {
            let own = prewarm.clone().unwrap();
            (own.report_sha256, own.fingerprint)
        });
        // An edited prewarm.json (hash no longer matches) rates nothing.
        let elsewhere = temp_dir("series-edited-prewarm");
        let edited = std::fs::read_to_string(dir.join("prewarm.json")).unwrap().replacen("\"avg_fps\": ", "\"avg_fps\": 1", 1);
        std::fs::write(elsewhere.join("prewarm.json"), edited).unwrap();
        assert_eq!(folder_prewarm(&later, &elsewhere), None);
        assert_eq!(folder_prewarm(&later, &temp_dir("series-empty")), None);
        // report.html: all three runs, read back from disk and verified.
        assert_eq!(write_report(&dir, &docs, "legend-1.2", &ctx.route.file_name), Ok(3));
        let page = std::fs::read_to_string(dir.join("report.html")).unwrap();
        assert!(page.starts_with("<!DOCTYPE html>"));
        let open = r#"<script type="application/json" id="bf-data">"#;
        let start = page.find(open).unwrap() + open.len();
        let data: Value = serde_json::from_str(&page[start..start + page[start..].find("</script>").unwrap()]).unwrap();
        assert_eq!(data["groups"][0]["name"], Value::String("legend-1.2".into()));
        let runs = data["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 3);
        for (r, (file, doc)) in runs.iter().zip(&docs) {
            assert_eq!(r["file"].as_str(), Some(file.as_str()));
            assert_eq!(r["verified"], Value::Bool(true), "{file}");
            assert_eq!(r["seal_class"], Value::String(if file == "prewarm.json" { "muted" } else { "good" }.into()), "{file}");
            assert_eq!(r["dt"].as_array().unwrap().len() as u64, doc["frames"].as_u64().unwrap(), "{file}");
            assert_eq!(r["fg"], Value::String("FG:Off".into()));
        }
        // A CSV edited after the series is reported as not verified.
        let csv = std::fs::read_to_string(dir.join("run_02.csv")).unwrap();
        let line = csv.lines().find(|l| l.starts_with("100,")).unwrap().to_owned();
        let mut cols: Vec<&str> = line.split(',').collect();
        cols[2] = "1.0000";
        std::fs::write(dir.join("run_02.csv"), csv.replace(&line, &cols.join(","))).unwrap();
        assert_eq!(write_report(&dir, &docs, "legend-1.2", &ctx.route.file_name), Ok(2));
        // Missing run files are an error, not an empty report.
        assert!(write_report(&dir, &[("run_09.json".into(), Value::Null)], "x", &ctx.route.file_name).unwrap_err().contains("run_09.json"));
        // Privacy: the folder lies under the user's profile (the temp
        // folder), yet no written file names that path or the account in it
        // (taken from the path: the source scan forbids the environment
        // variables that hold it).
        let tmp = std::env::temp_dir().display().to_string().to_lowercase();
        let account = tmp.split(['\\', '/']).skip_while(|c| *c != "users").nth(1).unwrap_or("").to_owned();
        let tmp = tmp.trim_end_matches(['\\', '/']).to_owned();
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "flight") {
                continue; // the route file as shipped
            }
            let mut text = String::from_utf8_lossy(&std::fs::read(&p).unwrap()).to_lowercase();
            if p.extension().is_some_and(|x| x == "html") {
                // The template is static (model::html tests it); scan the data.
                let start = text.find("id=\"bf-data\">").unwrap();
                text = text[start..start + text[start..].find("</script>").unwrap()].to_owned();
            }
            for needle in [tmp.clone(), tmp.replace('\\', "\\\\"), tmp.replace('\\', "/")] {
                assert!(!text.contains(&needle), "{} names {needle}", p.display());
            }
            assert!(!text.contains("\\users\\") && !text.contains("/users/"), "{}", p.display());
            // As a whole word: a short account name may be part of others
            // ("dev" in "device_id").
            let word = |c: char| c.is_alphanumeric() || "._-".contains(c);
            if !account.is_empty() {
                assert!(!text.split(|c: char| !word(c)).any(|w| w == account), "{} names the account", p.display());
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `fly` reads the settings once when the measurement starts and once
    /// when it ends; a change in between is in the record and costs the seal.
    #[test]
    fn settings_are_read_at_the_edges_of_the_measurement() {
        use crate::settings::tests::{fake_title, reader, sample_block, set_live_field};
        use benchflight_model::settings::RunFacts;
        let base = title::PREFERRED_BASE;
        let mut memory = fake_title(base, &sample_block(base));
        let on: Result<Reader, String> = Ok(reader(&memory, base));
        let mut sim = Sim::new();
        sim.engine.start(plan(SHIPPED_ROUTES[0].1)).unwrap();
        let mut reads = SettingsReads::default();
        let (mut at, mut first_measuring, mut last_measuring) = (Vec::new(), None, None);
        for n in 0..20_000u32 {
            sim.frame(16.0, 0, false, 1);
            let phase = sim.engine.phase();
            if phase == Phase::Measuring {
                first_measuring.get_or_insert(n);
                last_measuring = Some(n);
            }
            reads.poll(phase == Phase::Measuring, || {
                at.push((n, phase));
                read_settings(&on, &memory)
            });
            // Half way through, the player switches hair quality to Ultra.
            if n == 2500 {
                assert_eq!(phase, Phase::Measuring);
                set_live_field(&mut memory, "graphics.hairQuality", &3u32.to_le_bytes());
            }
            if phase == Phase::Done {
                break;
            }
        }
        let (first, last) = (first_measuring.unwrap(), last_measuring.unwrap());
        assert_eq!(at.len(), 2, "{at:?}");
        assert_eq!(at[0], (first, Phase::Measuring));
        assert!(at[1].0 == last + 1 && at[1].1 != Phase::Measuring, "{at:?}");
        let rec = reads.record();
        let hair = |s: &Snapshot| s.value("graphics.hairQuality").cloned();
        assert_eq!(hair(rec.start.as_ref().unwrap()), Some(Value::String("High".into())));
        assert_eq!(hair(rec.end.as_ref().unwrap()), Some(Value::String("Ultra".into())));
        let facts = RunFacts {
            preset: Preset::High1440,
            is_warmup_run: false,
            valid: true,
            invalid_reason: None,
            frame_generation: FrameGenCheck::measured(3600, 1, 3600),
        };
        let doc = rec.to_json(&facts);
        assert_eq!(doc["changed_during_run"], serde_json::json!(["graphics.hairQuality"]));
        assert_eq!(
            doc["seal"],
            Value::String(
                "CUSTOM (NON-COMPLIANT: no prewarm run before this run (warmup_runs = 1); settings changed during the run: graphics.hairQuality)"
                    .into()
            )
        );
        // A run that never reached its measurement, and a reader left off.
        let none = SettingsReads::default().record();
        assert_eq!(none.start, Err("unavailable: the run never reached its measurement".to_owned()));
        assert_eq!(none.end, Err("unavailable: the end of the measurement was not seen".to_owned()));
        let off: Result<Reader, String> = Err("settings reader off: settings:update (rva 0xcab44d): bytes differ".into());
        assert_eq!(
            read_settings(&off, &memory).unwrap_err(),
            "unavailable: settings reader off: settings:update (rva 0xcab44d): bytes differ"
        );
    }

    #[test]
    fn the_shipped_ini_documents_the_exit_codes_in_use() {
        let ini = SHIPPED_INI.replace("\r\n", "\n").replace("\n; ", " ");
        for (code, meaning) in [
            (EXIT_OK, "every measured run valid"),
            (EXIT_INVALID_RUN, "a measured run invalid (a failed player restore included)"),
            (EXIT_SETUP_FAILED, "BenchFlight could not start"),
        ] {
            assert!(ini.contains(&format!("{code} = {meaning}")), "exit code {code} undocumented");
        }
    }

    #[test]
    fn skipped_runs_are_written_as_invalid_documents() {
        let dir = temp_dir("skipped");
        let ctx = context(&dir, Config::default());
        let r = skipped_result(RunKind::Measured(1), "world_not_live");
        let (_, doc) = ctx
            .write_run(&dir, &r, Extras::default(), "x", "2026-12-13T10:15:00Z")
            .unwrap();
        validate_run(&doc).unwrap();
        assert_eq!(doc["valid"], Value::Bool(false));
        assert_eq!(doc["invalid_reason"], Value::String("world_not_live".into()));
        assert!(dir.join("run_01.csv").is_file() && dir.join("run_01.txt").is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn atomic_writes_replace_and_hashes_stream() {
        let dir = temp_dir("atomic");
        let p = dir.join("a.json");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"two").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        assert!(!dir.join("a.json.tmp").exists());
        assert_eq!(file_sha256(&p).unwrap(), sha256_hex(b"two"));
        assert_eq!(file_sha256(&dir.join("missing")), None);
        // A failed rename (the target is a folder) leaves no temp file.
        let blocked = dir.join("b.json");
        std::fs::create_dir_all(blocked.join("inside")).unwrap();
        assert!(write_atomic(&blocked, b"x").is_err());
        assert!(!dir.join("b.json.tmp").exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
