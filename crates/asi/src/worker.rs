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
//!
//! The log is `BenchFlight\BenchFlight.log` next to the `.asi`, one block
//! per game session under a UTC header. It names files by their name or by
//! their path below the mod folder, never by an absolute path, and names
//! the host executable only after the build check passed. If that folder is
//! not writable the session is not logged at all: BenchFlight writes nothing
//! outside its own folder (the runner's series folder aside).

use benchflight_model::scenario::{
    EnvKeyframe, EnvSchedule, FlightPass, ScenarioPass, StaticCameraPass,
};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use benchflight_model::background::BackgroundLoad;
use benchflight_model::config::{Config, RunKind, SHIPPED_INI};
use benchflight_model::framegen::FrameGenCheck;
use benchflight_model::reasons;
use benchflight_model::report::{
    BuildInfo, Integrity, OverlayRecord, QpcWindow, RouteInfo, RunReport, SnapshotEntry,
    SnapshotsRecord, StoryIntro, SystemInfo, Telemetry, UpscalerRecord, finish_run,
    series_folder_name, series_id_of_folder, sha256_hex, utc_iso8601, utc_iso8601_ms, validate_run,
};
use benchflight_model::route::{ArcSpline, FlightRoute, MAX_ROUTE_BYTES, SHIPPED_ROUTES};
use benchflight_model::settings::{
    Preset, PrewarmRef, SettingsRecord, Snapshot, snapshot_problems,
};
use benchflight_model::{MOD_VERSION, html, series};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::background as bg;
use crate::boot::{self, BootTiming};
use crate::engine::{Engine, Phase, Plan, RestoreAck, RunResult};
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
/// Runs started in this game process (prewarm runs included): the first
/// one meets the title's caches cold (`first_flight_in_process`).
static FLIGHTS: AtomicU32 = AtomicU32::new(0);

/// Exit codes of the harness (`exit_after_run`).
pub const EXIT_OK: u32 = 0;
// One namespace with the runner's codes (docs/failures.md): 0 success,
// 21 `run_invalid`, 22 `setup_failed`. Never 2 or 3, which mean usage and
// contaminated there.
pub const EXIT_INVALID_RUN: u32 = 21;
pub const EXIT_SETUP_FAILED: u32 = 22;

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
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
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
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            GetModuleHandleExW,
        };
        static ANCHOR: u8 = 0;
        let mut h = std::ptr::null_mut();
        // SAFETY: address inside this module; no reference is added.
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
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
        let stem = module
            .file_stem()
            .map_or_else(|| "BenchFlight".into(), |s| s.to_os_string());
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

/// The file name of a path, for logs and messages (never the whole path).
pub fn file_name_of(p: &Path) -> String {
    p.file_name()
        .map_or_else(|| "?".to_owned(), |n| n.to_string_lossy().into_owned())
}

/// A folder as the log names it: its path below the mod folder, or only
/// its own name when it lies elsewhere (the runner's series folder).
pub fn shown_dir(dir: &Path, root: &Path) -> String {
    match dir.strip_prefix(root) {
        Ok(rel) => rel.display().to_string(),
        Err(_) => format!("...\\{}", file_name_of(dir)),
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
            // The file name only: no absolute path in a log or a report.
            warnings.push(format!(
                "{} not found next to the .asi: using the built-in defaults",
                file_name_of(ini)
            ));
            Config::parse(SHIPPED_INI, warnings)
        }
    }
}

/// A parsed route with the exact bytes it came from.
#[derive(Clone, Debug)]
pub struct LoadedRoute {
    pub route: FlightRoute,
    pub spline: Option<ArcSpline>,
    pub length_m: f64,
    pub bytes: Vec<u8>,
    pub file_name: String,
    pub sha256: String,
    pub note: Option<String>,
    /// Hour and weather changes during the measured pass (track passes).
    pub env_changes: Vec<EnvKeyframe>,
}

pub fn load_route(root: &Path, config: &Config) -> Result<LoadedRoute, String> {
    let path = config.resolve(root, &config.route);
    // Messages name the route as configured (a path below the mod folder),
    // never the absolute path.
    let shown = config.route.display();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("route path has no file name: {shown}"))?;
    let (bytes, note) = match std::fs::metadata(&path) {
        Ok(m) if m.len() > MAX_ROUTE_BYTES => {
            return Err(format!(
                "route file {shown} is larger than {MAX_ROUTE_BYTES} bytes"
            ));
        }
        Ok(_) => (
            std::fs::read(&path).map_err(|e| format!("cannot read route {shown}: {e}"))?,
            None,
        ),
        Err(_) => match SHIPPED_ROUTES
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(&file_name))
        {
            // A shipped route missing on disk: the identical built-in copy.
            // The note goes into every report: the file name, not the path.
            Some((_, text)) => (
                text.as_bytes().to_vec(),
                Some(format!(
                    "route file {file_name} not found on disk: flew the identical built-in copy"
                )),
            ),
            None => return Err(format!("route file not found: {shown}")),
        },
    };
    let text =
        std::str::from_utf8(&bytes).map_err(|_| format!("route {file_name} is not UTF-8"))?;
    let route = FlightRoute::parse(text).map_err(|e| format!("route {file_name}: {e}"))?;
    let (spline, length_m) = if route.static_camera {
        (None, 0.0)
    } else {
        let sp =
            ArcSpline::build(&route.waypoints).map_err(|e| format!("route {file_name}: {e}"))?;
        let len = sp.total_len();
        (Some(sp), len)
    };
    Ok(LoadedRoute {
        sha256: sha256_hex(&bytes),
        route,
        spline,
        length_m,
        bytes,
        file_name,
        note,
        env_changes: Vec::new(),
    })
}

/// Whether `route =` names a VIrage TOML track instead of a `.flight` route.
pub fn is_track(config: &Config) -> bool {
    config
        .route
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("toml"))
}

/// The passes to fly: one `.flight` route, or every pass of a VIrage TOML
/// track in order (#70). A track pass the engine cannot fly fails the whole
/// track, with the reason.
pub fn load_routes(root: &Path, config: &Config) -> Result<Vec<LoadedRoute>, String> {
    if !is_track(config) {
        return load_route(root, config).map(|r| vec![r]);
    }
    let shown = config.route.display();
    let path = config.resolve(root, &config.route);
    // The resolver's errors carry canonical absolute paths: redact them, they
    // reach the overlay and the logs.
    let track = benchflight_model::track::resolve_track(&path).map_err(|e| {
        format!(
            "track {shown}: {}",
            benchflight_model::privacy::redact_paths(&e)
        )
    })?;
    let count = track.passes.len();
    let mut out = Vec::with_capacity(count);
    let mut refused = Vec::new();
    for (i, pass) in track.passes.iter().enumerate() {
        let engine = match pass.to_engine_pass() {
            Ok(e) => e,
            Err(e) => {
                refused.push(e);
                continue;
            }
        };
        let route =
            FlightRoute::parse(&engine.flight).map_err(|e| format!("track {shown}: {e}"))?;
        let spline = ArcSpline::build(&route.waypoints)
            .map_err(|e| format!("track {shown}, pass {}: {e}", i + 1))?;
        EnvSchedule::new(
            Default::default(),
            engine.env_changes.clone(),
            route.duration_s,
        )
        .map_err(|e| format!("track {shown}, pass {}: {e}", i + 1))?;
        let mut note = format!(
            "pass {}/{count} of track {} (track_sha256 {}): {}/{} (part_sha256 {})",
            i + 1,
            track.name,
            track.sha256,
            pass.part,
            pass.pass_name,
            pass.part_sha256
        );
        for n in &engine.notes {
            note.push_str("; ");
            note.push_str(n);
        }
        let bytes = engine.flight.into_bytes();
        out.push(LoadedRoute {
            sha256: sha256_hex(&bytes),
            length_m: spline.total_len(),
            spline: Some(spline),
            route,
            bytes,
            file_name: engine.file_name,
            note: Some(note),
            env_changes: engine.env_changes,
        });
    }
    if !refused.is_empty() {
        return Err(format!("track {shown}: {}", refused.join("; ")));
    }
    if out.is_empty() {
        return Err(format!("track {shown} has no pass"));
    }
    Ok(out)
}

/// Time, weather and DoF after INI overrides.
pub fn effective_env(config: &Config, route: &FlightRoute) -> EnvTarget {
    EnvTarget {
        time: config.time_of_day.resolve(route.time_of_day),
        weather: config.weather.resolve(route.weather.clone()),
        disable_dof: config
            .disable_dof
            .resolve(Some(route.disable_dof))
            .unwrap_or(false),
        ..EnvTarget::default()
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
    utc_iso8601(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    )
}

/// Milliseconds since the Unix epoch (0 if the clock is before it).
pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The current UTC time with milliseconds.
pub fn now_utc_ms() -> String {
    utc_iso8601_ms(unix_ms())
}

/// UTC wall time (with milliseconds) of the QPC stamp `start`, from a QPC /
/// system-time pair taken now (`now_qpc`, `now_ms`): the wall time `start`
/// lies in the past by the QPC difference (whole milliseconds, rounded
/// down).
pub fn utc_of_qpc(start: u64, now_qpc: u64, freq: u64, now_ms: u64) -> Option<String> {
    if freq == 0 || start > now_qpc {
        return None;
    }
    let ago_ms = u64::try_from(u128::from(now_qpc - start) * 1000 / u128::from(freq)).ok()?;
    Some(utc_iso8601_ms(now_ms.checked_sub(ago_ms)?))
}

/// A new series folder below `out`: `<id>`, or `<id>-2`, `<id>-3`, ... when
/// a series of the same second already took the name, so two series never
/// share a folder. Returns the folder's name (the series ID) and path.
pub fn new_series_folder(out: &Path, id: &str) -> std::io::Result<(String, PathBuf)> {
    std::fs::create_dir_all(out)?;
    for n in 1..=99u32 {
        let name = if n == 1 {
            id.to_owned()
        } else {
            format!("{id}-{n}")
        };
        let dir = out.join(&name);
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok((name, dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "99 series folders of the same second exist already",
    ))
}

/// The folder external collectors write `<collector>.jsonl` files into
/// (`docs/collectors.md`): the one the launcher exported in
/// `BENCHMARK_METRICS_DIR` (the VIrage runner owns it), else `metrics` in the
/// series folder. Returns the folder and whether this process chose it.
pub fn metrics_dir_for(series: &Path, inherited: Option<&str>) -> (PathBuf, bool) {
    match inherited.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => (PathBuf::from(d), false),
        None => (series.join("metrics"), true),
    }
}

/// Launcher-provided `BENCHMARK_METRICS_DIR`, snapshotted once before this
/// process ever calls `set_process_env`, so a second interactive series in the
/// same game session never mistakes Series 1's exported folder for a
/// launcher-owned directory.
static INHERITED_METRICS_DIR: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Creates the series' collector folder and, when this process chose it,
/// exports `BENCHMARK_METRICS_DIR` so plugins loaded later and child
/// processes inherit it. Returns the resolved collector folder. Raw files in
/// it are never rewritten or removed.
fn prepare_metrics_dir(series: &Path) -> std::io::Result<PathBuf> {
    let inherited = INHERITED_METRICS_DIR
        .get_or_init(|| std::env::var("BENCHMARK_METRICS_DIR").ok())
        .as_deref();
    let (dir, own) = metrics_dir_for(series, inherited);
    std::fs::create_dir_all(&dir)?;
    if own {
        set_process_env("BENCHMARK_METRICS_DIR", &dir);
    }
    // Never log the path itself (privacy).
    info!(
        "collector folder ready ({})",
        if own {
            "series/metrics"
        } else {
            "from the launcher"
        }
    );
    Ok(dir)
}

/// Sets a variable in this process's environment block through Win32
/// (`std::env::set_var` is unsound while the game's threads run).
#[cfg(windows)]
fn set_process_env(name: &str, value: &Path) {
    use std::os::windows::ffi::OsStrExt as _;
    let wide = |s: &std::ffi::OsStr| {
        s.encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let (name, value) = (wide(name.as_ref()), wide(value.as_os_str()));
    // SAFETY: both buffers are NUL-terminated UTF-16 that outlive the call.
    unsafe {
        windows_sys::Win32::System::Environment::SetEnvironmentVariableW(
            name.as_ptr(),
            value.as_ptr(),
        )
    };
}

#[cfg(not(windows))]
fn set_process_env(_name: &str, _value: &Path) {}

/// The run documents of a series folder, `prewarm.json` first and then
/// `run_NN.json` by number, and a note for every run file that is not
/// readable JSON (left out). The runner's fresh-process mode builds the
/// series summary from them: the runs of every process of the series.
pub fn folder_docs(dir: &Path) -> (Vec<(String, Value)>, Vec<String>) {
    benchflight_model::folder::run_documents(dir)
}

/// Immutable per-session data.
pub struct Context {
    pub config: Config,
    pub paths: Paths,
    pub route: LoadedRoute,
    /// Every pass of the session in flight order (one for a `.flight`
    /// route); `route` is the one flying.
    pub passes: Vec<LoadedRoute>,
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
    /// No run was started in this game process before this one.
    pub first_flight_in_process: bool,
    /// UTC wall time of the measurement's time origin.
    pub measurement_start_utc: Option<String>,
    /// Monotonic QPC window of the measured frames for collector alignment.
    pub qpc_window: Option<QpcWindow>,
    /// The overlay's mode and whether it was on screen while the run
    /// measured (`None`: not recorded).
    pub overlay: Option<OverlayRecord>,
    /// The series' resolved collector folder (a launcher's
    /// `BENCHMARK_METRICS_DIR` or `<series>/metrics`); `None`: derived from
    /// the series folder.
    pub metrics_dir: Option<PathBuf>,
    /// Upscaler runtimes detected in the title's own process (`None`: not probed).
    pub upscalers: Option<UpscalerRecord>,
    /// Non-invasive post-run verification snapshots (`None`: not recorded).
    pub snapshots: Option<SnapshotsRecord>,
}

impl Context {
    pub fn plan(&self, kind: RunKind) -> Plan {
        let route = self.route.route.clone();
        let env = EnvSchedule::new(
            self.env.to_env_state(),
            self.route.env_changes.clone(),
            route.duration_s,
        )
        .unwrap_or_else(|_| EnvSchedule::constant(self.env.to_env_state()));
        let max_frames = Plan::frame_capacity(&route, self.config.max_streaming_pause_ms);
        let pass: Arc<dyn ScenarioPass> = if !route.camera_path.is_empty() {
            // A recorded camera path (#70): replayed as it is, at its own
            // varying speed.
            let path =
                benchflight_model::scenario::RecordedCameraPath::from_samples(&route.camera_path)
                    .expect("validated cam samples build a RecordedCameraPath");
            Arc::new(benchflight_model::scenario::TrackPass {
                path: Box::new(path),
                name: route.name.clone(),
                warmup_s: route.warmup_s,
                fov_deg: route.fov_deg,
                player_mode: benchflight_model::scenario::PlayerMode::Untouched,
                checkpoints_s: benchflight_model::scenario::quarter_checkpoints(route.duration_s),
                env_schedule: env,
            })
        } else if route.static_camera {
            Arc::new(
                StaticCameraPass::from_route(route, env)
                    .expect("validated static_camera route builds a StaticCameraPass"),
            )
        } else {
            let spline = self
                .route
                .spline
                .clone()
                .expect("non-static route always has a built ArcSpline");
            Arc::new(FlightPass::new(route, spline, env))
        };
        #[cfg_attr(not(feature = "interactive"), allow(unused_mut))]
        let mut plan = Plan::from_pass(
            kind,
            pass,
            self.config.strict_sys_pause,
            self.config.max_streaming_pause_ms,
            max_frames,
        );
        #[cfg(feature = "interactive")]
        if self.config.proof_screenshots && kind != RunKind::Prewarm {
            plan.snapshot_times_s = if self.route.route.static_camera {
                vec![0.0]
            } else {
                vec![0.0, self.route.route.duration_s * 0.5]
            };
        }
        plan
    }

    fn route_info(&self, weather_applied: bool) -> RouteInfo {
        RouteInfo {
            file: self.route.file_name.clone(),
            sha256: self.route.sha256.clone(),
            time_of_day: self.env.time,
            weather: self.env.weather.clone().filter(|_| weather_applied),
            disable_dof: self.env.disable_dof,
            ..RouteInfo::of_route(&self.route.route, self.route.length_m)
        }
    }

    /// The run document of one finished run, before its frames are added
    /// (see [`finish_run`]).
    pub fn report(
        &self,
        result: &RunResult,
        extras: Extras,
        series_id: &str,
        started_utc: &str,
    ) -> RunReport {
        let restore = result.restore.unwrap_or_default();
        let mut notes = self.notes.clone();
        notes.extend(result.notes.iter().cloned());
        RunReport {
            run_index: result.kind.index(),
            is_warmup_run: result.kind == RunKind::Prewarm,
            // The whole series' measured runs, also when the runner flies
            // them in several processes.
            runs_planned: self.config.series_runs.unwrap_or(self.config.measured_runs),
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
            first_flight_in_process: extras.first_flight_in_process,
            measurement_start_utc: extras.measurement_start_utc,
            qpc_window: extras.qpc_window,
            overlay: extras.overlay,
            story_intro: result.story_intro,
            upscalers: extras.upscalers,
            snapshots: extras.snapshots,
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
        let metrics = extras.metrics_dir.clone();
        let mut report = self.report(result, extras, series_id, started_utc);
        report.port_settings = Some(port_settings(dir));
        report.collectors = run_collectors(dir, metrics.as_deref(), report.qpc_window);
        let (csv, mut doc) = finish_run(&mut report, &result.frames, &self.config)?;
        let io = |e: std::io::Error| format!("cannot write the {stem} files: {e}");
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
        write_atomic(
            &dir.join(format!("{stem}.txt")),
            report.to_txt(&self.config).as_bytes(),
        )
        .map_err(io)?;
        Ok((format!("{stem}.json"), doc))
    }
}

/// The port's settings for a run (`docs/port-settings.md`): the manifest the
/// port published (`BENCHMARK_PORT_MANIFEST`, else `port.json` in the series'
/// collector folder), else the variables of the known ports in this process.
fn port_settings(dir: &Path) -> benchflight_model::port_settings::PortSettings {
    use benchflight_model::port_settings::PortSettings;
    use benchflight_model::port_settings::port_of_executable;
    let inherited = INHERITED_METRICS_DIR.get().and_then(|d| d.as_deref());
    // An empty BENCHMARK_PORT_MANIFEST falls back to the collector folder.
    let manifest = std::env::var_os("BENCHMARK_PORT_MANIFEST")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| metrics_dir_for(dir, inherited).0.join("port.json"));
    // Never log the path itself (privacy). A link is not followed.
    if let Ok(meta) = std::fs::symlink_metadata(&manifest)
        && meta.is_file()
    {
        if meta.len() > 64 * 1024 {
            warn!("port manifest ignored: larger than 64 KiB; using the port's variables");
        } else {
            match std::fs::read_to_string(&manifest)
                .map_err(|e| e.to_string())
                .and_then(|t| PortSettings::from_manifest(&t))
            {
                Ok(p) => return p,
                Err(e) => warn!(
                    "port manifest ignored, using the port's variables: {}",
                    benchflight_model::privacy::redact_paths(&e)
                ),
            }
        }
    }
    // The port is this process's executable: its name is matched against the
    // known ports, never recorded.
    let port = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .and_then(|n| port_of_executable(&n));
    PortSettings::from_environment(
        port,
        std::env::vars_os().map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        }),
    )
}

/// The collector metrics of one run, summarized over its sample window
/// `[start, end)` from the collector folder of the series in `dir`: what a
/// launcher reads in `run_NN.json` without parsing `report.html`.
fn run_collectors(
    dir: &Path,
    metrics: Option<&Path>,
    window: Option<QpcWindow>,
) -> Vec<benchflight_model::collectors::CollectorMetricSummary> {
    let Some((start, end)) = window.and_then(|w| w.start_ns().zip(w.end_ns())) else {
        return Vec::new();
    };
    let metrics = metrics.map_or_else(
        || metrics_dir_for(dir, INHERITED_METRICS_DIR.get().and_then(|d| d.as_deref())).0,
        Path::to_path_buf,
    );
    benchflight_model::collectors::load_metrics_folder(&metrics, start, end).summaries
}

/// `series_summary.json/.txt` over the run documents of this series.
pub fn write_series(
    dir: &Path,
    docs: &[(String, Value)],
    planned: u32,
    notes: Vec<String>,
) -> Result<Value, String> {
    let sum = series::series_summary(docs, planned, notes);
    let json = serde_json::to_string_pretty(&sum).map_err(|e| e.to_string())?;
    let io = |e: std::io::Error| format!("cannot write the series summary: {e}");
    write_atomic(&dir.join("series_summary.json"), json.as_bytes()).map_err(io)?;
    write_atomic(
        &dir.join("series_summary.txt"),
        series::series_txt(&sum).as_bytes(),
    )
    .map_err(io)?;
    Ok(sum)
}

/// Verification summary returned by [`write_report`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportCheck {
    pub verified: usize,
    pub total: usize,
    pub series_problems: usize,
}

impl ReportCheck {
    pub fn all_passed(self) -> bool {
        self.verified == self.total && self.series_problems == 0
    }
}

/// `report.html` over the runs of this series. Every run is read back from
/// disk (JSON, CSV, the route file of the folder, and optional
/// `metrics/*.jsonl` collectors) and checked by the verifier, so the report
/// shows exactly the files a reader receives.
pub fn write_report(
    dir: &Path,
    docs: &[(String, Value)],
    group: &str,
    route_file: &str,
) -> Result<ReportCheck, String> {
    write_report_with_metrics(dir, None, docs, group, route_file)
}

/// Same as [`write_report`], optionally reading external `*.jsonl` collectors
/// from `metrics_dir` (e.g. a launcher-owned `BENCHMARK_METRICS_DIR`) instead
/// of `<dir>/metrics`.
pub fn write_report_with_metrics(
    dir: &Path,
    metrics_dir: Option<&Path>,
    docs: &[(String, Value)],
    group: &str,
    route_file: &str,
) -> Result<ReportCheck, String> {
    let route = std::fs::read(dir.join(route_file)).ok();
    let mut runs = Vec::with_capacity(docs.len());
    for (file, _) in docs {
        let json = std::fs::read_to_string(dir.join(file))
            .map_err(|e| format!("cannot read {file}: {e}"))?;
        let csv = std::fs::read(dir.join(file).with_extension("csv")).ok();
        let files = html::RunFiles {
            file,
            json: &json,
            csv: csv.as_deref(),
            route: route.as_deref(),
        };
        let mut run = html::report_run_in_dir(group, &files, Some(dir))?;
        if let Some(m) = metrics_dir {
            run.attach_collectors_from_metrics_dir(m);
        } else {
            run.attach_collectors_from_dir(dir);
        }
        runs.push(run);
    }
    // The folder as one series: the page names any problem and then does
    // not claim a verified series.
    let (_, unreadable) = folder_docs(dir);
    let problems = benchflight_model::folder::series_problems(dir, docs, &unreadable);
    for p in &problems {
        warn!("report.html: {p}");
    }
    let series_problems = problems.len();
    let side = html::SideCheck {
        group: group.to_owned(),
        problems,
    };
    let page = html::render_checked(&runs, &[side], &now_utc())?;
    write_atomic(&dir.join("report.html"), page.as_bytes())
        .map_err(|e| format!("cannot write report.html: {e}"))?;
    Ok(ReportCheck {
        verified: runs.iter().filter(|r| r.verified == Some(true)).count(),
        total: runs.len(),
        series_problems,
    })
}

// ---------------------------------------------------------------------------
// Live part (game process only).

fn sleep(d: Duration) {
    std::thread::sleep(d);
}

#[cfg(feature = "interactive")]
mod ui {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use benchflight_model::config::{Config, OverlayMode};
    use benchflight_model::report::OverlayRecord;
    use serde_json::Value;

    use crate::overlay::{self, Outcome, Stage, Tone};
    use crate::{info, log, title, warn};

    use super::{Context, STOP, sleep};

    const BEEP_START: &[(u32, u32)] = &[(880, 90)];
    const BEEP_OK: &[(u32, u32)] = &[(1320, 70), (1760, 90)];
    const BEEP_FAIL: &[(u32, u32)] = &[(330, 250), (220, 350)];

    fn beep(on: bool, pattern: &[(u32, u32)]) {
        if on {
            for &(f, ms) in pattern {
                // SAFETY: plain kernel32 call on the worker thread.
                unsafe { windows_sys::Win32::System::Diagnostics::Debug::Beep(f, ms) };
            }
        }
    }

    pub(super) fn beep_start(on: bool) {
        beep(on, BEEP_START);
    }

    pub(super) fn beep_fail(on: bool) {
        beep(on, BEEP_FAIL);
    }

    pub(super) fn beep_result(on: bool, ok: bool) {
        beep(on, if ok { BEEP_OK } else { BEEP_FAIL });
    }

    /// Edge-triggered hotkey, only while the title window has the focus.
    pub(super) struct Hotkey {
        vk: u16,
        down: bool,
    }

    impl Hotkey {
        pub(super) fn new(vk: u16) -> Self {
            Self { vk, down: false }
        }

        pub(super) fn pressed(&mut self) -> bool {
            use windows_sys::Win32::System::Threading::GetCurrentProcessId;
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetForegroundWindow, GetWindowThreadProcessId,
            };
            // SAFETY: plain user32 queries.
            let now = unsafe {
                let mut pid = 0u32;
                let fg = GetForegroundWindow();
                GetWindowThreadProcessId(fg, &mut pid);
                pid == GetCurrentProcessId()
                    && (GetAsyncKeyState(i32::from(self.vk)) as u16 & 0x8000) != 0
            };
            let edge = now && !self.down;
            self.down = now;
            edge
        }
    }

    pub(super) fn start_overlay(mode: OverlayMode) -> Option<String> {
        match overlay::start(mode) {
            Ok(()) => {
                if mode != OverlayMode::Off {
                    info!(
                        "overlay: {} (a window of its own above the game: click-through, never focused, not drawn into the frames)",
                        mode.key()
                    );
                }
                None
            }
            Err(e) => {
                warn!("overlay off for this session: {e}");
                Some(format!("overlay: off for this session ({e})"))
            }
        }
    }

    pub(super) fn set_failed(reason: &str) {
        overlay::set_stage(Stage::Failed {
            reason: reason.to_owned(),
            since: Instant::now(),
        });
    }

    pub(super) fn set_session_view(ctx: &Context, c: &Config) {
        overlay::update(|v| {
            v.route = ctx.route.route.name.clone();
            v.hotkey = c.hotkey_name.clone();
            v.harness = c.auto_start;
            v.plan = c.run_plan();
            v.runs_total = c.series_runs.unwrap_or(c.measured_runs);
            v.warmup_s = ctx.route.route.warmup_s;
            v.duration_s = ctx.route.route.duration_s;
            v.pause_s = c.between_runs_pause_s;
        });
    }

    pub(super) fn set_waiting(startup: bool) {
        overlay::set_stage(Stage::Waiting { startup });
    }

    pub(super) fn set_ready() {
        overlay::set_stage(Stage::Ready {
            since: Instant::now(),
        });
    }

    pub(super) fn notice(msg: String) {
        overlay::notice(msg);
    }

    pub(super) fn warn_panel(msg: impl Into<String>) {
        overlay::warn(msg);
    }

    pub(super) fn clear_series_notices() {
        overlay::update(|v| {
            v.warnings.clear();
            v.notice = None;
        });
    }

    pub(super) fn set_folder_failed() {
        overlay::set_stage(Stage::Finished(Outcome {
            tone: Tone::Bad,
            headline: "Series not started: the results folder cannot be made".into(),
            detail: "Details: BenchFlight.log".into(),
            since: Instant::now(),
        }));
    }

    pub(super) fn set_pause(next: usize, pause: Duration) {
        overlay::set_stage(Stage::Pause {
            next,
            until: Instant::now() + pause,
        });
    }

    pub(super) fn set_preparing(index: usize) {
        overlay::set_stage(Stage::Preparing { index });
    }

    pub(super) fn set_flying(index: usize) {
        overlay::set_stage(Stage::Flying { index });
    }

    pub(super) fn set_writing(index: usize) {
        overlay::set_stage(Stage::Writing { index });
    }

    pub(super) fn overlay_record(run_id: u64) -> Option<OverlayRecord> {
        overlay::record(run_id)
    }

    pub(super) fn ensure_overlay_hidden() {
        overlay::ensure_hidden();
    }

    /// After a failed setup the hotkey still answers: the failure sound, a log
    /// line and the overlay's failure panel, so a press is never silent.
    pub(super) fn inactive_loop(hotkey: &mut Hotkey, key_name: &str, beep_on: bool, why: &str) {
        while !STOP.load(Ordering::Relaxed) {
            if hotkey.pressed() {
                warn!("{key_name} ignored: BenchFlight is off for this session ({why})");
                log::flush();
                set_failed(why);
                beep_fail(beep_on);
            }
            sleep(Duration::from_millis(50));
        }
    }

    /// Sleeps `d` during the image search, answering the hotkey: the game build
    /// is not found yet, so a press gets the failure sound, a log line and the
    /// overlay's notice instead of silence.
    pub(super) fn sleep_answering(
        d: Duration,
        hotkey: &mut Hotkey,
        key_name: &str,
        beep_on: bool,
        waited_s: f64,
        wait_s: f64,
    ) {
        let end = Instant::now() + d;
        loop {
            if hotkey.pressed() {
                let limit = if wait_s > 0.0 {
                    format!(" (gives up after {wait_s:.0} s)")
                } else {
                    String::new()
                };
                warn!(
                    "{key_name} ignored: still looking for title build {} after {waited_s:.0} s{limit}",
                    title::BUILD_NAME
                );
                log::flush();
                notice(format!(
                    "{key_name}: still looking for game build {} ({waited_s:.0} s){limit}",
                    title::BUILD_NAME
                ));
                beep_fail(beep_on);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || STOP.load(Ordering::Relaxed) {
                return;
            }
            sleep(left.min(Duration::from_millis(50)));
        }
    }

    /// The measured runs of a series as the overlay sums them up at its end.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub(super) struct Tally {
        pub(super) measured: usize,
        pub(super) valid: usize,
        /// Means over the valid measured runs (as the series summary takes them).
        pub(super) avg_fps: Option<f64>,
        pub(super) low_1pct_fps: Option<f64>,
    }

    impl Tally {
        pub(super) fn of(docs: &[(String, Value)]) -> Self {
            let measured: Vec<&Value> = docs
                .iter()
                .map(|(_, d)| d)
                .filter(|d| d["is_warmup_run"] != Value::Bool(true))
                .collect();
            let valid: Vec<&Value> = measured
                .iter()
                .copied()
                .filter(|d| d["valid"] == Value::Bool(true))
                .collect();
            let mean = |key: &str| {
                let v: Vec<f64> = valid.iter().filter_map(|d| d[key].as_f64()).collect();
                (!v.is_empty() && v.len() == valid.len())
                    .then(|| v.iter().sum::<f64>() / v.len() as f64)
            };
            Self {
                measured: measured.len(),
                valid: valid.len(),
                avg_fps: mean("avg_fps"),
                low_1pct_fps: mean("low_1pct_avg_fps"),
            }
        }

        /// What the overlay says at the end of the series.
        pub(super) fn outcome(
            &self,
            ok: bool,
            cancelled: bool,
            files_ok: bool,
            folder: &str,
        ) -> Outcome {
            let (tone, headline, detail) = if !files_ok {
                (
                    Tone::Bad,
                    "A file of the series was not written".to_owned(),
                    "Details: BenchFlight.log".to_owned(),
                )
            } else if cancelled {
                (
                    Tone::Warn,
                    "Series cancelled".to_owned(),
                    format!("{} measured run(s) written · {folder}", self.measured),
                )
            } else if ok {
                let headline = match (self.avg_fps, self.low_1pct_fps) {
                    (Some(a), Some(l)) => format!("Done! Avg {a:.1} FPS · 1% Low {l:.1}"),
                    _ => "Done! Prewarm run written".to_owned(),
                };
                (
                    Tone::Good,
                    headline,
                    format!("{} valid run(s) · saved to {folder}", self.valid),
                )
            } else {
                (
                    Tone::Bad,
                    format!(
                        "Finished: {} of {} measured runs valid",
                        self.valid, self.measured
                    ),
                    "Invalid runs are left out of the summary · details: BenchFlight.log"
                        .to_owned(),
                )
            };
            Outcome {
                tone,
                headline,
                detail,
                since: Instant::now(),
            }
        }

        pub(super) fn finish(self, ok: bool, cancelled: bool, files_ok: bool, folder: &str) {
            overlay::set_stage(Stage::Finished(
                self.outcome(ok, cancelled, files_ok, folder),
            ));
        }
    }
}

#[cfg(not(feature = "interactive"))]
mod ui {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use benchflight_model::config::{Config, OverlayMode};
    use benchflight_model::report::OverlayRecord;
    use serde_json::Value;

    use super::{Context, STOP, sleep};

    pub(super) struct Hotkey;

    impl Hotkey {
        pub(super) fn new(_vk: u16) -> Self {
            Self
        }

        pub(super) fn pressed(&mut self) -> bool {
            false
        }
    }

    pub(super) fn beep_start(_on: bool) {}
    pub(super) fn beep_fail(_on: bool) {}
    pub(super) fn beep_result(_on: bool, _ok: bool) {}

    pub(super) fn start_overlay(_mode: OverlayMode) -> Option<String> {
        None
    }

    pub(super) fn set_failed(_reason: &str) {}
    pub(super) fn set_session_view(_ctx: &Context, _c: &Config) {}
    pub(super) fn set_waiting(_startup: bool) {}
    pub(super) fn warn_panel(_msg: impl Into<String>) {}
    pub(super) fn clear_series_notices() {}
    pub(super) fn set_folder_failed() {}
    pub(super) fn set_pause(_next: usize, _pause: Duration) {}
    pub(super) fn set_preparing(_index: usize) {}
    pub(super) fn set_flying(_index: usize) {}
    pub(super) fn set_writing(_index: usize) {}

    pub(super) fn overlay_record(_run_id: u64) -> Option<OverlayRecord> {
        Some(OverlayRecord {
            mode: OverlayMode::Off,
            shown_while_measuring: false,
        })
    }

    pub(super) fn ensure_overlay_hidden() {}

    pub(super) fn inactive_loop(_hotkey: &mut Hotkey, _key_name: &str, _beep_on: bool, _why: &str) {
    }

    pub(super) fn sleep_answering(
        d: Duration,
        _hotkey: &mut Hotkey,
        _key_name: &str,
        _beep_on: bool,
        _waited_s: f64,
        _wait_s: f64,
    ) {
        let end = Instant::now() + d;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() || STOP.load(Ordering::Relaxed) {
                return;
            }
            sleep(left.min(Duration::from_millis(50)));
        }
    }

    pub(super) struct Tally;

    impl Tally {
        pub(super) fn of(_docs: &[(String, Value)]) -> Self {
            Self
        }

        pub(super) fn finish(self, _ok: bool, _cancelled: bool, _files_ok: bool, _folder: &str) {}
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

/// The mapped callback can beat the worker. Both must see the same effective
/// session even if the ini or environment changes during title mapping.
pub(crate) fn session_config() -> &'static (Config, Vec<String>) {
    static SESSION: std::sync::OnceLock<(Config, Vec<String>)> = std::sync::OnceLock::new();
    SESSION.get_or_init(|| {
        let mut warnings = Vec::new();
        let mut config = load_config(&Paths::detect().ini, &mut warnings);
        config.apply_env(|k| std::env::var(k).ok(), &mut warnings);
        #[cfg(not(feature = "interactive"))]
        if !config.auto_start {
            warnings.push("headless build: auto_start enabled automatically".into());
            config.auto_start = true;
        }
        if boot::unattended(&config)
            && let Err(e) = boot::register(&boot::DirectBoot)
        {
            warnings.push(format!("direct boot not registered: {e}"));
        }
        (config, warnings)
    })
}

/// Entry of the worker thread.
pub fn run() {
    log::install_panic_hook();
    crate::mark_runner_loaded("load-time thread\n");
    let paths = Paths::detect();
    // No fallback elsewhere: with its folder not writable the session is
    // not logged (BenchFlight writes nothing outside its own folder).
    let _ = log::open(&paths.log);
    info!(
        "==================== session {} ====================",
        now_utc_ms()
    );
    info!(
        "BenchFlight {MOD_VERSION} (GPL-3.0-or-later) loaded as {}",
        file_name_of(&paths.module)
    );
    let (config, warnings) = session_config().clone();
    for w in &warnings {
        warn!("{w}");
    }
    // The overlay comes up before the setup, so it can show a failed setup
    // too. It stays hidden until there is something to show.
    let overlay_note = ui::start_overlay(config.overlay);
    log::flush();
    // Only a harness run ends the process: an interactive session with a
    // leftover `exit_after_run` keeps playing when BenchFlight cannot start.
    let exit_on_fail = boot::unattended(&config);
    let mut hotkey = ui::Hotkey::new(config.hotkey_vk);
    let (key_name, beep_on) = (config.hotkey_name.clone(), config.beep);
    match setup(paths, config, warnings, &mut hotkey) {
        Ok((mut ctx, rt)) => {
            ctx.notes.extend(overlay_note);
            main_loop(&mut ctx, rt, &mut hotkey);
        }
        Err(e) => {
            error!("setup failed: {e}");
            error!("BenchFlight setup stopped");
            log::flush();
            ui::set_failed(&e);
            ui::beep_fail(beep_on);
            if exit_on_fail {
                exit_process(EXIT_SETUP_FAILED);
            }
            ui::inactive_loop(&mut hotkey, &key_name, beep_on, &e);
        }
    }
    log::flush();
}

fn setup(
    paths: Paths,
    config: Config,
    warnings: Vec<String>,
    hotkey: &mut ui::Hotkey,
) -> Result<(Context, &'static Runtime), String> {
    let mut notes: Vec<String> = warnings.iter().map(|w| format!("config: {w}")).collect();
    let passes = load_routes(&paths.root, &config)?;
    let route = passes[0].clone();
    if passes.len() > 1 || is_track(&config) {
        info!(
            "track {}: {} pass(es)",
            config.route.display(),
            passes.len()
        );
    } else if let Some(n) = &route.note {
        warn!("{n}");
        notes.push(n.clone());
    }
    for d in &route.route.ignored {
        info!("route directive ignored (Legend-only): {d}");
    }
    let env = effective_env(&config, &route.route);
    info!(
        "route {} ({}, {:.0} m, {:.1} km/h, {} s, warm-up {} s), time {}, weather {}, depth of field {}",
        route.route.name,
        config.route.display(),
        route.length_m,
        route.route.speed_mps(route.length_m) * 3.6,
        route.route.duration_s,
        route.route.warmup_s,
        env.time.map_or_else(
            || "as the title has it".to_owned(),
            |(h, m)| format!("{h:02}:{m:02}")
        ),
        env.weather.as_deref().unwrap_or("as the title has it"),
        if env.disable_dof {
            "off"
        } else {
            "as the title has it"
        }
    );
    let dxgi = Dxgi::open();
    let host_name = paths
        .host_exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let system = sysinfo::collect(dxgi.as_ref(), &host_name);
    info!(
        "system: {} {} | {} ({} threads) | {} MiB | {}",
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
    info!("sha256 of {}: {mod_sha256}", file_name_of(&paths.module));
    log::flush();

    let (prep, effective_source) = if let Some(existing) = boot::prepared() {
        let prep = existing?;
        let src = prep.check.image.source;
        (prep, src)
    } else {
        let module_handle = || {
            // SAFETY: plain query; may legitimately return NULL.
            let h = unsafe {
                windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null())
            };
            (!h.is_null()).then_some(h as usize)
        };
        let started = Instant::now();
        let img = image::wait_for_image(
            &Process,
            crate::port_base_hint,
            module_handle,
            config.image_wait_s,
            || STOP.load(Ordering::Relaxed),
            || started.elapsed().as_secs_f64(),
            |d| {
                log::flush();
                let waited = started.elapsed().as_secs_f64();
                ui::sleep_answering(
                    d,
                    hotkey,
                    &config.hotkey_name,
                    config.beep,
                    waited,
                    config.image_wait_s,
                );
            },
            |s| info!("{s}"),
        )?;
        // Give the port first chance to patch. After a rejected callback
        // there may never be a thread whose start address is in the image.
        if boot::active().is_some() {
            let size = title::PE_SIZE_OF_IMAGE as usize;
            let title_running = || {
                boot::title_code_running(img.base, size)
                    || crate::hook::any_thread_rip_in(img.base, size)
            };
            // Ports without a mapped-title callback (#68): gate the entry
            // point while the title has not started, so the direct boot still
            // runs before its first instruction.
            if crate::PORT_WILL_CALL.load(Ordering::Acquire) {
                info!(
                    "boot (entry_gate): not set: callback-only mode, waiting for the port's call"
                );
            } else if !crate::CALLBACK_FINISHED.load(Ordering::Acquire)
                && boot::prepared().is_none()
            {
                if title_running() {
                    info!("boot (entry_gate): not set: title code already running");
                } else {
                    match crate::entry_gate::install(img) {
                        Ok(()) => info!("boot (entry_gate): gate set on the title's entry point"),
                        Err(e) => warn!("boot (entry_gate): not set: {e}"),
                    }
                }
            }
            let mut polls = 0u32;
            while !crate::CALLBACK_FINISHED.load(Ordering::Acquire)
                && boot::prepared().is_none()
                && !crate::entry_gate::done()
                && !(polls.is_multiple_of(10) && title_running())
            {
                polls = polls.wrapping_add(1);
                if STOP.load(Ordering::Relaxed) {
                    return Err("stopped while waiting for title code to start".to_owned());
                }
                if config.image_wait_s > 0.0
                    && started.elapsed().as_secs_f64() >= config.image_wait_s
                {
                    return Err(format!(
                        "timed out after {} s waiting for title code to start",
                        config.image_wait_s
                    ));
                }
                sleep(Duration::from_millis(1));
            }
        }
        let prep = boot::claim_discovered(img, BootTiming::WorkerFallback)?;
        let src = prep.check.image.source;
        (prep, src)
    };
    let check: &BuildCheck = &prep.check;
    let img = check.image;
    info!(
        "title image at {:#x} (found via {}), build {} verification: {}",
        img.base,
        effective_source.name(),
        title::BUILD_NAME,
        if check.verified() { "passed" } else { "FAILED" }
    );
    if !check.verified() {
        return Err(format!(
            "build check failed: {}",
            check.problems().join("; ")
        ));
    }
    for n in &prep.notes {
        info!("{n}");
        notes.push(n.clone());
    }
    log::flush();
    // Named only now: a process that is not the title is never named.
    info!("host {host_name}, sha256 {port_sha256}");
    let settings = Reader::new(check);
    match &settings {
        Ok(_) => info!(
            "settings reader on: all {} settings sites match",
            title::settings::SITES.len()
        ),
        Err(e) => warn!("{e}: every run records its settings as unavailable"),
    }
    if check.startup_ready() {
        info!(
            "start-up scripts: all {} start-up sites match (ended in harness mode with exit, otherwise noted in every run that starts while they run)",
            title::startup::SITES.len()
        );
    } else {
        warn!(
            "start-up scripts: not handled ({}); the title's story introduction is neither ended nor noted: while it runs the title renders a much lighter scene, and it can take the player over during a player flight",
            check.startup_problems().join("; ")
        );
    }
    if !crate::module_pinned() {
        return Err("BenchFlight.asi could not be pinned in memory, so no hook is installed (an unload would leave the title jumping into freed code)".into());
    }
    // SAFETY: the image and every site were verified just above; the
    // start-up entries only if their own sites and globals checked out.
    let title_access = unsafe { crate::game::Title::new(img.base, check.startup_ready()) };
    let rt = runtime::init(title_access)?;
    for (site, cb) in [
        (
            title::SCR_THREAD_UPDATE_ALL,
            runtime::on_script_tick as crate::hook::Callback,
        ),
        (
            title::COMMIT_RENDERED_FRAME,
            runtime::on_commit_frame as crate::hook::Callback,
        ),
    ] {
        // SAFETY: verified entry of the verified image; callbacks are static
        // functions of this pinned module.
        let h =
            unsafe { crate::hook::install(img.base + site.rva, site.bytes, cb) }.map_err(|e| {
                // A hook installed before stays in place (the detour cannot be
                // removed safely) but its callback returns at once from now on.
                rt.disabled.store(true, Ordering::SeqCst);
                format!(
                    "cannot hook {}: {e} (any hook installed before is inert)",
                    site.name
                )
            })?;
        info!(
            "hooked {} at {:#x} (thunk {:#x}, {} bytes, unwind data {})",
            site.name,
            h.target,
            h.thunk,
            h.stolen,
            if h.unwind_registered {
                "registered"
            } else {
                "NOT registered"
            }
        );
    }
    let mut sites = check.site_list();
    for s in &prep.boot_sites {
        let name = if s.name.starts_with("boot:") {
            s.name.to_owned()
        } else {
            format!("boot:{}", s.name)
        };
        sites.push((name, s.state.describe()));
    }
    let build = BuildInfo {
        title_build: title::BUILD_NAME.to_owned(),
        verified: true,
        image_base: img.base as u64,
        base_source: effective_source.name().to_owned(),
        pe_timestamp: img.pe.map(|p| p.timestamp),
        sites,
    };
    let ctx = Context {
        config,
        paths,
        route,
        passes,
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

fn main_loop(ctx: &mut Context, rt: &'static Runtime, hotkey: &mut ui::Hotkey) {
    let c = ctx.config.clone();
    ui::set_session_view(ctx, &c);
    if c.auto_start {
        // Only a session that ends with its series loses the title's story
        // introduction (see `crate::startup`).
        let skip = c.exit_after_run && rt.title.startup_available();
        if skip {
            rt.request_startup_skip();
        } else if !c.exit_after_run {
            info!("harness mode without exit: the title's start-up scripts are left running");
        }
        info!(
            "harness mode: waiting for a live world{}, then {} s settle time",
            if skip {
                " and the end of the title's start-up scripts"
            } else {
                ""
            },
            c.auto_start_delay_s
        );
        ui::set_waiting(skip);
        // No limit of its own: the outer harness's timeout ends a session
        // whose world never comes up; the log says how long it waited.
        let mut live_since: Option<Instant> = None;
        let waiting = Instant::now();
        let mut next_note = 60u64;
        loop {
            if STOP.load(Ordering::Relaxed) {
                return;
            }
            if rt.script_faulted() || rt.frame_faulted() {
                error!("harness mode: a hook faulted before the series could start; aborting wait");
                log::flush();
                if c.exit_after_run {
                    exit_process(EXIT_INVALID_RUN);
                }
                return;
            }
            let flags = rt.title.live();
            let live = flags.world_live();
            let started = !skip || rt.startup_done();
            if waiting.elapsed().as_secs() >= next_note {
                if live {
                    info!(
                        "harness mode: still waiting for the title's start-up scripts to end ({next_note} s)"
                    );
                } else {
                    info!(
                        "harness mode: still waiting for a live world ({next_note} s): sys_pause {:#x}, user {}, menu {}, front end {}, player {}",
                        flags.sys_pause,
                        flags.user_pause,
                        flags.menu_pause,
                        flags.frontend,
                        if crate::mem::ptr_ok(flags.player) {
                            "present"
                        } else {
                            "absent"
                        }
                    );
                }
                next_note += 60;
            }
            log::flush();
            if live && started {
                let since = *live_since.get_or_insert_with(Instant::now);
                if since.elapsed().as_secs_f64() >= c.auto_start_delay_s {
                    break;
                }
            } else {
                live_since = None;
            }
            sleep(Duration::from_millis(100));
        }
        if skip {
            let outcome = rt
                .script
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .startup_outcome();
            if let Some(o) = outcome {
                // Every run document of the series says how it started.
                ctx.notes.push(o.note());
            }
        }
        let ok = run_passes(ctx, rt, hotkey);
        if c.exit_after_run {
            exit_process(if ok { EXIT_OK } else { EXIT_INVALID_RUN });
        }
    }
    #[cfg(feature = "interactive")]
    {
        if !c.auto_start {
            info!(
                "ready: press {} in game to start a series, again to cancel",
                c.hotkey_name
            );
            ui::set_ready();
        }
        loop {
            if STOP.load(Ordering::Relaxed) {
                return;
            }
            log::flush();
            if hotkey.pressed() {
                if let Some(why) = runtime_fault(rt) {
                    warn!(
                        "{} ignored: {why}; restart the game to benchmark again",
                        c.hotkey_name
                    );
                    ui::notice(format!(
                        "{} ignored: BenchFlight stopped after an internal error · restart the game",
                        c.hotkey_name
                    ));
                    ui::beep_fail(c.beep);
                } else if rt.title.live().world_live() {
                    run_passes(ctx, rt, hotkey);
                } else {
                    warn!(
                        "{} ignored: the world is not live (menu, pause or loading)",
                        c.hotkey_name
                    );
                    ui::notice(format!(
                        "{} ignored: not in the game world (menu, pause or loading)",
                        c.hotkey_name
                    ));
                    ui::beep_fail(c.beep);
                }
            }
            sleep(Duration::from_millis(50));
        }
    }
}

/// Flies every pass of the session, one series each, in order. A track
/// pass's note goes into the documents of its own series only.
fn run_passes(ctx: &mut Context, rt: &'static Runtime, hotkey: &mut ui::Hotkey) -> bool {
    // A one-pass track still goes through the loop: its pass note (track and
    // part hashes) belongs in its documents.
    if ctx.passes.len() <= 1 && !is_track(&ctx.config) {
        return run_series(ctx, rt, hotkey);
    }
    let mut ok = true;
    let count = ctx.passes.len();
    // A launcher-named series folder (BENCHFLIGHT_SERIES_DIR) gets one
    // subfolder per pass, so a pass never overwrites another's documents.
    let base_dir = ctx.config.series_dir.clone().filter(|_| count > 1);
    for i in 0..count {
        if STOP.load(Ordering::Relaxed) || runtime_fault(rt).is_some() {
            return false;
        }
        let pass = ctx.passes[i].clone();
        ctx.env = effective_env(&ctx.config, &pass.route);
        let kept = ctx.notes.len();
        if let Some(n) = &pass.note {
            info!("{n}");
            ctx.notes.push(n.clone());
        }
        if let Some(base) = &base_dir {
            ctx.config.series_dir =
                Some(base.join(format!("pass_{:02}_{}", i + 1, pass.route.name)));
        }
        ctx.route = pass;
        ui::set_session_view(ctx, &ctx.config);
        ok &= run_series(ctx, rt, hotkey);
        ctx.notes.truncate(kept);
        // A failed or cancelled pass ends the track, interactive mode included.
        if !ok {
            warn!(
                "track: pass {}/{count} failed or was cancelled; the remaining passes are not flown",
                i + 1
            );
            break;
        }
    }
    ctx.config.series_dir = base_dir.or(ctx.config.series_dir.take());
    ok
}

/// Why no new run may start in this session (a hook was disabled after an
/// internal error), `None` if the hooks work.
pub(crate) fn runtime_fault(rt: &Runtime) -> Option<&'static str> {
    if rt.frame_faulted() {
        Some("the camera hook was disabled after an internal error (see the PANIC line in the log)")
    } else if rt.script_faulted() {
        Some("the script hook was disabled after an internal error (see the PANIC line in the log)")
    } else {
        None
    }
}

/// Skip reasons after which the rest of a series cannot succeed.
const FATAL_SKIPS: [&str; 2] = [reasons::INTERNAL_ERROR, reasons::PREVIOUS_RUN_NOT_RESTORED];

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

/// Flies the run plan; `true` if every measured run is valid and every file
/// of the series was written (a process that flies only the prewarm run of
/// the runner's fresh-process mode: if that run is valid).
fn run_series(ctx: &Context, rt: &'static Runtime, hotkey: &mut ui::Hotkey) -> bool {
    let c = &ctx.config;
    let started = now_utc();
    let folder = match &c.series_dir {
        // The runner's fresh-process mode: the processes of one series share
        // the folder the runner named.
        Some(d) => std::fs::create_dir_all(d).map(|()| (series_id_of_folder(d), d.clone())),
        None => new_series_folder(
            &c.resolve(&ctx.paths.root, &c.output_dir),
            &series_folder_name(&started, &ctx.route.route.name, &c.label),
        ),
    };
    ui::clear_series_notices();
    let (series_id, dir) = match folder {
        Ok(f) => f,
        Err(e) => {
            error!("cannot create the series folder: {e}");
            ui::set_folder_failed();
            ui::beep_fail(c.beep);
            return false;
        }
    };
    // Every file of the series must be written for the series to pass.
    let mut files_ok = true;
    let metrics_dir = match prepare_metrics_dir(&dir) {
        Ok(m) => Some(m),
        Err(e) => {
            error!("cannot create the collector folder: {e}");
            files_ok = false;
            None
        }
    };
    if let Err(e) = write_atomic(&dir.join(&ctx.route.file_name), &ctx.route.bytes) {
        error!("cannot copy the route file into the series folder: {e}");
        files_ok = false;
    }
    let plan = c.run_plan();
    let measures = plan.iter().any(|k| *k != RunKind::Prewarm);
    info!(
        "series {series_id}: {} run(s) ({} prewarm + {} measured) into {}",
        plan.len(),
        c.warmup_runs_effective(),
        c.measured_runs,
        shown_dir(&dir, &ctx.paths.root)
    );
    // The prewarm run the measured runs follow: this session's, or in the
    // runner's fresh-process mode the prewarm.json already in the folder.
    let mut prewarm = if plan.contains(&RunKind::Prewarm) {
        None
    } else {
        folder_prewarm(ctx, &dir)
    };
    let mut docs: Vec<(String, Value)> = Vec::new();
    let mut all_valid = true;
    let mut cancelled = false;
    // Set by any press of the hotkey during the series, whatever phase the
    // engine is in: the series stops after the run in flight.
    let mut cancel = false;
    for (i, kind) in plan.iter().copied().enumerate() {
        if i > 0 {
            let pause = Duration::from_secs_f64(c.between_runs_pause_s.max(0.0));
            ui::set_pause(i, pause);
            if !pause_between(c.between_runs_pause_s, hotkey) {
                info!("series cancelled during the pause");
                cancelled = true;
                break;
            }
        }
        let run_started = now_utc();
        let flown = fly(ctx, rt, &dir, kind, i, hotkey, &mut cancel);
        ui::set_writing(i);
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
        let user_abort = reason.as_deref() == Some(reasons::USER_ABORT);
        let fatal = reason.as_deref().is_some_and(|r| FATAL_SKIPS.contains(&r));
        if decides_outcome(kind, measures) {
            all_valid &= result.valid();
        }
        let mut extras = flight.extras;
        if kind != RunKind::Prewarm {
            extras.settings.prewarm = prewarm.clone();
        }
        extras.metrics_dir.clone_from(&metrics_dir);
        match ctx.write_run(&dir, result, extras, &series_id, &run_started) {
            Ok((file, doc)) => {
                if let Err(problems) = validate_run(&doc) {
                    error!(
                        "{}: schema self-check failed ({}); series cannot exit clean",
                        kind.stem(),
                        problems.join("; ")
                    );
                    files_ok = false;
                }
                if kind == RunKind::Prewarm {
                    prewarm = prewarm_ref(ctx, &file, &doc, PrewarmRef::THIS_SESSION);
                }
                info!(
                    "{}: {} | frames {} | avg {} fps | {} | background {} | settings {} | written {file}",
                    kind.stem(),
                    if result.valid() {
                        "VALID".to_owned()
                    } else {
                        format!("INVALID ({})", reason.as_deref().unwrap_or("?"))
                    },
                    result.frames.len(),
                    doc["avg_fps"]
                        .as_f64()
                        .map_or("-".into(), |v| format!("{v:.1}")),
                    doc.get("frame_generation")
                        .and_then(FrameGenCheck::from_json)
                        .map_or("FG:?".into(), |f| f.describe()),
                    doc.get("background").filter(|b| !b.is_null()).map_or(
                        "n/a".into(),
                        benchflight_model::background::verdict_from_json
                    ),
                    benchflight_model::settings::seal_of(&doc).unwrap_or("n/a"),
                );
                docs.push((file, doc));
            }
            Err(e) => {
                error!("{e}");
                files_ok = false;
            }
        }
        if let Some(r) = &result.restore {
            info!("{}: {}", kind.stem(), restore_text(r));
        }
        for n in &result.notes {
            info!("{}: note: {n}", kind.stem());
        }
        log::flush();
        // A press while the files were written counts too.
        cancel |= hotkey.pressed();
        if user_abort || cancel {
            cancelled = true;
            break;
        }
        if fatal {
            error!(
                "series aborted: {} cannot succeed after {}",
                kind.stem(),
                reason.as_deref().unwrap_or("?")
            );
            cancelled = true;
            break;
        }
    }
    let tally = ui::Tally::of(&docs);
    files_ok &= write_series_files(
        ctx,
        &dir,
        metrics_dir.as_deref(),
        &series_id,
        docs,
        cancelled,
    );
    let ok = all_valid && files_ok && !cancelled;
    if !files_ok {
        error!("a file of the series was not written: the series does not pass");
    }
    tally.finish(ok, cancelled, files_ok, &shown_dir(&dir, &ctx.paths.root));
    ui::beep_result(c.beep, ok);
    log::flush();
    ok
}

/// Whether a run's validity decides the series' outcome (and the exit
/// code): every measured run, and the prewarm run of a process that flies
/// nothing else (the runner's fresh-process mode).
fn decides_outcome(kind: RunKind, plan_measures: bool) -> bool {
    kind != RunKind::Prewarm || !plan_measures
}

/// `player back (0.00 m from where it stood), environment restored`, ...
fn restore_text(r: &RestoreAck) -> String {
    let player = match (r.player, r.error_m) {
        (None, _) => "player not moved".to_owned(),
        (Some(true), Some(e)) => format!("player back ({e:.2} m from where it stood)"),
        (Some(true), None) => "player back".to_owned(),
        (Some(false), _) => "player NOT restored".to_owned(),
    };
    let env = match r.environment {
        None => "environment not changed",
        Some(true) => "environment restored",
        Some(false) => "environment did NOT read back the saved values",
    };
    format!("{player}, {env}")
}

/// `series_summary.json/.txt` and `report.html` of a series folder: over
/// this session's runs, or in the runner's fresh-process mode over every
/// run file in the folder (the runs of the earlier processes included, so
/// the last process leaves the summary of the whole series). `false` if a
/// file could not be written.
fn write_series_files(
    ctx: &Context,
    dir: &Path,
    metrics_dir: Option<&Path>,
    series_id: &str,
    own: Vec<(String, Value)>,
    cancelled: bool,
) -> bool {
    let c = &ctx.config;
    let mut notes = Vec::new();
    let own_had_runs = !own.is_empty();
    let docs = if c.series_dir.is_some() {
        let (docs, problems) = folder_docs(dir);
        for p in &problems {
            warn!("{p}");
        }
        notes.extend(problems);
        docs
    } else {
        own
    };
    if docs.is_empty() {
        return notes.is_empty() && !own_had_runs;
    }
    if cancelled {
        notes.push("series cancelled before all planned runs were flown".to_owned());
    }
    let mut ok = true;
    match write_series(dir, &docs, c.series_runs.unwrap_or(c.measured_runs), notes) {
        Ok(sum) => info!(
            "series summary written: {}",
            series::series_txt(&sum).lines().next().unwrap_or("")
        ),
        Err(e) => {
            error!("{e}");
            ok = false;
        }
    }
    let group = if c.label.is_empty() {
        series_id
    } else {
        c.label.as_str()
    };
    match write_report_with_metrics(dir, metrics_dir, &docs, group, &ctx.route.file_name) {
        Ok(chk) => {
            info!(
                "report.html written: {} of {} run(s) pass the verifier ({} series problem(s))",
                chk.verified, chk.total, chk.series_problems
            );
            if !chk.all_passed() {
                error!(
                    "self-verification failed: {}/{} run(s) verified, {} series problem(s): series does not pass",
                    chk.verified, chk.total, chk.series_problems
                );
                ok = false;
            }
        }
        Err(e) => {
            error!("report.html not written: {e}");
            ok = false;
        }
    }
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
        .map_err(|e| {
            warn!("{file} in the series folder is not JSON ({e}): runs are not rated against it")
        })
        .ok()?;
    let found = prewarm_ref(ctx, &file, &doc, PrewarmRef::SERIES_FOLDER);
    if found.is_some() {
        info!("measured runs follow {file} of the series folder");
    }
    found
}

/// The settings in effect now, decoded; the status text on failure.
fn read_settings(
    reader: &Result<Reader, String>,
    m: &impl image::Memory,
) -> Result<Snapshot, String> {
    let reader = reader.as_ref().map_err(|e| format!("unavailable: {e}"))?;
    let raw = reader
        .read(m, sleep)
        .map_err(|e| format!("read failed: {e}"))?;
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
            start: self
                .start
                .unwrap_or_else(|| missing("the run never reached its measurement")),
            end: self
                .end
                .unwrap_or_else(|| missing("the end of the measurement was not seen")),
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
        story_intro: None,
        measure_start_qpc: None,
        measure_end_qpc: None,
        checkpoint_qpcs: Vec::new(),
    }
}

/// Waits between runs; `false` if the user cancelled or BenchFlight stops.
fn pause_between(seconds: f64, hotkey: &mut ui::Hotkey) -> bool {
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
        let thread = std::thread::Builder::new()
            .name("benchflight-sampler".into())
            .spawn(move || {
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
fn frame_generation_check(
    trace: &Result<PresentTrace, TraceError>,
    result: &RunResult,
) -> FrameGenCheck {
    let trace = match trace {
        Ok(t) => t,
        Err(e) => return FrameGenCheck::unavailable(e.status()),
    };
    let (Some(start), Some(end)) = (result.measure_start_qpc, result.measure_end_qpc) else {
        return FrameGenCheck::unavailable("no measured window");
    };
    let c = trace.count(start as i64, end as i64, PRESENT_COUNT_WAIT);
    let foreign = trace.foreign_events();
    if foreign > 0 {
        warn!(
            "frame-generation check: {foreign} events of other processes passed the process filter (dropped unread)"
        );
    }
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
fn fly(
    ctx: &Context,
    rt: &'static Runtime,
    dir: &Path,
    kind: RunKind,
    index: usize,
    hotkey: &mut ui::Hotkey,
    cancel: &mut bool,
) -> Flown {
    let c = &ctx.config;
    if let Some(why) = runtime_fault(rt) {
        error!("{}: not flown: {why}", kind.stem());
        return Flown::Skipped(reasons::INTERNAL_ERROR.into());
    }
    ui::set_preparing(index);
    // A restore left over from a watchdog-ended run must happen first.
    let t0 = Instant::now();
    let late = rt.status().restore_pending;
    if late {
        info!(
            "{}: waiting for the restore of the previous run",
            kind.stem()
        );
    }
    while rt.status().restore_pending {
        if STOP.load(Ordering::Relaxed) {
            return Flown::Skipped(reasons::UNLOADED.into());
        }
        if let Some(why) = runtime_fault(rt) {
            error!(
                "{}: not flown while waiting for restore: {why}",
                kind.stem()
            );
            return Flown::Skipped(reasons::INTERNAL_ERROR.into());
        }
        if t0.elapsed().as_secs_f64() > WORLD_WAIT_S {
            return Flown::Skipped(reasons::PREVIOUS_RUN_NOT_RESTORED.into());
        }
        if hotkey.pressed() {
            *cancel = true;
            return Flown::Skipped(reasons::USER_ABORT.into());
        }
        log::flush();
        sleep(Duration::from_millis(100));
    }
    if late {
        match rt.with_engine(|e| e.late_restore()) {
            Some(r) => info!(
                "restore of the previous run, done late: {}",
                restore_text(&r)
            ),
            None => warn!("the late restore of the previous run gave no result"),
        }
    }
    let t0 = Instant::now();
    while !rt.title.live().world_live() {
        if let Some(why) = runtime_fault(rt) {
            error!("{}: not flown while waiting for world: {why}", kind.stem());
            return Flown::Skipped(reasons::INTERNAL_ERROR.into());
        }
        if t0.elapsed().as_secs_f64() > WORLD_WAIT_S || STOP.load(Ordering::Relaxed) {
            return Flown::Skipped(reasons::WORLD_NOT_LIVE.into());
        }
        if hotkey.pressed() {
            *cancel = true;
            return Flown::Skipped(reasons::USER_ABORT.into());
        }
        log::flush();
        sleep(Duration::from_millis(100));
    }

    // Prepared before the start: the plan (a copy of the route spline), the
    // adapter choice, the PDH query and the ETW session.
    let plan = ctx.plan(kind);
    let expected_snapshots = plan.snapshot_times_s.len();
    let telemetry = Sampler::new(ctx.dxgi.as_ref());
    let mut background = bg::Sampler::new(telemetry.adapter_identity());
    let trace = PresentTrace::start();
    if let Err(e) = &trace {
        warn!("frame-generation check: {}", e.status());
    }
    background.prime();
    if !pause_between(BASELINE.as_secs_f64(), hotkey) {
        if STOP.load(Ordering::Relaxed) {
            return Flown::Skipped(reasons::UNLOADED.into());
        }
        *cancel = true;
        return Flown::Skipped(reasons::USER_ABORT.into());
    }
    background.set_baseline();
    let before = background.baseline_verdict();
    if before == benchflight_model::background::CLEAN {
        info!("background before {}: {before}", kind.stem());
    } else {
        warn!(
            "background before {}: {before} (the run is flown anyway; its report gives the load)",
            kind.stem()
        );
        let verdict = before.split(' ').next().unwrap_or(&before);
        ui::warn_panel(format!("Background load before a run: {verdict}"));
    }
    match read_settings(&ctx.settings, &Process) {
        Ok(s) => {
            info!("settings before {}: {}", kind.stem(), s.label("FG:?"));
            if kind != RunKind::Prewarm && c.preset != Preset::Custom {
                match snapshot_problems(&s, c.preset).as_slice() {
                    [] => info!("preset {}: the settings in effect match it", c.preset.key()),
                    problems => {
                        warn!("preset {}: {}", c.preset.key(), problems.join("; "));
                        ui::warn_panel(format!(
                            "The settings differ from preset {}",
                            c.preset.key()
                        ));
                    }
                }
            }
        }
        Err(e) => warn!("settings before {}: not read ({e})", kind.stem()),
    }

    if let Some(why) = runtime_fault(rt) {
        error!("{}: not flown: {why}", kind.stem());
        return Flown::Skipped(reasons::INTERNAL_ERROR.into());
    }
    // The frame buffer is allocated here, before the engine lock is taken.
    let frames = plan.frame_buffer();
    let started = rt.with_engine(|e| e.start_with_buffer(plan, frames));
    let run_id = match started {
        Ok(s) => {
            // Freed here, outside the engine lock.
            drop(s.previous_plan);
            s.run_id
        }
        Err(e) => return Flown::Skipped(e.into()),
    };
    let first_flight = FLIGHTS.fetch_add(1, Ordering::Relaxed) == 0;
    if first_flight && kind != RunKind::Prewarm {
        warn!(
            "{}: first flight of this game process: the title's shader, pipeline and streaming caches start cold (warmup_runs = 1 flies a prewarm run first)",
            kind.stem()
        );
        ui::warn_panel("First flight of this game: caches start cold (no prewarm run)");
    }
    ui::set_flying(index);
    ui::beep_start(c.beep);
    info!(
        "{} started{} (hook calls so far: {} camera commits, {} script ticks)",
        kind.stem(),
        if kind == RunKind::Prewarm {
            " (prewarm, not measured)"
        } else {
            ""
        },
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
    let mut snapshot_items: Vec<SnapshotEntry> = Vec::new();
    let mut snapshot_failed: Option<String> = None;
    let mut last_snapshot_idx: Option<u32> = None;
    loop {
        sleep(POLL);
        log::flush();
        if hotkey.pressed() {
            // Sticky: also a press during the restore or the release ends
            // the series after this run.
            *cancel = true;
            info!("cancel requested");
            rt.with_engine(|e| e.cancel(reasons::USER_ABORT));
        }
        if STOP.load(Ordering::Relaxed) {
            rt.with_engine(|e| e.cancel(reasons::UNLOADED));
        }
        if let Some(why) = runtime_fault(rt) {
            error!("{}: hook fault during run: {why}", kind.stem());
            rt.with_engine(|e| e.force_finish(reasons::INTERNAL_ERROR));
        }
        let st = rt.status();
        if st.run_id != run_id {
            return Flown::Skipped(reasons::RUN_REPLACED.into());
        }
        settings.poll(st.phase == Phase::Measuring, || {
            read_settings(&ctx.settings, &Process)
        });
        if st.phase == Phase::Snapshots
            && st.snapshot_ready
            && let Some(idx) = st.snapshot_index
            && last_snapshot_idx != Some(idx)
        {
            last_snapshot_idx = Some(idx);
            ui::ensure_overlay_hidden();
            // Confirm the engine is still holding the exact same pose after
            // hiding the overlay (no timeout/cancel raced ahead).
            let still_holding = {
                let cur = rt.status();
                cur.run_id == run_id
                    && cur.phase == Phase::Snapshots
                    && cur.snapshot_index == Some(idx)
            };
            if still_holding {
                match crate::snapshot::capture_and_write(dir, &kind.stem(), idx, st.snapshot_t_s) {
                    Ok(entry) => {
                        // Reject if the pose timed out/changed mid-capture so
                        // we never seal pixels from a later pose under `idx`.
                        let still_same = {
                            let cur = rt.status();
                            cur.run_id == run_id
                                && cur.phase == Phase::Snapshots
                                && cur.snapshot_index == Some(idx)
                        };
                        if still_same {
                            info!(
                                "{}: snapshot {} captured ({}x{}, sha256 {}...)",
                                kind.stem(),
                                entry.file,
                                entry.width,
                                entry.height,
                                &entry.sha256[..12]
                            );
                            snapshot_items.push(entry);
                        } else {
                            let _ = std::fs::remove_file(dir.join(&entry.file));
                            warn!(
                                "{}: snapshot pose {idx} timed out mid-capture; discarding",
                                kind.stem()
                            );
                            if snapshot_failed.is_none() {
                                snapshot_failed = Some("pose timed out mid-capture".to_owned());
                            }
                        }
                    }
                    Err(why) => {
                        warn!("{}: snapshot pose {} skipped ({why})", kind.stem(), idx + 1);
                        if snapshot_failed.is_none() {
                            snapshot_failed = Some(why);
                        }
                    }
                }
            }
            rt.with_engine(|e| e.advance_snapshot(idx));
        }
        if st.frames_seen != last_frames {
            last_frames = st.frames_seen;
            last_progress = Instant::now();
        } else if st.phase.active() && last_progress.elapsed().as_secs_f64() > STALL_S {
            warn!("no engine frames for {STALL_S} s: ending the run");
            rt.with_engine(|e| e.force_finish(reasons::ENGINE_STALL));
            last_progress = Instant::now();
        }
        if st.phase == Phase::Measuring && st.route_t_s >= next_report {
            info!(
                "{}: {:.0} / {:.0} s",
                kind.stem(),
                st.route_t_s,
                st.duration_s
            );
            next_report += 10.0;
        }
        if !st.result_ready {
            continue;
        }
        let Some(result) = rt.with_engine(Engine::take_result) else {
            continue;
        };
        // A QPC / wall-clock pair taken now dates the measurement's origin.
        let (now_qpc, now_ms) = (runtime::qpc_now(), unix_ms());
        let measurement_start_utc = result
            .measure_start_qpc
            .and_then(|q0| utc_of_qpc(q0, now_qpc, rt.qpc_freq, now_ms));
        if let Some(t) = &measurement_start_utc {
            info!("{}: measurement started at {t} (UTC)", kind.stem());
        }
        match result.story_intro {
            Some(StoryIntro::Running) => {
                warn!(
                    "{}: the title's story introduction was running when it started (a much lighter scene: not comparable with runs without it)",
                    kind.stem()
                );
                if kind != RunKind::Prewarm {
                    ui::warn_panel("A run started during the story introduction: not comparable");
                }
            }
            Some(StoryIntro::Unknown) => warn!(
                "{}: whether the story introduction ran could not be read",
                kind.stem()
            ),
            Some(StoryIntro::NotRunning) => info!(
                "{}: the story introduction was not running at the start",
                kind.stem()
            ),
            None => {}
        }
        let qpc_window = result
            .measure_start_qpc
            .zip(result.measure_end_qpc)
            .filter(|&(s, e)| rt.qpc_freq > 0 && s <= e)
            .map(|(start_ticks, end_ticks)| QpcWindow {
                qpc_hz: rt.qpc_freq,
                start_ticks,
                end_ticks,
            });
        let (telemetry, background) =
            samplers.map_or_else(|| (Telemetry::default(), None), Samplers::finish);
        let frame_generation = frame_generation_check(&trace, &result);
        drop(trace);
        let settings = settings.record();
        for (edge, read) in [("start", &settings.start), ("end", &settings.end)] {
            if let Err(e) = read {
                warn!(
                    "{}: settings at the {edge} of the measurement: {e}",
                    kind.stem()
                );
            }
        }
        let upscalers = crate::upscaler::detect_loaded();
        info!("{}: upscalers {}", kind.stem(), upscalers.short());
        let snapshots = if !c.proof_screenshots || kind == RunKind::Prewarm {
            SnapshotsRecord::disabled()
        } else if cfg!(not(feature = "interactive"))
            || snapshot_failed.as_deref() == Some("headless_disabled")
        {
            SnapshotsRecord {
                enabled: true,
                status: "headless_disabled".to_owned(),
                items: Vec::new(),
            }
        } else if expected_snapshots > 0
            && snapshot_items.len() == expected_snapshots
            && snapshot_failed.is_none()
        {
            SnapshotsRecord {
                enabled: true,
                status: "ok".to_owned(),
                items: snapshot_items,
            }
        } else if !snapshot_items.is_empty() {
            SnapshotsRecord {
                enabled: true,
                status: "partial".to_owned(),
                items: snapshot_items,
            }
        } else {
            SnapshotsRecord {
                enabled: true,
                status: "unavailable".to_owned(),
                items: Vec::new(),
            }
        };
        return Flown::Result(Box::new(Flight {
            result,
            extras: Extras {
                telemetry,
                background,
                frame_generation,
                settings,
                first_flight_in_process: first_flight,
                measurement_start_utc,
                qpc_window,
                overlay: ui::overlay_record(run_id),
                metrics_dir: None,
                upscalers: Some(upscalers),
                snapshots: Some(snapshots),
            },
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::{FREQ, Sim, plan};
    use benchflight_model::config::OverlayMode;
    use benchflight_model::report::GpuInfo;
    use benchflight_model::verify;

    #[test]
    fn a_run_document_keeps_its_collector_totals_and_peaks() {
        let dir = temp_dir("j1-run-collectors");
        std::fs::create_dir_all(dir.join("metrics")).unwrap();
        // QPC at 10 MHz: the window is [1000 ns, 5000 ns).
        let window = QpcWindow {
            qpc_hz: 10_000_000,
            start_ticks: 10,
            end_ticks: 50,
        };
        std::fs::write(
            dir.join("metrics").join("vodka.jsonl"),
            "{\"metric\":\"render.dropped_draws\",\"value\":40,\"qpc_ns\":500}\n\
             {\"metric\":\"render.dropped_draws\",\"value\":42,\"qpc_ns\":1000}\n\
             {\"metric\":\"render.dropped_draws\",\"value\":49,\"qpc_ns\":4999}\n\
             {\"metric\":\"render.dropped_draws\",\"value\":60,\"qpc_ns\":5000}\n\
             {\"metric\":\"render.pending_pipelines\",\"value\":3,\"qpc_ns\":2000}\n\
             {\"metric\":\"render.pending_pipelines\",\"value\":11,\"qpc_ns\":3000}\n\
             {\"metric\":\"render.skipped_indirect\",\"value\":10,\"qpc_ns\":500}\n\
             {\"metric\":\"render.skipped_indirect\",\"value\":15,\"qpc_ns\":2000}\n\
             {\"metric\":\"render.reset\",\"value\":9,\"qpc_ns\":900}\n\
             {\"metric\":\"render.reset\",\"value\":2,\"qpc_ns\":2000}\n",
        )
        .unwrap();
        let got = run_collectors(&dir, None, Some(window));
        let find = |m: &str| got.iter().find(|s| s.metric == m).unwrap();
        let drops = find("render.dropped_draws");
        // Samples on `start` count, those on `end` belong to the next window.
        assert_eq!(
            (drops.samples, drops.first, drops.last, drops.delta),
            (2, 42.0, 49.0, Some(7.0))
        );
        // The baseline is the last sample at or before the start: drops before
        // the first in-window sample count.
        assert_eq!(find("render.skipped_indirect").delta, Some(5.0));
        // No baseline (a level sampled only inside), or a reset: no total.
        assert_eq!(find("render.pending_pipelines").delta, None);
        assert_eq!(find("render.reset").delta, None);
        assert_eq!(drops.to_run_json()["delta"], 7.0);
        assert!(find("render.reset").to_run_json()["delta"].is_null());
        // The collector folder given by the series wins over the series' own.
        let elsewhere = temp_dir("j1-run-collectors-launcher");
        std::fs::create_dir_all(&elsewhere).unwrap();
        assert!(run_collectors(&dir, Some(&elsewhere), Some(window)).is_empty());
        let _ = std::fs::remove_dir_all(&elsewhere);
        let pending = got
            .iter()
            .find(|m| m.metric == "render.pending_pipelines")
            .unwrap();
        assert_eq!(pending.max, 11.0);
        assert!(drops.to_run_json().get("series").is_none());
        assert!(run_collectors(&dir, None, None).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metrics_dir_is_the_launchers_or_the_series_own() {
        let series = Path::new("out").join("s1");
        assert_eq!(
            metrics_dir_for(&series, None),
            (series.join("metrics"), true)
        );
        assert_eq!(
            metrics_dir_for(&series, Some("  ")),
            (series.join("metrics"), true)
        );
        assert_eq!(
            metrics_dir_for(&series, Some(r"D:\run\metrics")),
            (PathBuf::from(r"D:\run\metrics"), false)
        );
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bf-worker-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_toml_track_loads_as_ordered_passes() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut c = Config {
            route: PathBuf::from(r"tracks\atlantic-day-night.toml"),
            ..Config::default()
        };
        let passes = load_routes(&repo, &c).unwrap();
        assert!(!passes.is_empty());
        for p in &passes {
            assert!(p.file_name.ends_with(".flight"));
            assert!(p.note.as_deref().unwrap().contains("track_sha256"));
            assert_eq!(p.sha256, sha256_hex(&p.bytes));
            assert!(p.spline.is_some());
        }
        c.route = PathBuf::from(r"tracks\virage-reference.toml");
        let reference = load_routes(&repo, &c).unwrap();
        assert!(
            reference.iter().any(|p| !p.route.camera_path.is_empty()),
            "recorded paths load"
        );
    }

    fn context(root: &Path, config: Config) -> Context {
        let route = load_route(root, &config).unwrap();
        Context {
            env: effective_env(&config, &route.route),
            paths: Paths::for_module(root.join("BenchFlight.asi"), root.join("Port.exe")),
            passes: vec![route.clone()],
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
        assert_eq!(
            p.ini,
            PathBuf::from(r"D:\Spiele\Größe 端末\mods\BenchFlight.ini")
        );
        assert_eq!(
            p.log,
            PathBuf::from(r"D:\Spiele\Größe 端末\mods\BenchFlight\BenchFlight.log")
        );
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
        assert_eq!(
            w[0],
            "BenchFlight.ini not found next to the .asi: using the built-in defaults"
        );
        // routes\city_60s.flight is not on disk: the built-in copy is flown.
        let r = load_route(&dir, &c).unwrap();
        assert_eq!(r.route.name, "city_60s");
        assert_eq!(r.sha256, sha256_hex(SHIPPED_ROUTES[0].1.as_bytes()));
        assert!(r.note.unwrap().contains("built-in copy"));
        // A custom route that is missing is an error, never silently replaced.
        let mut custom = c.clone();
        custom.route = PathBuf::from(r"routes\my_route.flight");
        // Named as configured, never by the absolute path.
        assert_eq!(
            load_route(&dir, &custom).unwrap_err(),
            r"route file not found: routes\my_route.flight"
        );
        // Broken and oversized files are refused with the reason.
        std::fs::create_dir_all(dir.join("routes")).unwrap();
        std::fs::write(dir.join(r"routes\my_route.flight"), "name x\nwp 0 0 0\n").unwrap();
        assert!(
            load_route(&dir, &custom)
                .unwrap_err()
                .contains("my_route.flight")
        );
        std::fs::write(
            dir.join(r"routes\my_route.flight"),
            vec![b'#'; (MAX_ROUTE_BYTES + 1) as usize],
        )
        .unwrap();
        let big = load_route(&dir, &custom).unwrap_err();
        assert!(
            big.contains("larger than") && !big.contains(&dir.display().to_string()),
            "{big}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ini_overrides_reach_the_environment() {
        let route = FlightRoute::parse(SHIPPED_ROUTES[0].1).unwrap();
        let c = Config::default();
        let e = effective_env(&c, &route);
        assert_eq!(
            (e.time, e.weather.as_deref(), e.disable_dof),
            (Some((15, 0)), Some("am_clear"), true)
        );
        let mut w = Vec::new();
        let c = Config::parse(
            "time_of_day = 21:30\nweather = keep\ndisable_dof = false\n",
            &mut w,
        );
        let e = effective_env(&c, &route);
        assert_eq!(
            (e.time, e.weather, e.disable_dof),
            (Some((21, 30)), None, false)
        );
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
        let config = Config {
            measured_runs: 2,
            preset: Preset::High1440,
            ..Config::default()
        };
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
            // A cold first run: one 300 ms compile hitch after 3 s. Every run
            // has frame times of its own, as real runs do: identical ones
            // would be the same CSV, which the series check refuses as a copy.
            for n in 0..20_000 {
                let dt = if kind == RunKind::Prewarm && n == 900 {
                    300.0
                } else {
                    16.0 + (n % 7) as f64 * 0.3 + i as f64 * 0.1
                };
                let streaming = if (2000..2006).contains(&n) {
                    crate::title::SYS_PAUSE_STREAMING
                } else {
                    0
                };
                sim.frame(dt, streaming, false, 1);
                reads.poll(sim.engine.phase() == Phase::Measuring, || {
                    read_settings(&ctx.settings, &memory)
                });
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
                sampler_tel
                    .samples
                    .push(benchflight_model::report::TelemetrySample {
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
                first_flight_in_process: kind == RunKind::Prewarm,
                // Every run starts its measurement at its own time (100 s apart).
                measurement_start_utc: utc_of_qpc(
                    1_000,
                    61_000,
                    1_000,
                    1_797_154_860_000 + 100_000 * i as u64,
                ),
                qpc_window: result.measure_start_qpc.zip(result.measure_end_qpc).map(
                    |(start_ticks, end_ticks)| QpcWindow {
                        qpc_hz: FREQ,
                        start_ticks,
                        end_ticks,
                    },
                ),
                overlay: Some(OverlayRecord {
                    mode: OverlayMode::BetweenRuns,
                    shown_while_measuring: false,
                }),
                metrics_dir: None,
                ..Extras::default()
            };
            if kind != RunKind::Prewarm {
                extras.settings.prewarm = prewarm.clone();
            }
            let (file, doc) = ctx
                .write_run(
                    &dir,
                    &result,
                    extras,
                    "20261213-101500Z_city_60s",
                    &now_utc(),
                )
                .unwrap();
            if kind == RunKind::Prewarm {
                prewarm = prewarm_ref(&ctx, &file, &doc, PrewarmRef::THIS_SESSION);
                assert!(
                    prewarm
                        .as_ref()
                        .is_some_and(|p| p.valid && p.fingerprint.is_some()),
                    "{prewarm:?}"
                );
                assert_eq!(
                    doc["settings"]["seal"],
                    Value::String("NOT RATED (prewarm run)".into())
                );
            } else {
                let seal = "VALIDATED \u{b7} 1440P-HIGH";
                assert_eq!(
                    doc["settings"]["seal"],
                    Value::String(seal.into()),
                    "{:#}",
                    doc["settings"]
                );
                assert_eq!(
                    doc["settings"]["prewarm"]["source"],
                    Value::String("this_session".into())
                );
                assert_eq!(
                    doc["settings"]["prewarm"]["report_sha256"],
                    docs[0].1["integrity"]["report_sha256"]
                );
                let txt =
                    std::fs::read_to_string(dir.join(format!("{}.txt", kind.stem()))).unwrap();
                assert!(
                    txt.contains(&format!(
                        "\nSettings: {seal} | 1440p | Render 1706x960 | Base:X | "
                    )),
                    "{txt}"
                );
            }
            assert_eq!(doc["settings"]["status"], Value::String("ok".into()));
            assert_eq!(doc["settings"]["changed_during_run"], serde_json::json!([]));
            assert_eq!(file, format!("{}.json", kind.stem()));
            assert_eq!(
                doc["is_warmup_run"],
                Value::Bool(kind == RunKind::Prewarm),
                "run {i}"
            );
            assert_eq!(
                doc["first_flight_in_process"],
                Value::Bool(kind == RunKind::Prewarm),
                "run {i}"
            );
            assert_eq!(
                doc["overlay"],
                serde_json::json!({ "mode": "between_runs", "shown_while_measuring": false }),
                "run {i}"
            );
            let start = [
                "2026-12-13T09:40:00.000Z",
                "2026-12-13T09:41:40.000Z",
                "2026-12-13T09:43:20.000Z",
            ][i];
            assert_eq!(
                doc["run"]["measurement_start_utc"],
                Value::String(start.into())
            );
            assert_eq!(doc["run"]["qpc_hz"], Value::from(FREQ));
            assert!(matches!(
                (doc["run"]["capture_start_qpc_ns"].as_u64(), doc["run"]["capture_end_qpc_ns"].as_u64()),
                (Some(s), Some(e)) if s < e
            ));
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
                snapshot_dir: Some(&dir),
            });
            assert!(check.passed(), "{}:\n{}", kind.stem(), check.to_text());
            // The simulated title runs no start-up script: checked, not running,
            // in the JSON, the CSV header and the TXT.
            assert_eq!(doc["story_intro"], Value::from("not_running"), "run {i}");
            assert!(
                String::from_utf8_lossy(&csv).contains("\n# story_intro: not_running\n"),
                "run {i}"
            );
            let txt = std::fs::read_to_string(dir.join(format!("{}.txt", kind.stem()))).unwrap();
            assert!(
                txt.contains("\nStory introduction at the start: not running\n"),
                "{txt}"
            );
            assert!(txt.contains("city_60s"));
            assert!(
                txt.contains("Frame generation: FG:Off (presented "),
                "{txt}"
            );
            assert!(txt.contains("Background: "), "{txt}");
            assert!(String::from_utf8_lossy(&csv).starts_with("# benchflight_csv: 1\n"));
            assert!(
                doc["background"]["system_cleanliness"].is_string(),
                "{:#}",
                doc["background"]
            );
            assert_eq!(
                doc["frame_generation"]["status"],
                Value::String("ok".into())
            );
            docs.push((file, doc));
        }
        assert_eq!(docs.len(), 3);
        assert_eq!(
            docs[0].1["suspected_cold_cache"],
            Value::Bool(true),
            "the prewarm run saw the hitch"
        );
        let sum = write_series(&dir, &docs, 2, Vec::new()).unwrap();
        assert_eq!(sum["runs_valid"].as_u64(), Some(2), "{sum:#}");
        assert_eq!(
            sum["comparability"]["settings"],
            Value::String(benchflight_model::settings::FAIR_MATCH.into())
        );
        let text = std::fs::read_to_string(dir.join("series_summary.json")).unwrap();
        let v = verify::verify_series(&text, &docs);
        assert!(v.passed(), "{}", v.to_text());
        let m = verify::verify_membership(&docs, true);
        assert!(m.passed(), "{}", m.to_text());
        assert_eq!(
            m.checks
                .iter()
                .filter(|c| c.name == "prewarm_reference" && c.ok == Some(true))
                .count(),
            2
        );
        // The runner's fresh-process mode: a later process in the same
        // folder, without a prewarm run of its own, follows this prewarm run.
        let mut fresh = ctx.config.clone();
        (
            fresh.series_dir,
            fresh.warmup_runs,
            fresh.measured_runs,
            fresh.first_run_index,
        ) = (Some(dir.clone()), Some(0), 1, 3);
        assert_eq!(fresh.run_plan(), vec![RunKind::Measured(3)]);
        let later = context(&dir, fresh);
        let p = folder_prewarm(&later, &dir).unwrap();
        assert_eq!(
            (p.source.as_str(), p.file.as_str()),
            (PrewarmRef::SERIES_FOLDER, "prewarm.json")
        );
        assert_eq!((p.report_sha256.clone(), p.fingerprint.clone()), {
            let own = prewarm.clone().unwrap();
            (own.report_sha256, own.fingerprint)
        });
        // An edited prewarm.json (hash no longer matches) rates nothing.
        let elsewhere = temp_dir("series-edited-prewarm");
        let edited = std::fs::read_to_string(dir.join("prewarm.json"))
            .unwrap()
            .replacen("\"avg_fps\": ", "\"avg_fps\": 1", 1);
        std::fs::write(elsewhere.join("prewarm.json"), edited).unwrap();
        assert_eq!(folder_prewarm(&later, &elsewhere), None);
        let empty = temp_dir("series-empty");
        assert_eq!(folder_prewarm(&later, &empty), None);
        for d in [elsewhere, empty] {
            std::fs::remove_dir_all(d).unwrap();
        }
        // report.html: all three runs, read back from disk and verified.
        assert_eq!(
            write_report(&dir, &docs, "legend-1.2", &ctx.route.file_name).map(|c| c.verified),
            Ok(3)
        );
        let page = std::fs::read_to_string(dir.join("report.html")).unwrap();
        assert!(page.starts_with("<!DOCTYPE html>"));
        let open = r#"<script type="application/json" id="bf-data">"#;
        let start = page.find(open).unwrap() + open.len();
        let data: Value =
            serde_json::from_str(&page[start..start + page[start..].find("</script>").unwrap()])
                .unwrap();
        assert_eq!(
            data["groups"][0]["name"],
            Value::String("legend-1.2".into())
        );
        let runs = data["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 3);
        for (r, (file, doc)) in runs.iter().zip(&docs) {
            assert_eq!(r["file"].as_str(), Some(file.as_str()));
            assert_eq!(r["verified"], Value::Bool(true), "{file}");
            assert_eq!(
                r["seal_class"],
                Value::String(
                    if file == "prewarm.json" {
                        "muted"
                    } else {
                        "good"
                    }
                    .into()
                ),
                "{file}"
            );
            assert_eq!(
                r["dt"].as_array().unwrap().len() as u64,
                doc["frames"].as_u64().unwrap(),
                "{file}"
            );
            assert_eq!(r["fg"], Value::String("FG:Off".into()));
        }
        // A CSV edited after the series is reported as not verified.
        let csv = std::fs::read_to_string(dir.join("run_02.csv")).unwrap();
        let line = csv
            .lines()
            .find(|l| l.starts_with("100,"))
            .unwrap()
            .to_owned();
        let mut cols: Vec<&str> = line.split(',').collect();
        cols[2] = "1.0000";
        std::fs::write(dir.join("run_02.csv"), csv.replace(&line, &cols.join(","))).unwrap();
        assert_eq!(
            write_report(&dir, &docs, "legend-1.2", &ctx.route.file_name).map(|c| c.verified),
            Ok(2)
        );
        // Missing run files are an error, not an empty report.
        assert!(
            write_report(
                &dir,
                &[("run_09.json".into(), Value::Null)],
                "x",
                &ctx.route.file_name
            )
            .unwrap_err()
            .contains("run_09.json")
        );
        // Privacy: the folder lies under the user's profile (the temp
        // folder), yet no written file names that path or the account in it
        // (taken from the path: the source scan forbids the environment
        // variables that hold it).
        let tmp = std::env::temp_dir().display().to_string().to_lowercase();
        let account = tmp
            .split(['\\', '/'])
            .skip_while(|c| *c != "users")
            .nth(1)
            .unwrap_or("")
            .to_owned();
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
            for needle in [
                tmp.clone(),
                tmp.replace('\\', "\\\\"),
                tmp.replace('\\', "/"),
            ] {
                assert!(!text.contains(&needle), "{} names {needle}", p.display());
            }
            assert!(
                !text.contains("\\users\\") && !text.contains("/users/"),
                "{}",
                p.display()
            );
            // As a whole word: a short account name may be part of others
            // ("dev" in "device_id").
            let word = |c: char| c.is_alphanumeric() || "._-".contains(c);
            if !account.is_empty() {
                assert!(
                    !text.split(|c: char| !word(c)).any(|w| w == account),
                    "{} names the account",
                    p.display()
                );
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
        assert_eq!(
            hair(rec.start.as_ref().unwrap()),
            Some(Value::String("High".into()))
        );
        assert_eq!(
            hair(rec.end.as_ref().unwrap()),
            Some(Value::String("Ultra".into()))
        );
        let facts = RunFacts {
            preset: Preset::High1440,
            is_warmup_run: false,
            valid: true,
            invalid_reason: None,
            frame_generation: FrameGenCheck::measured(3600, 1, 3600),
        };
        let doc = rec.to_json(&facts);
        assert_eq!(
            doc["changed_during_run"],
            serde_json::json!(["graphics.hairQuality"])
        );
        assert_eq!(
            doc["seal"],
            Value::String(
                "CUSTOM (NON-COMPLIANT: no prewarm run before this run (warmup_runs = 1); settings changed during the run: graphics.hairQuality)"
                    .into()
            )
        );
        // A run that never reached its measurement, and a reader left off.
        let none = SettingsReads::default().record();
        assert_eq!(
            none.start,
            Err("unavailable: the run never reached its measurement".to_owned())
        );
        assert_eq!(
            none.end,
            Err("unavailable: the end of the measurement was not seen".to_owned())
        );
        let off: Result<Reader, String> =
            Err("settings reader off: settings:update (rva 0xcab44d): bytes differ".into());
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
            (
                EXIT_INVALID_RUN,
                "a measured run invalid (a failed player restore included)",
            ),
            (EXIT_SETUP_FAILED, "BenchFlight could not start"),
        ] {
            assert!(
                ini.contains(&format!("{code} = {meaning}")),
                "exit code {code} undocumented"
            );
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
        assert_eq!(
            doc["invalid_reason"],
            Value::String("world_not_live".into())
        );
        assert!(dir.join("run_01.csv").is_file() && dir.join("run_01.txt").is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn series_folders_of_the_same_second_get_their_own_names() {
        let out = temp_dir("collide").join("results");
        let id = "20261213-101500Z_city_60s_legend";
        let (a, da) = new_series_folder(&out, id).unwrap();
        let (b, db) = new_series_folder(&out, id).unwrap();
        let (c, _) = new_series_folder(&out, id).unwrap();
        assert_eq!(
            (a.as_str(), b.as_str(), c.as_str()),
            (id, &*format!("{id}-2"), &*format!("{id}-3"))
        );
        assert!(da.is_dir() && db.is_dir() && da != db);
        // The series ID read back from the folder is the folder's name.
        assert_eq!(series_id_of_folder(&db), b);
        // The log shows folders below the mod folder relative to it, others
        // by their name only.
        let root = out.parent().unwrap();
        assert_eq!(shown_dir(&db, root), format!(r"results\{b}"));
        assert_eq!(shown_dir(Path::new(r"E:\Runs\s1"), root), r"...\s1");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn folder_runs_are_read_in_run_order_and_broken_files_are_named() {
        let dir = temp_dir("folder-docs");
        for (name, text) in [
            ("run_10.json", r#"{"n":10}"#),
            ("run_02.json", r#"{"n":2}"#),
            ("prewarm.json", r#"{"n":0}"#),
            ("run_100.json", r#"{"n":100}"#),
            ("run_03.json", "{ not json"),
            ("run_+4.json", r#"{"n":4}"#),
            ("series_summary.json", "{}"),
            ("run_02.csv", ""),
        ] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let (docs, notes) = folder_docs(&dir);
        let names: Vec<&str> = docs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["prewarm.json", "run_02.json", "run_10.json", "run_100.json"]
        );
        assert_eq!(
            notes,
            ["run_03.json in the series folder is not readable JSON: left out"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The runner's fresh-process mode: each process flies one run into the
    /// shared folder and leaves the summary of every run found there, with
    /// the series' planned run count and the folder's name as series ID.
    #[test]
    fn fresh_process_mode_summarizes_every_run_of_the_folder() {
        let root = temp_dir("fresh");
        let folder = root.join("20261213-101500Z_city_60s_legend");
        std::fs::create_dir_all(&folder).unwrap();
        for index in [1u32, 2] {
            let mut c = Config::default();
            (
                c.series_dir,
                c.warmup_runs,
                c.measured_runs,
                c.first_run_index,
                c.series_runs,
            ) = (Some(folder.clone()), Some(0), 1, index, Some(3));
            let ctx = context(&root, c);
            let id = series_id_of_folder(&folder);
            let r = skipped_result(RunKind::Measured(index), reasons::WORLD_NOT_LIVE);
            let (file, doc) = ctx
                .write_run(&folder, &r, Extras::default(), &id, "2026-12-13T10:15:00Z")
                .unwrap();
            assert_eq!(
                doc["run"]["of"],
                Value::from(3),
                "run.of is the whole series'"
            );
            assert_eq!(
                doc["run"]["series_id"],
                Value::from("20261213-101500Z_city_60s_legend")
            );
            assert!(write_series_files(
                &ctx,
                &folder,
                None,
                &id,
                vec![(file, doc)],
                false
            ));
            let sum: Value = serde_json::from_str(
                &std::fs::read_to_string(folder.join("series_summary.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(sum["runs_planned"], Value::from(3));
            assert_eq!(
                sum["runs_completed"],
                Value::from(index),
                "every run of the folder"
            );
            assert!(folder.join("report.html").is_file());
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_measurement_start_is_dated_from_a_qpc_and_clock_pair() {
        // Started 60 s (QPC at 1 kHz) before the pair 2026-12-13T09:41:00.250Z.
        assert_eq!(
            utc_of_qpc(1_000, 61_000, 1_000, 1_797_154_860_250).as_deref(),
            Some("2026-12-13T09:40:00.250Z")
        );
        // 10 MHz QPC, 1.5 ms ago: whole milliseconds, the difference rounded down.
        assert_eq!(
            utc_of_qpc(0, 15_000, 10_000_000, 1_797_154_860_250).as_deref(),
            Some("2026-12-13T09:41:00.249Z")
        );
        assert_eq!(utc_of_qpc(5, 4, 1_000, 1_000), None, "start after now");
        assert_eq!(utc_of_qpc(0, 4, 0, 1_000), None, "no frequency");
        assert_eq!(utc_of_qpc(0, 10_000, 1_000, 5), None, "before the epoch");
        assert!(unix_ms() > 1_700_000_000_000);
    }

    #[test]
    fn the_outcome_counts_measured_runs_and_a_lone_prewarm_run() {
        assert!(decides_outcome(RunKind::Measured(1), true));
        assert!(
            !decides_outcome(RunKind::Prewarm, true),
            "a prewarm run before measured runs"
        );
        assert!(
            decides_outcome(RunKind::Prewarm, false),
            "the prewarm-only process of the runner"
        );
    }

    #[cfg(feature = "interactive")]
    #[test]
    fn the_overlay_sums_up_the_series_at_its_end() {
        use super::ui::Tally;
        use crate::overlay::Tone;
        let doc = |prewarm: bool, valid: bool, avg: f64, low: f64| serde_json::json!({ "is_warmup_run": prewarm, "valid": valid, "avg_fps": avg, "low_1pct_avg_fps": low });
        let docs = vec![
            ("prewarm.json".to_owned(), doc(true, true, 99.0, 99.0)),
            ("run_01.json".to_owned(), doc(false, true, 30.0, 20.0)),
            ("run_02.json".to_owned(), doc(false, true, 32.0, 22.0)),
            ("run_03.json".to_owned(), doc(false, false, 50.0, 40.0)),
        ];
        let t = Tally::of(&docs);
        assert_eq!(
            (t.measured, t.valid),
            (3, 2),
            "the prewarm run is not counted"
        );
        assert_eq!(
            (t.avg_fps, t.low_1pct_fps),
            (Some(31.0), Some(21.0)),
            "means over the valid measured runs"
        );
        let folder = "BenchFlight\\results\\x";
        let o = t.outcome(true, false, true, folder);
        assert_eq!(
            (o.tone, o.headline.as_str()),
            (Tone::Good, "Done! Avg 31.0 FPS · 1% Low 21.0")
        );
        assert_eq!(
            o.detail,
            "2 valid run(s) · saved to BenchFlight\\results\\x"
        );
        let o = t.outcome(false, false, true, folder);
        assert_eq!(
            (o.tone, o.headline.as_str()),
            (Tone::Bad, "Finished: 2 of 3 measured runs valid")
        );
        let o = t.outcome(false, true, true, folder);
        assert_eq!(
            (o.tone, o.headline.as_str()),
            (Tone::Warn, "Series cancelled")
        );
        let o = t.outcome(false, false, false, folder);
        assert_eq!(
            (o.tone, o.headline.as_str()),
            (Tone::Bad, "A file of the series was not written")
        );
        // A process that flies only the prewarm run (the runner's fresh-process mode).
        let only = Tally::of(&docs[..1]);
        assert_eq!(
            only.outcome(true, false, true, folder).headline,
            "Done! Prewarm run written"
        );
    }

    #[test]
    fn a_series_file_that_cannot_be_written_fails_the_series() {
        let root = temp_dir("unwritable");
        let ctx = context(&root, Config::default());
        let docs = vec![(
            "run_01.json".to_owned(),
            serde_json::json!({ "run": { "index": 1 } }),
        )];
        // The folder vanished (a removed drive, a cleaned-up temp folder):
        // neither the summary nor report.html can be written, and the
        // series (so the exit code) does not pass.
        assert!(!write_series_files(
            &ctx,
            &root.join("gone"),
            None,
            "s1",
            docs.clone(),
            false
        ));
        // Nothing to summarize is not a failure.
        assert!(write_series_files(
            &ctx,
            &root.join("gone"),
            None,
            "s1",
            Vec::new(),
            false
        ));
        // A run document whose files are not in the folder: the summary is
        // written, report.html (which reads every run back) is not, and
        // that alone fails the series. (A complete series folder passes:
        // `simulated_series_writes_files_that_pass_the_verifier`.)
        let dir = root.join("series");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!write_series_files(&ctx, &dir, None, "s1", docs, false));
        assert!(dir.join("series_summary.json").is_file());
        assert!(!dir.join("report.html").exists());
        std::fs::remove_dir_all(&root).unwrap();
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

    #[test]
    fn camera_static_and_night_fog_routes_fly_via_scenario_pass_and_pass_verifier() {
        for (route_file, expected_mode, expected_weather) in [
            ("static_gpu_30s.flight", "static_camera", "am_clear"),
            ("city_60s_camera.flight", "camera", "am_clear"),
            ("night_fog_60s.flight", "player_flight", "am_fog"),
        ] {
            let dir = temp_dir(&format!("f2-{expected_mode}"));
            let config = Config {
                route: PathBuf::from(format!(r"routes\{route_file}")),
                measured_runs: 1,
                warmup_runs: Some(0),
                ..Config::default()
            };
            let ctx = context(&dir, config);
            let plan = ctx.plan(RunKind::Measured(1));
            assert!(
                plan.pass.is_some(),
                "{route_file}: Context::plan must delegate to a ScenarioPass"
            );
            let mut sim = Sim::new();
            sim.engine.start(plan).unwrap();
            for n in 0..15_000 {
                let dt = 16.0 + (n % 5) as f64 * 0.2;
                sim.frame(dt, 0, false, 1);
                if sim.engine.phase() == Phase::Done {
                    break;
                }
            }
            let result = sim.engine.take_result().unwrap();
            assert!(result.valid(), "{route_file}: {:?}", result.invalid_reason);
            assert!(result.weather_applied, "{route_file}: weather must apply");
            let extras = Extras {
                first_flight_in_process: true,
                qpc_window: result.measure_start_qpc.zip(result.measure_end_qpc).map(
                    |(start_ticks, end_ticks)| QpcWindow {
                        qpc_hz: FREQ,
                        start_ticks,
                        end_ticks,
                    },
                ),
                ..Extras::default()
            };
            let (file, doc) = ctx
                .write_run(&dir, &result, extras, "20261215-120000Z_f2", &now_utc())
                .unwrap();
            assert_eq!(doc["route"]["mode"], Value::String(expected_mode.into()));
            assert_eq!(
                doc["route"]["weather"],
                Value::String(expected_weather.into())
            );
            validate_run(&doc).unwrap();
            let json = std::fs::read_to_string(dir.join(&file)).unwrap();
            let csv = std::fs::read(dir.join("run_01.csv")).unwrap();
            let check = verify::verify_run(&verify::RunInputs {
                json: &json,
                csv: Some(&csv),
                route: Some(&ctx.route.bytes),
                ..verify::RunInputs::default()
            });
            assert!(check.passed(), "{route_file}:\n{}", check.to_text());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn verifier_failure_still_writes_diagnostic_report_and_fails_series_exit_contract() {
        let dir = temp_dir("b09-verify-gate");
        let config = Config {
            route: PathBuf::from(r"routes\static_gpu_30s.flight"),
            measured_runs: 1,
            warmup_runs: Some(0),
            ..Config::default()
        };
        let ctx = context(&dir, config);
        std::fs::write(dir.join(&ctx.route.file_name), &ctx.route.bytes).unwrap();
        let mut sim = Sim::new();
        sim.engine.start(ctx.plan(RunKind::Measured(1))).unwrap();
        for n in 0..10_000 {
            sim.frame(16.0 + (n % 3) as f64 * 0.1, 0, false, 1);
            if sim.engine.phase() == Phase::Done {
                break;
            }
        }
        let result = sim.engine.take_result().unwrap();
        assert!(result.valid());
        let (file, doc) = ctx
            .write_run(
                &dir,
                &result,
                Extras::default(),
                "20261215-130000Z_b09",
                &now_utc(),
            )
            .unwrap();

        // Tamper with the CSV on disk so self-verification must reject the run.
        let csv_path = dir.join("run_01.csv");
        let mut csv = std::fs::read_to_string(&csv_path).unwrap();
        csv.push_str("# tampered\n");
        std::fs::write(&csv_path, csv).unwrap();

        let ok = write_series_files(
            &ctx,
            &dir,
            None,
            "20261215-130000Z_b09",
            vec![(file, doc)],
            false,
        );
        assert!(
            !ok,
            "a run rejected by the verifier must fail write_series_files (blocking EXIT_OK)"
        );
        assert!(
            dir.join("report.html").is_file(),
            "diagnostic report.html must still be written"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_report_with_metrics_reads_launcher_owned_metrics_dir() {
        let dir = temp_dir("f34-03-ext-metrics");
        let ext_metrics = temp_dir("f34-03-launcher-metrics");
        let config = Config {
            route: PathBuf::from(r"routes\static_gpu_30s.flight"),
            measured_runs: 1,
            warmup_runs: Some(0),
            ..Config::default()
        };
        let ctx = context(&dir, config);
        std::fs::write(dir.join(&ctx.route.file_name), &ctx.route.bytes).unwrap();
        let mut sim = Sim::new();
        sim.engine.start(ctx.plan(RunKind::Measured(1))).unwrap();
        for n in 0..10_000 {
            sim.frame(16.0 + (n % 3) as f64 * 0.1, 0, false, 1);
            if sim.engine.phase() == Phase::Done {
                break;
            }
        }
        let result = sim.engine.take_result().unwrap();
        let start_ticks = result.measure_start_qpc.unwrap();
        let end_ticks = result.measure_end_qpc.unwrap();
        let win = QpcWindow {
            qpc_hz: FREQ,
            start_ticks,
            end_ticks,
        };
        let start_ns = win.start_ns().unwrap();
        let mid_ns = start_ns + 500_000_000;
        std::fs::write(
            ext_metrics.join("port.jsonl"),
            format!("{{\"qpc_ns\":{mid_ns},\"metric\":\"shader_stalls\",\"value\":3.0}}\n"),
        )
        .unwrap();
        let extras = Extras {
            qpc_window: Some(win),
            ..Extras::default()
        };
        let (file, doc) = ctx
            .write_run(&dir, &result, extras, "20261215-131000Z_e4", &now_utc())
            .unwrap();

        // Series has NO `<dir>/metrics`; report.html must ingest from launcher-owned `ext_metrics`.
        assert!(!dir.join("metrics").exists());
        let ok = write_series_files(
            &ctx,
            &dir,
            Some(&ext_metrics),
            "20261215-131000Z_e4",
            vec![(file, doc)],
            false,
        );
        assert!(ok);
        let html = std::fs::read_to_string(dir.join("report.html")).unwrap();
        assert!(
            html.contains("shader_stalls"),
            "launcher-owned BENCHMARK_METRICS_DIR must reach report.html"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&ext_metrics);
    }

    #[test]
    fn upscaler_and_snapshot_records_seal_verify_and_detect_tampered_png() {
        let dir = temp_dir("f4-upscaler-snap");
        let config = Config {
            route: PathBuf::from(r"routes\static_gpu_30s.flight"),
            measured_runs: 1,
            warmup_runs: Some(0),
            proof_screenshots: true,
            ..Config::default()
        };
        let ctx = context(&dir, config);
        std::fs::write(dir.join(&ctx.route.file_name), &ctx.route.bytes).unwrap();
        let mut sim = Sim::new();
        #[cfg_attr(feature = "interactive", allow(unused_mut))]
        let mut p = ctx.plan(RunKind::Measured(1));
        #[cfg(feature = "interactive")]
        assert_eq!(p.snapshot_times_s, vec![0.0]);
        #[cfg(not(feature = "interactive"))]
        {
            assert!(
                p.snapshot_times_s.is_empty(),
                "headless plan must not schedule snapshot poses"
            );
            p.snapshot_times_s = vec![0.0];
        }
        sim.engine.start(p).unwrap();

        let mut captured = Vec::new();
        for n in 0..10_000 {
            sim.frame(16.0 + (n % 3) as f64 * 0.1, 0, false, 1);
            let st = sim.engine.status();
            if st.phase == Phase::Snapshots && st.snapshot_ready {
                let idx = st.snapshot_index.unwrap();
                let rgb = vec![0x44u8; 32 * 18 * 3];
                let entry = crate::snapshot::write_rgb_snapshot(
                    &dir,
                    "run_01",
                    idx,
                    st.snapshot_t_s,
                    32,
                    18,
                    &rgb,
                )
                .unwrap();
                captured.push(entry);
                sim.engine.advance_snapshot(idx);
            }
            if sim.engine.phase() == Phase::Done {
                break;
            }
        }
        let result = sim.engine.take_result().unwrap();
        assert!(result.valid());
        assert_eq!(captured.len(), 1);
        let extras = Extras {
            upscalers: Some(crate::upscaler::detect_with_probe(|d| {
                d == "nvngx_dlss.dll"
            })),
            snapshots: Some(SnapshotsRecord {
                enabled: true,
                status: "ok".into(),
                items: captured.clone(),
            }),
            ..Extras::default()
        };
        let (file, doc) = ctx
            .write_run(&dir, &result, extras, "20261215-140000Z_f4", &now_utc())
            .unwrap();
        assert_eq!(doc["upscalers"]["detected"], serde_json::json!(["DLSS"]));
        assert_eq!(
            doc["snapshots"]["items"][0]["file"],
            serde_json::json!("run_01_snap_01.png")
        );
        validate_run(&doc).unwrap();
        assert!(write_series_files(
            &ctx,
            &dir,
            None,
            "20261215-140000Z_f4",
            vec![(file.clone(), doc.clone())],
            false
        ));

        // Tamper with the PNG bytes on disk -> verifier must reject the series.
        std::fs::write(dir.join("run_01_snap_01.png"), b"corrupted").unwrap();
        assert!(
            !write_series_files(
                &ctx,
                &dir,
                None,
                "20261215-140000Z_f4",
                vec![(file, doc)],
                false
            ),
            "tampered snapshot PNG must fail verification"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
