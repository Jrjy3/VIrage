// SPDX-License-Identifier: GPL-3.0-or-later
//! Per-run result files: `run_NN.csv` (per frame), `run_NN.json` (stable,
//! versioned schema for PortWatch / automation) and `run_NN.txt` (short,
//! copy-paste summary). Schema documentation: `docs/schema/run.v1.schema.json`.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::analysis::{self, Spike, WarmupSummary};
use crate::background::{self, BackgroundLoad};
use crate::config::{Config, OverlayMode, Override};
use crate::framegen::{self, FrameGenCheck};
use crate::math::Vec3;
use crate::settings::{RunFacts, SettingsRecord};
use crate::stats::{self, FrameStats};

pub const RUN_SCHEMA: &str = "virage.run";
/// Legacy v0.1 run document schema accepted across 1.x (#49).
pub const LEGACY_RUN_SCHEMA: &str = "benchflight.run";
pub const MOD_NAME: &str = "VIrage";
/// Legacy `mod.name` written by BenchFlight 0.1 and pre-rename `dev-v1` builds.
pub const LEGACY_MOD_NAME: &str = "BenchFlight";
pub const SCHEMA_VERSION: u64 = 1;
/// Version of the `run_NN.csv` layout (`# virage_csv: 1`; legacy `# benchflight_csv: 1`).
pub const CSV_VERSION: u32 = 1;

/// True when `(schema, mod.name)` form a valid pair (`("virage.run", "VIrage")`
/// or legacy `("benchflight.run", "BenchFlight")`).
pub fn run_schema_matches_mod_name(schema: &str, mod_name: &str) -> bool {
    matches!((schema, mod_name), (RUN_SCHEMA, MOD_NAME) | (LEGACY_RUN_SCHEMA, LEGACY_MOD_NAME))
}

/// True for the current `virage.run` schema or legacy `benchflight.run`.
pub fn is_run_schema(schema: &str) -> bool {
    matches!(schema, RUN_SCHEMA | LEGACY_RUN_SCHEMA)
}

/// True for the current `VIrage` mod name or legacy `BenchFlight`.
pub fn is_mod_name(name: &str) -> bool {
    matches!(name, MOD_NAME | LEGACY_MOD_NAME)
}
/// The column header of `run_NN.csv`.
pub const CSV_HEADER: &str = "frame_idx,elapsed_ms,dt_ms,inst_fps,pos_x,pos_y,pos_z,sys_pause,live";
/// Telemetry sampling period during the measurement.
pub const TELEMETRY_INTERVAL_S: f64 = 0.5;

/// One measured engine frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameSample {
    /// Time since the start of the measurement window at the end of this frame.
    pub elapsed_ms: f64,
    pub dt_ms: f64,
    /// Camera position on the route for this frame.
    pub pos: Vec3,
    /// Raw title system-pause bitmask during this frame.
    pub sys_pause: u8,
    /// No pause flag at all and a local player present.
    pub live: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RouteInfo {
    pub name: String,
    pub file: String,
    pub sha256: String,
    pub mode: String,
    pub warmup_s: f64,
    pub duration_s: f64,
    pub speed_kmh: f64,
    pub length_m: f64,
    pub waypoints: usize,
    pub time_of_day: Option<(u8, u8)>,
    pub weather: Option<String>,
    pub disable_dof: bool,
}

impl RouteInfo {
    /// The members that follow from the route file and the length of its
    /// spline. The `.asi` adds the file name, the hash and the environment
    /// it applied; the verifier compares these members with the route file.
    pub fn of_route(r: &crate::route::FlightRoute, length_m: f64) -> Self {
        Self {
            name: r.name.clone(),
            mode: r.mode_name().to_owned(),
            warmup_s: r.warmup_s,
            duration_s: r.duration_s,
            speed_kmh: r.speed_mps(length_m) * 3.6,
            length_m,
            waypoints: r.waypoints.len(),
            ..Self::default()
        }
    }

    /// The `route` member of a run document.
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "file": self.file,
            "sha256": self.sha256,
            "mode": self.mode,
            "warmup_s": self.warmup_s,
            "duration_s": self.duration_s,
            "speed_kmh": round(self.speed_kmh, 3),
            "length_m": round(self.length_m, 2),
            "waypoints": self.waypoints,
            "time_of_day": self.time_of_day.map(|(h, m)| format!("{h:02}:{m:02}")),
            "weather": self.weather,
            "disable_dof": self.disable_dof,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuildInfo {
    pub title_build: String,
    pub verified: bool,
    pub image_base: u64,
    /// `port_callback`, `preferred`, `module_handle`, `allocation_scan` or
    /// `anchor_scan`.
    pub base_source: String,
    pub pe_timestamp: Option<u32>,
    /// Hook or call site -> status (`ok`, `collision: ...`, `mismatch`).
    pub sites: Vec<(String, String)>,
}

/// One display adapter as DXGI reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuInfo {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    /// Windows driver version `a.b.c.d` (user-mode driver), empty if unknown.
    pub driver_version: String,
    pub dedicated_vram_mb: u64,
    pub shared_memory_mb: u64,
}

pub fn vendor_name(id: u32) -> &'static str {
    match id {
        0x10DE => "NVIDIA",
        0x1002 | 0x1022 => "AMD",
        0x8086 => "Intel",
        0x1414 => "Microsoft",
        0x5143 => "Qualcomm",
        0x106B => "Apple",
        _ => "unknown",
    }
}

/// NVIDIA's own version number from the Windows driver version:
/// `31.0.15.5222` -> `552.22` (last digit of the third part + the fourth).
pub fn nvidia_driver_version(windows_version: &str) -> Option<String> {
    let parts: Vec<u32> = windows_version
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [_, _, c, d] = parts[..] else { return None };
    if d > 9999 {
        return None;
    }
    let n = (c % 10) * 10_000 + d;
    Some(format!("{}.{:02}", n / 100, n % 100))
}

impl GpuInfo {
    fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "vendor": vendor_name(self.vendor_id),
            "vendor_id": format!("{:#06x}", self.vendor_id),
            "device_id": format!("{:#06x}", self.device_id),
            "driver_version": self.driver_version,
            "driver_version_vendor": if self.vendor_id == 0x10DE { nvidia_driver_version(&self.driver_version) } else { None },
            "dedicated_vram_mb": self.dedicated_vram_mb,
            "shared_memory_mb": self.shared_memory_mb,
        })
    }

    fn short(&self) -> String {
        if self.driver_version.is_empty() {
            return self.name.clone();
        }
        match (self.vendor_id == 0x10DE)
            .then(|| nvidia_driver_version(&self.driver_version))
            .flatten()
        {
            Some(v) => format!("{} (driver {v} / {})", self.name, self.driver_version),
            None => format!("{} (driver {})", self.name, self.driver_version),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemInfo {
    pub os: String,
    pub os_build: String,
    pub cpu: String,
    pub logical_cores: u32,
    pub ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    pub host_exe: String,
}

/// Streaming-pause episodes (see `analysis::streaming_info`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamingInfo {
    pub pauses: u32,
    pub frames: u64,
    pub total_ms: f64,
    pub longest_ms: f64,
}

/// One telemetry sample (all values in MB; VRAM `None` without DXGI).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TelemetrySample {
    /// Seconds since the start of the measurement.
    pub t_s: f64,
    /// DXGI local segment usage of this process (dedicated VRAM).
    pub vram_mb: Option<f64>,
    /// DXGI non-local segment usage of this process (shared system memory).
    pub shared_vram_mb: Option<f64>,
    /// Working set of the process.
    pub process_ram_mb: f64,
    /// Private commit of the process.
    pub commit_mb: f64,
}

/// Memory telemetry sampled every [`TELEMETRY_INTERVAL_S`] during the flight.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Telemetry {
    /// `dxgi+psapi`, `psapi` (no DXGI adapter usable) or empty (not sampled).
    pub source: String,
    /// The adapter the VRAM values belong to.
    pub adapter: String,
    pub vram_budget_mb: Option<f64>,
    pub shared_vram_budget_mb: Option<f64>,
    pub samples: Vec<TelemetrySample>,
}

/// Columns of `telemetry.series`.
pub const TELEMETRY_COLUMNS: [&str; 5] = [
    "t_s",
    "vram_mb",
    "shared_vram_mb",
    "process_ram_mb",
    "commit_mb",
];

/// One `telemetry.series` row, as rounded into the JSON.
pub type TelemetryRow = [Option<f64>; 5];

impl Telemetry {
    pub fn rows(&self) -> Vec<TelemetryRow> {
        self.samples
            .iter()
            .map(|s| {
                [
                    Some(round(s.t_s, 3)),
                    s.vram_mb.map(|v| round(v, 1)),
                    s.shared_vram_mb.map(|v| round(v, 1)),
                    Some(round(s.process_ram_mb, 1)),
                    Some(round(s.commit_mb, 1)),
                ]
            })
            .collect()
    }
}

/// `vram_peak_mb`, `shared_vram_peak_mb`, `process_ram_peak_mb`,
/// `commit_peak_mb`: maxima of the series columns 1..=4.
pub fn telemetry_peaks(rows: &[TelemetryRow]) -> [Option<f64>; 4] {
    std::array::from_fn(|c| {
        rows.iter()
            .filter_map(|r| r[c + 1])
            .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))))
    })
}

/// Reads `telemetry.series` back from a run document.
pub fn telemetry_rows(doc: &Value) -> Option<Vec<TelemetryRow>> {
    doc.pointer("/telemetry/series")?
        .as_array()?
        .iter()
        .map(|row| {
            let a = row.as_array().filter(|a| a.len() == 5)?;
            let mut out: TelemetryRow = [None; 5];
            for (slot, v) in out.iter_mut().zip(a) {
                *slot = match v {
                    Value::Null => None,
                    v => Some(v.as_f64()?),
                };
            }
            Some(out)
        })
        .collect()
}

/// Transparent integrity data: plain SHA-256 values, no secret keys.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Integrity {
    /// The running `VIrage.asi` file.
    pub mod_sha256: String,
    /// The port executable that hosts the title (the process image).
    pub port_binary_sha256: String,
    /// The `.flight` file flown (a copy sits in the series folder).
    pub route_sha256: String,
    /// The exact bytes of `run_NN.csv`.
    pub csv_sha256: String,
}

/// Converts a `QueryPerformanceCounter` tick count at `hz` ticks/s to
/// nanoseconds using 128-bit integer arithmetic (no `f64` 53-bit truncation).
/// Returns `None` if `hz == 0` or the result overflows `u64`.
pub fn qpc_to_ns(ticks: u64, hz: u64) -> Option<u64> {
    if hz == 0 {
        return None;
    }
    u64::try_from(u128::from(ticks) * 1_000_000_000 / u128::from(hz)).ok()
}

/// Monotonic `QueryPerformanceCounter` window of the measured run, used to
/// align external collectors to the half-open interval
/// `[capture_start_qpc_ns, capture_end_qpc_ns)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QpcWindow {
    pub qpc_hz: u64,
    pub start_ticks: u64,
    pub end_ticks: u64,
}

impl QpcWindow {
    pub fn start_ns(self) -> Option<u64> {
        qpc_to_ns(self.start_ticks, self.qpc_hz)
    }

    pub fn end_ns(self) -> Option<u64> {
        qpc_to_ns(self.end_ticks, self.qpc_hz)
    }
}

/// Detection method recorded in [`UpscalerRecord`] (ROADMAP F9).
pub const UPSCALER_METHOD: &str = "GetModuleHandleW(fixed_whitelist)";

/// Upscaler runtimes loaded inside the title's own process (probed strictly by
/// fixed known DLL names via `GetModuleHandleW`, never enumerating modules or
/// inspecting foreign processes).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpscalerRecord {
    pub method: String,
    /// Deduplicated sorted technology tags (e.g. `["DLSS", "DLSS-G"]`).
    pub detected: Vec<String>,
    /// Matched fixed DLL names (e.g. `["nvngx_dlss.dll"]`).
    pub modules: Vec<String>,
}

impl UpscalerRecord {
    pub fn new(mut detected: Vec<String>, mut modules: Vec<String>) -> Self {
        detected.sort();
        detected.dedup();
        modules.sort();
        modules.dedup();
        Self {
            method: UPSCALER_METHOD.to_owned(),
            detected,
            modules,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "method": self.method,
            "detected": self.detected,
            "modules": self.modules,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let method = v.get("method")?.as_str()?.to_owned();
        let detected = v
            .get("detected")?
            .as_array()?
            .iter()
            .map(|x| x.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?;
        let modules = v
            .get("modules")?
            .as_array()?
            .iter()
            .map(|x| x.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            method,
            detected,
            modules,
        })
    }

    /// Short display text shown next to the settings seal (`none` or `DLSS + DLSS-G`).
    pub fn short(&self) -> String {
        if self.detected.is_empty() {
            "none".to_owned()
        } else {
            self.detected.join(" + ")
        }
    }
}

/// One post-run verification snapshot captured after the measured window closes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SnapshotEntry {
    pub pose_index: u32,
    pub t_s: f64,
    /// Plain file name next to `run_NN.json` (e.g. `run_01_snap_01.png`).
    pub file: String,
    pub sha256: String,
    pub width: u32,
    pub height: u32,
}

impl SnapshotEntry {
    pub fn to_json(&self) -> Value {
        json!({
            "pose_index": self.pose_index,
            "t_s": round(self.t_s, 3),
            "file": self.file,
            "sha256": self.sha256,
            "width": self.width,
            "height": self.height,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            pose_index: u32::try_from(v.get("pose_index")?.as_u64()?).ok()?,
            t_s: v.get("t_s")?.as_f64()?,
            file: v.get("file")?.as_str()?.to_owned(),
            sha256: v.get("sha256")?.as_str()?.to_owned(),
            width: u32::try_from(v.get("width")?.as_u64()?).ok()?,
            height: u32::try_from(v.get("height")?.as_u64()?).ok()?,
        })
    }
}

/// Post-run verification snapshot summary (ROADMAP F6.5).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SnapshotsRecord {
    pub enabled: bool,
    /// `"ok"`, `"disabled"`, `"headless_disabled"`, `"unavailable"`, or `"partial"`.
    pub status: String,
    pub items: Vec<SnapshotEntry>,
}

impl SnapshotsRecord {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            status: "disabled".to_owned(),
            items: Vec::new(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "status": self.status,
            "items": self.items.iter().map(SnapshotEntry::to_json).collect::<Vec<_>>(),
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let enabled = v.get("enabled")?.as_bool()?;
        let status = v.get("status")?.as_str()?.to_owned();
        let items = v
            .get("items")?
            .as_array()?
            .iter()
            .map(SnapshotEntry::from_json)
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            enabled,
            status,
            items,
        })
    }
}

/// Strict allowlist for a snapshot PNG filename stored in `snapshots.items[].file`:
/// plain ASCII `[A-Za-z0-9_.-]+`, ending with `.png`, no `:` (blocks drive-relative
/// `C:foo` and NTFS Alternate Data Streams), no `..`, and never a Windows reserved
/// device name (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`).
pub fn valid_snapshot_filename(name: &str) -> bool {
    if !(5..=128).contains(&name.len()) || !name.ends_with(".png") {
        return false;
    }
    if name.starts_with('.') || name.contains("..") {
        return false;
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("");
    if stem.is_empty() {
        return false;
    }
    let upper = stem.to_ascii_uppercase();
    !matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

/// Summary of one pass within a multi-pass run (optional; omitted for
/// single-pass runs).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PassSummary {
    pub index: u32,
    pub name: String,
    pub frames: u64,
    pub duration_s: f64,
    pub avg_fps: Option<f64>,
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
    pub low_1pct_avg_fps: Option<f64>,
    pub qpc_window: Option<QpcWindow>,
}

impl PassSummary {
    pub fn to_json(&self) -> Value {
        let num = |v: Option<f64>, d: i32| {
            v.filter(|x| x.is_finite() && *x >= 0.0)
                .map_or(Value::Null, |x| json!(round(x, d)))
        };
        let duration_s = if self.duration_s.is_finite() && self.duration_s >= 0.0 {
            round(self.duration_s, 4)
        } else {
            0.0
        };
        let (qpc_hz, start_ticks, end_ticks, start_ns, end_ns) = match self.qpc_window {
            Some(w) if w.qpc_hz > 0 && w.start_ticks <= w.end_ticks => match (w.start_ns(), w.end_ns()) {
                (Some(s), Some(e)) => (
                    json!(w.qpc_hz),
                    json!(w.start_ticks),
                    json!(w.end_ticks),
                    json!(s),
                    json!(e),
                ),
                _ => (Value::Null, Value::Null, Value::Null, Value::Null, Value::Null),
            },
            _ => (Value::Null, Value::Null, Value::Null, Value::Null, Value::Null),
        };
        json!({
            "index": self.index,
            "name": self.name,
            "frames": self.frames,
            "duration_s": duration_s,
            "avg_fps": num(self.avg_fps, 2),
            "p50_ms": num(self.p50_ms, 4),
            "p95_ms": num(self.p95_ms, 4),
            "p99_ms": num(self.p99_ms, 4),
            "low_1pct_avg_fps": num(self.low_1pct_avg_fps, 2),
            "qpc_hz": qpc_hz,
            "capture_start_qpc_ticks": start_ticks,
            "capture_end_qpc_ticks": end_ticks,
            "capture_start_qpc_ns": start_ns,
            "capture_end_qpc_ns": end_ns,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunReport {
    /// 1-based measured run number; 0 for the prewarm run.
    pub run_index: u32,
    /// Prewarm run: flown to fill caches, never aggregated.
    pub is_warmup_run: bool,
    pub runs_planned: u32,
    pub series_id: String,
    pub started_utc: String,
    pub label: String,
    pub route: RouteInfo,
    pub build: BuildInfo,
    pub system: SystemInfo,
    pub valid: bool,
    pub invalid_reason: Option<String>,
    /// Statistics of the measured frames (see [`RunReport::set_frames`]).
    pub stats: Option<FrameStats>,
    pub spikes: Vec<Spike>,
    pub early_compile_spikes: usize,
    /// The warm-up (quarantine) phase; never part of the statistics.
    pub warmup: WarmupSummary,
    pub route_time_s: f64,
    pub streaming: StreamingInfo,
    pub duplicate_commits: u64,
    /// Distance between the player's start and final position (player flight).
    pub restore_error_m: Option<f64>,
    pub player_restored: Option<bool>,
    pub environment_restored: Option<bool>,
    pub telemetry: Telemetry,
    /// Pictures presented per title frame (frame-generation check).
    pub frame_generation: FrameGenCheck,
    /// Load of every other process during the run (numbers only).
    pub background: Option<BackgroundLoad>,
    /// The title's settings at the start and the end of the measurement.
    pub settings: SettingsRecord,
    /// No run was flown in this game process before this one: its shader,
    /// pipeline and streaming caches started cold.
    pub first_flight_in_process: bool,
    /// UTC wall time of the measurement's time origin (`elapsed_ms` = 0),
    /// with milliseconds; `None` if the run never reached its measurement.
    pub measurement_start_utc: Option<String>,
    /// Monotonic QPC window of the measured frames for collector alignment;
    /// `None` if not recorded or the run never reached its measurement.
    pub qpc_window: Option<QpcWindow>,
    /// The live status overlay during this run; `None` if not recorded.
    pub overlay: Option<OverlayRecord>,
    /// The title's story introduction when the run started; `None` if not
    /// checked (the run ended before its first script tick).
    pub story_intro: Option<StoryIntro>,
    /// Optional per-pass breakdown for multi-pass scenarios (omitted from JSON
    /// when empty).
    pub passes: Vec<PassSummary>,
    /// The port's own settings for this run (`docs/port-settings.md`);
    /// `None` when not recorded.
    pub port_settings: Option<crate::port_settings::PortSettings>,
    /// External collector metrics summarized over this run's sample window
    /// `[capture_start_qpc_ns, capture_end_qpc_ns)` (`docs/collectors.md`).
    pub collectors: Vec<crate::collectors::CollectorMetricSummary>,
    /// Upscaler runtimes loaded in the title's own process (`None` if not probed).
    pub upscalers: Option<UpscalerRecord>,
    /// Non-invasive post-run verification snapshots (`None` if not recorded).
    pub snapshots: Option<SnapshotsRecord>,
    pub notes: Vec<String>,
    pub integrity: Integrity,
}

/// The live status overlay during one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayRecord {
    /// The mode in effect: the configured one, or `off` when the overlay
    /// window could not be made (a note says why).
    pub mode: OverlayMode,
    /// The overlay was on screen at one of its updates (4 a second) while the
    /// run measured.
    pub shown_while_measuring: bool,
}

impl OverlayRecord {
    pub fn to_json(self) -> Value {
        json!({ "mode": self.mode.key(), "shown_while_measuring": self.shown_while_measuring })
    }

    /// `between_runs, not on screen while measuring`.
    pub fn describe(self) -> String {
        match (self.mode, self.shown_while_measuring) {
            (OverlayMode::Off, false) => "off".to_owned(),
            (m, true) => format!("{}, on screen while measuring", m.key()),
            (m, false) => format!("{}, not on screen while measuring", m.key()),
        }
    }
}

/// Whether the title's story introduction ran when a run started: while
/// it runs the title renders a much lighter scene (AUDIT #95), so such a run
/// is not comparable with runs without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoryIntro {
    /// Neither start-up script ran.
    NotRunning,
    /// `story000` or the script beside it ran.
    Running,
    /// The title's script list could not be read.
    Unknown,
}

impl StoryIntro {
    /// Every value as the run document writes it.
    pub const KEYS: [&'static str; 3] = ["not_running", "running", "unknown"];

    pub fn key(self) -> &'static str {
        match self {
            Self::NotRunning => Self::KEYS[0],
            Self::Running => Self::KEYS[1],
            Self::Unknown => Self::KEYS[2],
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        [Self::NotRunning, Self::Running, Self::Unknown].into_iter().find(|s| s.key() == key)
    }

    /// The TXT summary's words.
    pub fn describe(self) -> &'static str {
        match self {
            Self::NotRunning => "not running",
            Self::Running => "RUNNING (the title renders a much lighter scene: not comparable with runs without it)",
            Self::Unknown => "unknown (the title's script list could not be read)",
        }
    }
}

/// Lower-case hex SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Compact JSON with object keys sorted by their UTF-8 bytes, independent of
/// serde_json's map feature flags. Numbers and strings use serde_json's
/// shortest round-trip formatting.
pub fn canonical_json(v: &Value) -> String {
    fn write(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    write(&m[k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(x, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(v, &mut out);
    out
}

/// Top-level members *not* covered by `integrity.report_sha256`: free-form
/// annotations that never carry a measured value.
pub const REPORT_UNHASHED: &[&str] = &["notes"];

/// Canonical text hashed into `report_sha256`: the whole document except
/// [`REPORT_UNHASHED`] and `integrity.report_sha256` itself, as
/// [`canonical_json`]. Anyone can recompute it; it detects any edit of a
/// measured value, of the system/build description or of the file hashes
/// that is not matched by a recomputed hash.
pub fn canonical_report(doc: &Value) -> String {
    let mut c = doc.clone();
    if let Some(o) = c.as_object_mut() {
        for k in REPORT_UNHASHED {
            o.remove(*k);
        }
    }
    if let Some(i) = c.get_mut("integrity").and_then(Value::as_object_mut) {
        i.remove("report_sha256");
    }
    let domain = if doc.get("schema").and_then(Value::as_str) == Some(LEGACY_RUN_SCHEMA) {
        "benchflight.run.v1"
    } else {
        "virage.run.v1"
    };
    format!("{domain}\n{}", canonical_json(&c))
}

pub fn report_sha256(doc: &Value) -> String {
    sha256_hex(canonical_report(doc).as_bytes())
}

pub fn round(v: f64, digits: i32) -> f64 {
    let f = 10f64.powi(digits);
    (v * f).round() / f
}

fn num(v: Option<f64>, digits: i32) -> Value {
    match v {
        Some(v) if v.is_finite() => json!(round(v, digits)),
        _ => Value::Null,
    }
}

pub fn config_json(c: &Config) -> Value {
    let ov = |o: &Override<String>| match o {
        Override::Route => json!("route"),
        Override::Keep => json!("keep"),
        Override::Set(v) => json!(v),
    };
    // Every setting of the INI except `route` and `label` (members of their
    // own) and `output_dir` (a path: never in a report).
    json!({
        "hotkey": c.hotkey_name,
        "auto_start": c.auto_start,
        "auto_start_delay_s": c.auto_start_delay_s,
        "exit_after_run": c.exit_after_run,
        "image_wait_s": c.image_wait_s,
        "beep": c.beep,
        "measured_runs": c.measured_runs,
        "warmup_runs": c.warmup_runs_effective(),
        "between_runs_pause_s": c.between_runs_pause_s,
        "time_of_day": match c.time_of_day {
            Override::Route => json!("route"),
            Override::Keep => json!("keep"),
            Override::Set((h, m)) => json!(format!("{h:02}:{m:02}")),
        },
        "weather": ov(&c.weather),
        "disable_dof": match c.disable_dof {
            Override::Route => json!("route"),
            Override::Keep => json!("keep"),
            Override::Set(v) => json!(v),
        },
        "strict_sys_pause": c.strict_sys_pause,
        "max_streaming_pause_ms": c.max_streaming_pause_ms,
        "preset": c.preset.key(),
        "overlay": c.overlay.key(),
        "proof_screenshots": c.proof_screenshots,
    })
}

/// `flown_m` of a run document from its members (see [`RunReport::flown_m`]).
pub fn flown_m(speed_kmh: f64, route_time_s: f64, duration_s: f64, length_m: f64) -> f64 {
    round((speed_kmh / 3.6 * route_time_s.min(duration_s)).min(length_m).max(0.0), 1)
}

/// How the frames were measured (constant for this VIrage version).
pub fn measurement_json() -> Value {
    json!({
        "frame_source": "native_engine_frames",
        "frame_generation_counted": false,
        "clock": "QueryPerformanceCounter",
        "sync_point": "camManager::CommitRenderedFrame, one sample per engine frame (deduplicated by the engine frame stamp)",
        "dt_resolution_ms": 0.0001,
        "warmup_excluded": true,
        "frame_generation_check": framegen::METHOD,
    })
}

/// Plain-language definitions of every derived number (part of each run
/// document, so a result can be interpreted without this source code).
pub fn definitions_json() -> Value {
    json!({
        "native_engine_fps": "Engine frames per second measured inside the title: one QPC sample per engine frame at camManager::CommitRenderedFrame. Frames inserted after the engine (driver, upscaler or port frame generation) are not counted. Same value as avg_fps.",
        "percentiles": "p50/p95/p99/p99_9_ms: nearest-rank percentile sorted[round((n-1)*p)] of the frame times sorted ascending; round() rounds halves away from zero.",
        "low_1pct_avg_fps": "Average definition ('1% low average'): the slowest ceil(n*0.01) frames (at least one), their count x 1000 divided by their summed time in ms, i.e. the average FPS over just those frames.",
        "low_0_1pct_avg_fps": "Average definition: as low_1pct_avg_fps with the slowest ceil(n*0.001) frames (at least one).",
        "p99_fps": "Percentile definition of the 1% low: 1000 / p99_ms, the FPS of the 99th percentile frame time.",
        "p99_9_fps": "Percentile definition of the 0.1% low: 1000 / p99_9_ms, the FPS of the 99.9th percentile frame time.",
        "delta_p95_ms": "P95 of |dt[i] - dt[i-1]| over consecutive engine frames: the jitter of the engine's frame cadence, not of the display's presentation (frame generation and the swap chain are after it).",
        "stutter_pct": format!("Share of measured time in frames longer than {} x the lower median of a window of {} frames: the frame itself and {} on each side, shifted inward at the start and end of the recording (adaptive stutter).", stats::STUTTER_FACTOR, stats::STUTTER_WINDOW, stats::STUTTER_WINDOW / 2),
        "hitches": format!("hitches_50ms/100ms/250ms: frames strictly longer than {:?} ms.", stats::HITCH_THRESHOLDS_MS),
        "top_spikes": format!("The {} longest frames at least {} ms apart; t_s = elapsed_ms/1000 of that CSV row (end of the frame), x/y/z = camera position of that frame, streaming = the title was waiting for streaming.", analysis::TOP_SPIKES, analysis::SPIKE_SEPARATION_MS),
        "suspected_cold_cache": format!("True if a frame longer than {} ms without the streaming flag starts in the first {} ms of the measurement, or in the warm-up after its first {} ms (the teleport quarantine). Typical for the first run after a start (shader compilation): repeat the run.", analysis::COMPILE_SPIKE_MS, analysis::EARLY_WINDOW_MS, analysis::WARMUP_SETTLE_MS),
        "warmup": "Frames between the teleport to the route start and the start of the measurement. Excluded from every statistic.",
        "telemetry": format!("Sampled every {TELEMETRY_INTERVAL_S} s during the measurement (samples after the last measured frame are left out): DXGI IDXGIAdapter3::QueryVideoMemoryInfo of this process (local = vram_mb, non-local = shared_vram_mb), GetProcessMemoryInfo working set (process_ram_mb) and private commit (commit_mb). Every *_mb value is in MiB (2^20 bytes). *_peak_mb = maximum of the series; vram_budget_mb / shared_vram_budget_mb = the budget the driver gave at the last sample."),
        "flown_m": "Metres of the route covered by the measurement: speed_kmh / 3.6 x min(route_time_s, duration_s), at most length_m, rounded to 0.1 m.",
        "first_flight_in_process": "True when no run was flown in this game process before this one: the title's shader, pipeline and streaming caches started cold (a prewarm run, warmup_runs = 1, avoids it).",
        "measurement_start_utc": "UTC wall time of the measurement's time origin (elapsed_ms = 0) with milliseconds, from a QueryPerformanceCounter / system time pair taken right after the run.",
        "capture_qpc_window": "Monotonic QueryPerformanceCounter measurement window under run.* (qpc_hz, capture_start_qpc_ticks, capture_end_qpc_ticks, capture_start_qpc_ns, capture_end_qpc_ns): external collectors align samples to the half-open interval [capture_start_qpc_ns, capture_end_qpc_ns). Nanoseconds are derived from ticks and qpc_hz in 128-bit integer arithmetic. null when not recorded.",
        "restore_error_m": "Player flights: the distance between the player's position before the run and right after the restore put it back, read in the same script tick as the placement (it shows that the title took the position, not later physics). Camera flights: how far the untouched player moved during the run.",
        "overlay": "The live status overlay: a window of its own above the game (click-through, never focused), not drawn into the game's frames. mode = the mode in effect (on: shown whenever the game is the foreground window; between_runs: hidden while a run measures and 2 s before; off: no window). shown_while_measuring = the overlay was on screen at one of its updates (4 a second) while this run measured. null = not recorded.",
        "story_intro": "Whether the title's story introduction (the start-up script story000 and the script beside it) was running when this run started, read from the title's script list on the run's first script tick, before anything was moved: not_running; running = the title renders a much lighter scene while it runs, so this run is not comparable with runs without it; unknown = the script list could not be read. null = not checked (the run ended before its first script tick).",
        "passes": "Optional ordered per-pass summaries for multi-pass tracks (name, frames, duration_s, avg_fps, percentiles, and each pass's half-open [capture_start_qpc_ns, capture_end_qpc_ns) collector alignment interval). Omitted on single-pass runs.",
        "port_settings": "The port's own settings for the run (docs/port-settings.md): port (from its manifest or the game's executable), source (manifest when the port published port.json, environment when read from that port's own variables, none set = its defaults, unknown), version, commit, settings (compared; paths, addresses, user names, secrets and the variables naming files, folders, DLLs, the user or the machine are left out), info (manifest only, recorded and never compared) and fingerprint port_cfg# + 12 hex digits of SHA-256 over the port and its settings. Two series of the same port whose fingerprints differ compare as PORT SETTINGS MISMATCH with the keys that differ; two ports are compared and named. null when not recorded.",
        "collectors": "External collector metrics (metrics/<collector>.jsonl) summarized over the run's sample window [capture_start_qpc_ns, capture_end_qpc_ns): collector, metric, samples, min, mean, p50, p95, max, first and last (time order) and delta = last minus the baseline (the last sample at or before capture_start_qpc_ns), the total over the run of a counter that only grows; delta is null when there is no baseline or the counter went backwards. null when no collector wrote a sample in the window.",
        "upscalers": "Upscaler runtimes loaded inside the title's own process, probed strictly by fixed known DLL names (DLSS/Streamline, FSR, XeSS) via GetModuleHandleW with no module enumeration and no foreign process access. A loaded runtime is not proof of use: titles and ports load some of them without using them (#99); the port's settings say which upscaler is in use. Shown next to the settings seal; null when not probed.",
        "snapshots": "Non-invasive post-run verification PNG snapshots captured after the measured window closes (never inside the measured frames and without hooking DXGI/D3D12) at fixed route poses, with SHA-256 hashes verified by VIrage-App verify. null when not recorded.",
        "frame_generation": format!("Present_Start events (IDs 42/55) of the Microsoft-Windows-DXGI ETW provider for this process only, counted in the measured QPC window on the busiest swap chain, divided by the title frames of the window (CSV rows). ratio >= {} = generated pictures (fg_detected), multiplier_est = round(ratio). No hook, no DXGI object of the title is touched. Needs a member of 'Performance Log Users' or an administrator; otherwise status = unavailable.", framegen::FG_RATIO_THRESHOLD),
        "settings": "The title's settings, only read (never written), at the start and at the end of the measurement: the 117 members of the reflected graphics/advanced/video structures of the settings manager's current block, its base profile (Series S / Series X), the applied output size and scaling mode and the final render size. fingerprint = SHA-256 of 'benchflight.settings.v1\\n' + the canonical JSON of the base profile and every member except display calibration (HDR brightness, black level, gamma) and the adapter/monitor choice. seal: VALIDATED \u{b7} <PRESET> when the run meets config.preset (output size, base profile, motion blur off, frame generation measured off, a valid prewarm run with the same fingerprint, settings applied and unchanged during the run, a valid run); CUSTOM (NON-COMPLIANT: <reasons>) when it does not; CUSTOM / UNRANKED without a preset; NOT RATED (prewarm run) for the prewarm run.",
        "background": background_definition(background::COLUMNS.len()),
    })
}

/// The definition of `background` in documents with this many columns
/// ([`background::COLUMN_COUNTS`]): the older texts stay as they were written.
pub(crate) fn background_definition(columns: usize) -> String {
    let judged_without_windows = "cpu_other_without_windows_avg";
    let (windows, judged) = match columns {
        background::COLUMNS_WITHOUT_WINDOWS => ("", "cpu_other_avg"),
        background::COLUMNS_WITHOUT_DWM => (
            "windows_system_cpu_pct and windows_memory_compression_cpu_pct = the parts of it used by Windows' own System and Memory Compression processes ('Process(System)' and 'Process(Memory Compression)\\% Processor Time', the only two instances read; null when Windows gives no value): they page, zero and compress memory for the title, so cpu_other_without_windows = cpu_other - both. ",
            judged_without_windows,
        ),
        _ => (
            "windows_system_cpu_pct, windows_memory_compression_cpu_pct and windows_dwm_cpu_pct = the parts of it used by Windows' own System, Memory Compression and dwm (desktop compositor) processes ('Process(System)', 'Process(Memory Compression)' and 'Process(dwm)\\% Processor Time', the only three instances read; null when Windows gives no value): they page, zero and compress memory for the title and put its frames on the screen, so cpu_other_without_windows = cpu_other - all three. ",
            judged_without_windows,
        ),
    };
    format!("Every process except the title's, numbers only (no names). Process count: K32EnumProcesses (average and peak). RAM in use by others = installed - available - the title's working set; it therefore includes the kernel, drivers and the file cache in use, and the title's own memory outside its working set (modified pages). CPU of others = system busy time - the title's (GetSystemTimes / GetProcessTimes), as a share of all processors. {}VRAM of others = PDH 'GPU Process Memory(*)\\Local Usage' of every other process on the title's adapter (MiB = 2^20 bytes). GPU, per engine of the title's adapter, from the summed 'GPU Engine(*)\\Utilization Percentage': gpu_game_pct = the title's busiest engine, gpu_contention_pct = the others' share of that engine, gpu_other_pct = the others' busiest engine; Windows attributes engine time per process and under contention those shares can overlap, so a sample whose gpu_game_pct + gpu_contention_pct exceeds {} % is counted in gpu_overlap_samples and decides nothing. One sample every {} s from the start of the measurement plus a 1 s baseline before the run. ELEVATED_BACKGROUND_LOAD when {} >= {} %, the average gpu_contention_pct of the consistent samples >= {} %, vram_other_avg >= max({} MiB, {} x vram_total) or ram_available_min < {} MiB.", windows, background::GPU_OVERLAP_MAX_PCT, background::INTERVAL_S, judged, background::CPU_OTHER_AVG_MAX_PCT, background::GPU_CONTENTION_AVG_MAX_PCT, background::VRAM_OTHER_AVG_MAX_MIB, background::VRAM_OTHER_AVG_MAX_SHARE, background::RAM_AVAILABLE_MIN_MIB)
}

/// The `top_spikes` array.
pub fn spikes_json(spikes: &[Spike]) -> Value {
    Value::Array(
        spikes
            .iter()
            .map(|p| {
                json!({
                    "rank": p.rank,
                    "frame_idx": p.frame_idx,
                    "t_s": round(p.t_s, 6),
                    "dt_ms": round(p.dt_ms, 4),
                    "local_median_ms": round(p.local_median_ms, 4),
                    "x": round(f64::from(p.pos.x), 3),
                    "y": round(f64::from(p.pos.y), 3),
                    "z": round(f64::from(p.pos.z), 3),
                    "sys_pause": p.sys_pause,
                    "streaming": p.streaming(),
                })
            })
            .collect(),
    )
}

impl RunReport {
    /// Computes statistics, spikes, streaming episodes and the cold-cache
    /// data from the measured frames. The `.asi` passes the rows parsed back
    /// from its own CSV, so the verifier recomputes exactly the same values.
    pub fn set_frames(&mut self, frames: &[FrameSample]) {
        let dt: Vec<f64> = frames.iter().map(|f| f.dt_ms).collect();
        self.stats = stats::compute(&dt);
        self.spikes = analysis::top_spikes(frames);
        self.early_compile_spikes = analysis::early_compile_spikes(frames);
        self.streaming = analysis::streaming_info(frames);
    }

    /// Metres of the route covered by the measurement: the route speed
    /// times the route time (at most the duration), at most the route's
    /// length, computed from the rounded members of the document so the
    /// verifier gets the same number.
    pub fn flown_m(&self) -> f64 {
        flown_m(
            round(self.route.speed_kmh, 3),
            round(self.route_time_s, 4),
            self.route.duration_s,
            round(self.route.length_m, 2),
        )
    }

    pub fn suspected_cold_cache(&self) -> bool {
        analysis::suspected_cold_cache(self.early_compile_spikes, self.warmup.settle_spikes)
    }

    /// What the settings seal depends on besides the settings.
    pub fn facts(&self, config: &Config) -> RunFacts {
        RunFacts {
            preset: config.preset,
            is_warmup_run: self.is_warmup_run,
            valid: self.valid,
            invalid_reason: self.invalid_reason.clone(),
            frame_generation: self.frame_generation.clone(),
        }
    }

    /// The `run_NN.json` document (schema `virage.run` v1).
    pub fn to_json(&self, config: &Config) -> Value {
        let s = self.stats.as_ref();
        let m = |f: fn(&FrameStats) -> f64, d| num(s.map(f), d);
        let c = |f: fn(&FrameStats) -> usize| s.map_or(Value::Null, |s| json!(f(s)));
        let rows = self.telemetry.rows();
        let [vram_peak, shared_peak, ram_peak, commit_peak] = telemetry_peaks(&rows);
        let mut doc = json!({
            "schema": RUN_SCHEMA,
            "schema_version": SCHEMA_VERSION,
            "mod": { "name": MOD_NAME, "version": env!("CARGO_PKG_VERSION") },
            "run": {
                "index": self.run_index,
                "of": self.runs_planned,
                "series_id": self.series_id,
                "started_utc": self.started_utc,
                "measurement_start_utc": self.measurement_start_utc,
                "qpc_hz": self.qpc_window.map(|w| w.qpc_hz),
                "capture_start_qpc_ticks": self.qpc_window.map(|w| w.start_ticks),
                "capture_end_qpc_ticks": self.qpc_window.map(|w| w.end_ticks),
                "capture_start_qpc_ns": self.qpc_window.and_then(QpcWindow::start_ns),
                "capture_end_qpc_ns": self.qpc_window.and_then(QpcWindow::end_ns),
                "label": self.label,
            },
            "route": self.route.to_json(),
            "build": {
                "title_build": self.build.title_build,
                "verified": self.build.verified,
                "image_base": format!("{:#x}", self.build.image_base),
                "base_source": self.build.base_source,
                "pe_timestamp": self.build.pe_timestamp.map(|t| format!("{t:#010x}")),
                "sites": self.build.sites.iter().map(|(k, v)| json!({ "name": k, "status": v })).collect::<Vec<_>>(),
            },
            "system": {
                "os": self.system.os,
                "os_build": self.system.os_build,
                "cpu": self.system.cpu,
                "logical_cores": self.system.logical_cores,
                "ram_mb": self.system.ram_mb,
                "gpus": self.system.gpus.iter().map(GpuInfo::to_json).collect::<Vec<_>>(),
                "host_exe": self.system.host_exe,
            },
            "config": config_json(config),
            "measurement": measurement_json(),
            "is_warmup_run": self.is_warmup_run,
            "valid": self.valid,
            "invalid_reason": self.invalid_reason,
            "frames": s.map_or(0, |s| s.frames),
            "duration_s": m(|s| s.duration_s, 4),
            "avg_fps": m(|s| s.avg_fps, 3),
            "native_engine_fps": m(|s| s.avg_fps, 3),
            "avg_ms": m(|s| s.avg_ms, 4),
            "best_ms": m(|s| s.best_ms, 4),
            "p50_ms": m(|s| s.p50_ms, 4),
            "p95_ms": m(|s| s.p95_ms, 4),
            "p99_ms": m(|s| s.p99_ms, 4),
            "p99_9_ms": m(|s| s.p99_9_ms, 4),
            "worst_ms": m(|s| s.worst_ms, 4),
            "low_1pct_avg_fps": m(|s| s.low_1pct_avg_fps, 3),
            "low_0_1pct_avg_fps": m(|s| s.low_0_1pct_avg_fps, 3),
            "p99_fps": m(|s| s.p99_fps, 3),
            "p99_9_fps": m(|s| s.p99_9_fps, 3),
            "delta_p95_ms": m(|s| s.delta_p95_ms, 4),
            "stutter_pct": m(|s| s.stutter_pct, 4),
            "stutter_frames": c(|s| s.stutter_frames),
            "hitches_50ms": c(|s| s.hitches_50ms),
            "hitches_100ms": c(|s| s.hitches_100ms),
            "hitches_250ms": c(|s| s.hitches_250ms),
            "top_spikes": spikes_json(&self.spikes),
            "suspected_cold_cache": self.suspected_cold_cache(),
            "cold_cache": {
                "suspected": self.suspected_cold_cache(),
                "spike_ms": analysis::COMPILE_SPIKE_MS,
                "early_window_s": analysis::EARLY_WINDOW_MS / 1000.0,
                "early_spikes": self.early_compile_spikes,
                "warmup_settle_s": analysis::WARMUP_SETTLE_MS / 1000.0,
                "warmup_spikes": self.warmup.settle_spikes,
            },
            "warmup": {
                "frames": self.warmup.frames,
                "duration_s": round(self.warmup.duration_ms / 1000.0, 4),
                "worst_ms": round(self.warmup.worst_ms, 4),
                "excluded_from_stats": true,
            },
            "route_time_s": round(self.route_time_s, 4),
            "flown_m": self.flown_m(),
            "first_flight_in_process": self.first_flight_in_process,
            "streaming_pauses": self.streaming.pauses,
            "streaming_pause_frames": self.streaming.frames,
            "streaming_pause_ms": round(self.streaming.total_ms, 3),
            "longest_streaming_pause_ms": round(self.streaming.longest_ms, 3),
            "duplicate_camera_commits": self.duplicate_commits,
            "restore_error_m": num(self.restore_error_m, 4),
            "restore": { "player": self.player_restored, "environment": self.environment_restored },
            "vram_peak_mb": vram_peak,
            "shared_vram_peak_mb": shared_peak,
            "process_ram_peak_mb": ram_peak,
            "commit_peak_mb": commit_peak,
            "telemetry": {
                "source": self.telemetry.source,
                "interval_s": TELEMETRY_INTERVAL_S,
                "adapter": self.telemetry.adapter,
                "vram_budget_mb": num(self.telemetry.vram_budget_mb, 1),
                "shared_vram_budget_mb": num(self.telemetry.shared_vram_budget_mb, 1),
                "samples": rows.len(),
                "columns": TELEMETRY_COLUMNS,
                "series": rows,
            },
            "frame_generation": self.frame_generation.to_json(),
            "background": self.background.as_ref().map_or(Value::Null, BackgroundLoad::to_json),
            "settings": self.settings.to_json(&self.facts(config)),
            "overlay": self.overlay.map_or(Value::Null, OverlayRecord::to_json),
            "story_intro": self.story_intro.map_or(Value::Null, |s| Value::from(s.key())),
            "passes": if self.passes.is_empty() {
                Value::Null
            } else {
                Value::Array(self.passes.iter().map(PassSummary::to_json).collect())
            },
            "port_settings": self.port_settings.as_ref().map_or(Value::Null, crate::port_settings::PortSettings::to_json),
            "collectors": if self.collectors.is_empty() {
                Value::Null
            } else {
                Value::Array(self.collectors.iter().map(crate::collectors::CollectorMetricSummary::to_run_json).collect())
            },
            "upscalers": self.upscalers.as_ref().map_or(Value::Null, UpscalerRecord::to_json),
            "snapshots": self.snapshots.as_ref().map_or(Value::Null, SnapshotsRecord::to_json),
            "definitions": definitions_json(),
            "notes": self.notes,
            "integrity": {
                "mod_sha256": self.integrity.mod_sha256,
                "port_binary_sha256": self.integrity.port_binary_sha256,
                "route_sha256": self.integrity.route_sha256,
                "csv_sha256": self.integrity.csv_sha256,
                "report_sha256": "",
            },
        });
        // Free text (notes, reasons) may quote a path: no account name.
        crate::privacy::redact_json(&mut doc);
        let hash = report_sha256(&doc);
        doc["integrity"]["report_sha256"] = json!(hash);
        doc
    }

    /// Short, copy-paste friendly plain-text summary (UTF-8; ASCII except
    /// the middle dot of a `VALIDATED · <PRESET>` seal).
    pub fn to_txt(&self, config: &Config) -> String {
        let run = if self.is_warmup_run {
            "PREWARM run (not measured)".to_owned()
        } else {
            format!("run {}/{}", self.run_index, self.runs_planned)
        };
        let mut t = format!(
            "VIrage {} | {} ({}, {:.0} s @ {:.0} km/h) | {run} | {}\n",
            env!("CARGO_PKG_VERSION"),
            self.route.name,
            self.route.mode,
            self.route.duration_s,
            self.route.speed_kmh,
            if self.valid {
                "VALID".to_owned()
            } else {
                format!(
                    "INVALID ({})",
                    self.invalid_reason.as_deref().unwrap_or("?")
                )
            },
        );
        let label = if self.label.is_empty() {
            String::new()
        } else {
            format!(" | label {}", self.label)
        };
        t += &format!(
            "Host {}{} | build {} {} (base {:#x}, {})\n",
            self.system.host_exe,
            label,
            self.build.title_build,
            if self.build.verified {
                "verified"
            } else {
                "UNVERIFIED"
            },
            self.build.image_base,
            self.build.base_source
        );
        t += &format!(
            "{} | {} | {} GiB RAM | {} ({})\n",
            self.system.cpu,
            if self.system.gpus.is_empty() {
                "GPU ?".to_owned()
            } else {
                self.system
                    .gpus
                    .iter()
                    .map(GpuInfo::short)
                    .collect::<Vec<_>>()
                    .join(" + ")
            },
            (self.system.ram_mb + 512) / 1024,
            self.system.os,
            self.system.os_build
        );
        match &self.stats {
            Some(s) => {
                t += &format!(
                    "Native engine FPS {:.1} (frame generation not counted) | 1% low: avg {:.1} / pctl {:.1} | 0.1% low: avg {:.1} / pctl {:.1}\n",
                    s.avg_fps,
                    s.low_1pct_avg_fps,
                    s.p99_fps,
                    s.low_0_1pct_avg_fps,
                    s.p99_9_fps
                );
                t += &format!(
                    "Frame ms: P50 {:.2} | P95 {:.2} | P99 {:.2} | P99.9 {:.2} | worst {:.2} | dP95 {:.2}\n",
                    s.p50_ms, s.p95_ms, s.p99_ms, s.p99_9_ms, s.worst_ms, s.delta_p95_ms
                );
                t += &format!(
                    "Stutter {:.2} % of time ({} frames > {}x local median) | hitches >50 ms {} | >100 ms {} | >250 ms {}\n",
                    s.stutter_pct,
                    s.stutter_frames,
                    stats::STUTTER_FACTOR,
                    s.hitches_50ms,
                    s.hitches_100ms,
                    s.hitches_250ms
                );
                if !self.spikes.is_empty() {
                    let list: Vec<String> = self
                        .spikes
                        .iter()
                        .map(|p| {
                            format!(
                                "#{} {:.1} ms @ {:.2} s ({:.1}, {:.1}, {:.1}){}",
                                p.rank,
                                p.dt_ms,
                                p.t_s,
                                p.pos.x,
                                p.pos.y,
                                p.pos.z,
                                if p.streaming() { " streaming" } else { "" }
                            )
                        })
                        .collect();
                    t += &format!("Worst spikes: {}\n", list.join(" | "));
                }
                t += &format!(
                    "Frames {} in {:.2} s | flown {:.1} m of {:.1} m",
                    s.frames,
                    s.duration_s,
                    self.flown_m(),
                    self.route.length_m
                );
            }
            None => t += "No measured frames",
        }
        t += &format!(
            " | streaming pauses {} ({:.1} ms) | restore error {}\n",
            self.streaming.pauses,
            self.streaming.total_ms,
            self.restore_error_m
                .map_or("n/a".to_owned(), |e| format!("{e:.3} m"))
        );
        let [vram, shared, ram, commit] = telemetry_peaks(&self.telemetry.rows());
        if ram.is_some() {
            let mb = |v: Option<f64>| v.map_or("n/a".to_owned(), |v| format!("{v:.0} MiB"));
            t += &format!(
                "Memory peaks: VRAM {} (budget {}) | shared VRAM {} | process RAM {} | commit {}\n",
                mb(vram),
                mb(self.telemetry.vram_budget_mb),
                mb(shared),
                mb(ram),
                mb(commit)
            );
        }
        t += &format!("Frame generation: {}\n", self.frame_generation.describe());
        if let Some(o) = self.overlay {
            t += &format!("Overlay: {}\n", o.describe());
        }
        if let Some(s) = self.story_intro {
            t += &format!("Story introduction at the start: {}\n", s.describe());
        }
        let s = self.settings.to_json(&self.facts(config));
        t += &format!(
            "Settings: {} | {}\n",
            s["seal"].as_str().unwrap_or("?"),
            s["label"]
                .as_str()
                .map_or_else(|| format!("not read ({})", s["status"].as_str().unwrap_or("?")), str::to_owned)
        );
        if let Some(u) = &self.upscalers {
            t += &format!("Upscaler runtimes loaded (not proof of use): {}\n", u.short());
        }
        if let Some(sn) = &self.snapshots
            && (sn.enabled || !sn.items.is_empty())
        {
            t += &format!(
                "Verification snapshots: {} ({} image(s))\n",
                sn.status,
                sn.items.len()
            );
        }
        match &self.background {
            Some(b) => {
                let s = b.summary();
                let n = |v: Option<f64>, unit: &str| v.map_or("n/a".to_owned(), |v| format!("{v:.1}{unit}"));
                t += &format!(
                    "Background: {} | other processes avg {} / peak {} | CPU others avg {} / peak {} (without Windows' own avg {}: System avg {}, Memory Compression avg {}, dwm avg {}) | VRAM others avg {} of {} | RAM available min {}\n",
                    b.verdict_text(),
                    n(s.process_count_avg, ""),
                    s.process_count_peak.map_or("n/a".to_owned(), |v| format!("{v:.0}")),
                    n(s.cpu_other_avg_pct, " %"),
                    n(s.cpu_other_peak_pct, " %"),
                    n(s.cpu_other_without_windows_avg_pct, " %"),
                    n(s.windows_system_cpu_avg_pct, " %"),
                    n(s.windows_memory_compression_cpu_avg_pct, " %"),
                    n(s.windows_dwm_cpu_avg_pct, " %"),
                    n(s.vram_other_avg_mib, " MiB"),
                    n(b.vram_total_mib, " MiB"),
                    n(s.ram_available_min_mib, " MiB"),
                );
                t += &format!(
                    "Background GPU: title's busiest engine avg {} | others on it avg {} (consistent samples) | others' busiest engine avg {} | attribution {}\n",
                    n(s.gpu_game_avg_pct, " %"),
                    n(s.gpu_contention_avg_pct, " %"),
                    n(s.gpu_other_avg_pct, " %"),
                    background::gpu_attribution(&s),
                );
            }
            None => t += "Background: not sampled\n",
        }
        if self.first_flight_in_process && !self.is_warmup_run {
            t += "COLD START: the first flight of this game process - its caches started cold (warmup_runs = 1 flies a prewarm run first)\n";
        }
        if self.suspected_cold_cache() {
            t += &format!(
                "COLD CACHE SUSPECTED: {} early + {} warm-up spikes > {} ms (shader compilation?) - repeat the run for comparable numbers\n",
                self.early_compile_spikes,
                self.warmup.settle_spikes,
                analysis::COMPILE_SPIKE_MS
            );
        }
        for n in &self.notes {
            t += &format!("Note: {n}\n");
        }
        // The same rule as the JSON: no folder of a quoted absolute path.
        crate::privacy::redact_paths(&t).into_owned()
    }
}

/// The `# key: value` lines at the top of `run_NN.csv`, derived from the
/// run document (the writer and the verifier call this same function, so
/// they can never disagree). Only members that do not depend on the frame
/// statistics or on the CSV hash are used.
pub fn csv_meta(doc: &Value) -> Vec<(String, String)> {
    let fg = doc
        .get("frame_generation")
        .and_then(FrameGenCheck::from_json)
        .map_or_else(|| "FG:? (not recorded)".to_owned(), |f| f.describe());
    let bg = doc
        .get("background")
        .filter(|v| !v.is_null())
        .map_or_else(|| "n/a (not sampled)".to_owned(), background::verdict_from_json);
    let seal = crate::settings::seal_of(doc).unwrap_or("n/a (not recorded)").to_owned();
    let label = match doc.pointer("/settings/label").and_then(Value::as_str) {
        Some(l) => l.to_owned(),
        None => format!(
            "n/a ({})",
            doc.pointer("/settings/status").and_then(Value::as_str).unwrap_or("not recorded")
        ),
    };
    let csv_key = if doc.get("schema").and_then(Value::as_str) == Some(LEGACY_RUN_SCHEMA) {
        "benchflight_csv"
    } else {
        "virage_csv"
    };
    let mut lines = vec![
        (csv_key, CSV_VERSION.to_string()),
        ("frame_generation", fg),
        ("system_cleanliness", bg),
        ("settings_seal", seal),
        ("settings_label", label),
    ];
    // Only in documents that record it, so older CSVs keep their header.
    if let Some(s) = doc.get("story_intro") {
        lines.push(("story_intro", s.as_str().unwrap_or("n/a (not checked)").to_owned()));
    }
    // One line each: a line break inside a value becomes a space here, so
    // the writer and the verifier see the same text.
    lines.into_iter().map(|(k, v)| (k.to_owned(), v.replace(['\r', '\n'], " "))).collect()
}

/// Completes `report` from the measured frames exactly as the `.asi` does:
/// the CSV gets the [`csv_meta`] lines of the report itself, its rows are
/// parsed back and analysed (so the verifier recomputes the very same
/// numbers from the file), and the CSV hash covers the exact bytes. Returns
/// the CSV text and the run document.
pub fn finish_run(report: &mut RunReport, frames: &[FrameSample], config: &Config) -> Result<(String, Value), String> {
    // Samples taken after the last measured frame (a run ended by the
    // watchdog keeps sampling until it fires) are not of the measurement.
    let end_s = frames.last().map_or(0.0, |f| f.elapsed_ms / 1000.0);
    let before = report.telemetry.samples.len();
    report.telemetry.samples.retain(|s| s.t_s <= end_s + TELEMETRY_INTERVAL_S);
    let late_memory = before - report.telemetry.samples.len();
    let late_background = report.background.as_mut().map_or(0, |b| {
        let before = b.samples.len();
        b.samples.retain(|s| s.t_s <= end_s + background::INTERVAL_S);
        before - b.samples.len()
    });
    if late_memory + late_background > 0 {
        report.notes.push(format!(
            "{late_memory} memory and {late_background} background sample(s) after the last measured frame left out"
        ));
    }
    let meta = csv_meta(&report.to_json(config));
    let csv = frames_csv(frames, &meta);
    let rows = crate::verify::parse_csv(&csv).map_err(|e| format!("own CSV did not parse back: {e}"))?;
    report.set_frames(&rows);
    report.integrity.csv_sha256 = sha256_hex(csv.as_bytes());
    let doc = report.to_json(config);
    if csv_meta(&doc) != meta {
        return Err("CSV header lines changed while the run was finished".into());
    }
    Ok((csv, doc))
}

/// The `inst_fps` column: `1000 / dt_ms` with two decimals (`0.00` for a
/// frame time that is not positive). The writer and the verifier call this
/// same function on the same `dt_ms` (the engine's frame times have the
/// CSV's 0.0001 ms resolution, so the parsed value is the written one).
pub fn inst_fps_text(dt_ms: f64) -> String {
    format!("{:.2}", if dt_ms > 0.0 { 1000.0 / dt_ms } else { 0.0 })
}

/// `run_NN.csv`: the [`csv_meta`] lines, the column header, then one row
/// per measured engine frame.
pub fn frames_csv(frames: &[FrameSample], meta: &[(String, String)]) -> String {
    let mut out = String::with_capacity(64 * (frames.len() + 1) + 256);
    for (k, v) in meta {
        // `csv_meta` values hold no line break; any other caller's neither.
        let v = v.replace(['\r', '\n'], " ");
        out.push_str(&format!("# {k}: {v}\n"));
    }
    out.push_str(CSV_HEADER);
    out.push('\n');
    for (i, f) in frames.iter().enumerate() {
        out.push_str(&format!(
            "{i},{:.3},{:.4},{},{:.3},{:.3},{:.3},{},{}\n",
            f.elapsed_ms,
            f.dt_ms,
            inst_fps_text(f.dt_ms),
            f.pos.x,
            f.pos.y,
            f.pos.z,
            f.sys_pause,
            u8::from(f.live)
        ));
    }
    out
}

/// `run_01`, `run_02`, ...
pub fn run_stem(index: u32) -> String {
    format!("run_{index:02}")
}

/// Folder name of a series: `20261213-101500Z_city_60s[_label]`.
pub fn series_folder_name(started_utc: &str, route: &str, label: &str) -> String {
    let stamp: String = started_utc
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(14)
        .collect();
    let stamp = if stamp.len() == 14 {
        format!("{}-{}Z", &stamp[..8], &stamp[8..])
    } else {
        "unknown".into()
    };
    let clean = |s: &str| -> String { name_part(s, 48) };
    let mut name = format!("{stamp}_{}", clean(route));
    if !label.is_empty() {
        name = format!("{name}_{}", clean(label));
    }
    name
}

/// One part of a folder or series name: ASCII letters, digits, `-` and `.`
/// (anything else becomes `_`), at most `max` characters, and never ending
/// in a dot (Windows drops trailing dots from folder names, so the folder
/// would differ from the series ID; `..` would name the parent folder).
pub fn name_part(s: &str, max: usize) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '.') { c } else { '_' })
        .take(max)
        .collect();
    let dots = out.len() - out.trim_end_matches('.').len();
    out.truncate(out.len() - dots);
    out.extend(std::iter::repeat_n('_', dots));
    out
}

/// The series ID of a folder the runner named (its fresh-process mode):
/// the folder name, reduced to the characters of [`name_part`].
/// Splits on both `\` and `/` so Windows folder paths work identically on Linux.
pub fn series_id_of_folder(folder: &std::path::Path) -> String {
    let raw = folder.to_string_lossy();
    let trimmed = raw.trim_end_matches(['\\', '/']);
    let name = match trimmed.rsplit_once(['\\', '/']) {
        Some((_, tail)) => tail,
        None => {
            let b = trimmed.as_bytes();
            if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                ""
            } else {
                trimmed
            }
        }
    };
    let id = name_part(name, 160);
    if id.is_empty() { "unknown".into() } else { id }
}

/// ISO 8601 UTC (`2026-12-13T10:15:00Z`) from Unix seconds.
pub fn utc_iso8601(unix_s: u64) -> String {
    let days = (unix_s / 86_400) as i64;
    let rem = unix_s % 86_400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

/// `utc_iso8601` with milliseconds: `2026-12-13T14:33:25.123Z`.
pub fn utc_iso8601_ms(unix_ms: u64) -> String {
    let s = utc_iso8601(unix_ms / 1000);
    format!("{}.{:03}Z", &s[..s.len() - 1], unix_ms % 1000)
}

/// Required top-level members of a v1 run document and their JSON types
/// (`n` number, `s` string, `b` bool, `o` object, `a` array, `?` = or null).
pub const RUN_REQUIRED: &[(&str, &str)] = &[
    ("schema", "s"),
    ("schema_version", "n"),
    ("mod", "o"),
    ("run", "o"),
    ("route", "o"),
    ("build", "o"),
    ("system", "o"),
    ("config", "o"),
    ("measurement", "o"),
    ("is_warmup_run", "b"),
    ("valid", "b"),
    ("invalid_reason", "s?"),
    ("frames", "n"),
    ("duration_s", "n?"),
    ("avg_fps", "n?"),
    ("native_engine_fps", "n?"),
    ("avg_ms", "n?"),
    ("best_ms", "n?"),
    ("p50_ms", "n?"),
    ("p95_ms", "n?"),
    ("p99_ms", "n?"),
    ("p99_9_ms", "n?"),
    ("worst_ms", "n?"),
    ("low_1pct_avg_fps", "n?"),
    ("low_0_1pct_avg_fps", "n?"),
    ("p99_fps", "n?"),
    ("p99_9_fps", "n?"),
    ("delta_p95_ms", "n?"),
    ("stutter_pct", "n?"),
    ("stutter_frames", "n?"),
    ("hitches_50ms", "n?"),
    ("hitches_100ms", "n?"),
    ("hitches_250ms", "n?"),
    ("top_spikes", "a"),
    ("suspected_cold_cache", "b"),
    ("cold_cache", "o"),
    ("warmup", "o"),
    ("route_time_s", "n"),
    ("flown_m", "n"),
    ("first_flight_in_process", "b"),
    ("streaming_pauses", "n"),
    ("streaming_pause_frames", "n"),
    ("streaming_pause_ms", "n"),
    ("longest_streaming_pause_ms", "n"),
    ("duplicate_camera_commits", "n"),
    ("restore_error_m", "n?"),
    ("restore", "o"),
    ("vram_peak_mb", "n?"),
    ("shared_vram_peak_mb", "n?"),
    ("process_ram_peak_mb", "n?"),
    ("commit_peak_mb", "n?"),
    ("telemetry", "o"),
    ("frame_generation", "o"),
    ("background", "o?"),
    ("settings", "o"),
    ("definitions", "o"),
    ("notes", "a"),
    ("integrity", "o"),
];

fn type_ok(v: Option<&Value>, ty: &str) -> bool {
    let nullable = ty.ends_with('?');
    match v {
        None => false,
        Some(Value::Null) => nullable,
        Some(v) => match &ty[..1] {
            "n" => v.is_number(),
            "s" => v.is_string(),
            "b" => v.is_boolean(),
            "o" => v.is_object(),
            "a" => v.is_array(),
            _ => false,
        },
    }
}

/// `2026-12-13T14:33:25.123Z`: the form of [`utc_iso8601_ms`].
fn is_utc_ms(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 24
        && b.iter().enumerate().all(|(i, &c)| match i {
            4 | 7 => c == b'-',
            10 => c == b'T',
            13 | 16 => c == b':',
            19 => c == b'.',
            23 => c == b'Z',
            _ => c.is_ascii_digit(),
        })
}


/// One `collectors` entry: the schema's members, and figures that agree with
/// each other (`min <= p50 <= p95 <= max`, `first`/`last`/`mean` within
/// `[min, max]`, `delta` null or not negative).
fn collector_summary_ok(c: &Value) -> Result<(), String> {
    const KEYS: [&str; 11] = ["collector", "metric", "samples", "min", "mean", "p50", "p95", "max", "first", "last", "delta"];
    let o = c.as_object().ok_or("not an object")?;
    if o.len() != KEYS.len() || !KEYS.iter().all(|k| o.contains_key(*k)) {
        return Err(format!("members must be exactly {}", KEYS.join(", ")));
    }
    for k in ["collector", "metric"] {
        if !o[k].as_str().is_some_and(|s| !s.is_empty()) {
            return Err(format!("`{k}` must be a non-empty string"));
        }
    }
    if !o["samples"].as_u64().is_some_and(|n| n >= 1) {
        return Err("`samples` must be an integer >= 1".into());
    }
    let num = |k: &str| o[k].as_f64().ok_or_else(|| format!("`{k}` must be a number"));
    let (min, mean, p50, p95, max, first, last) =
        (num("min")?, num("mean")?, num("p50")?, num("p95")?, num("max")?, num("first")?, num("last")?);
    // Figures are rounded to 4 decimals.
    let eps = 1e-3;
    let le = |a: f64, b: f64| a <= b + eps;
    if !(le(min, p50) && le(p50, p95) && le(p95, max)) {
        return Err("min <= p50 <= p95 <= max does not hold".into());
    }
    if ![mean, first, last].iter().all(|&v| le(min, v) && le(v, max)) {
        return Err("mean, first and last must lie within [min, max]".into());
    }
    match &o["delta"] {
        Value::Null => {}
        d => match d.as_f64() {
            Some(d) if d >= 0.0 => {}
            _ => return Err("`delta` must be null or a number >= 0".into()),
        },
    }
    Ok(())
}
/// Checks a document against the v1 run schema (members, types, and the
/// invariants a consumer relies on). Returns every problem found.
pub fn validate_run(doc: &Value) -> Result<(), Vec<String>> {
    let mut errs = Vec::new();
    for (k, ty) in RUN_REQUIRED {
        if !type_ok(doc.get(*k), ty) {
            errs.push(format!("`{k}` missing or not of type {ty}"));
        }
    }
    let schema = doc.get("schema").and_then(Value::as_str);
    let mod_name = doc.pointer("/mod/name").and_then(Value::as_str);
    if !schema.is_some_and(is_run_schema) {
        errs.push("schema must be virage.run (or legacy benchflight.run)".into());
    }
    if doc.get("schema_version").and_then(Value::as_u64) != Some(SCHEMA_VERSION) {
        errs.push("schema_version must be 1".into());
    }
    if !mod_name.is_some_and(is_mod_name) {
        errs.push("`/mod/name` must be VIrage (or legacy BenchFlight)".into());
    } else if let (Some(s), Some(m)) = (schema, mod_name)
        && is_run_schema(s)
        && !run_schema_matches_mod_name(s, m)
    {
        errs.push(format!("schema `{s}` does not match `/mod/name` `{m}`"));
    }
    if !doc.pointer("/mod/version").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
        errs.push("`/mod/version` must be a non-empty string".into());
    }
    for path in [
        "/route/name",
        "/route/sha256",
        "/route/mode",
        "/build/title_build",
        "/build/image_base",
        "/system/host_exe",
        "/run/series_id",
        "/run/started_utc",
        "/measurement/frame_source",
        "/telemetry/source",
        "/frame_generation/method",
        "/frame_generation/status",
        "/settings/method",
        "/settings/status",
        "/settings/seal",
    ] {
        if !doc.pointer(path).is_some_and(Value::is_string) {
            errs.push(format!("`{path}` must be a string"));
        }
    }
    if let Some(mode) = doc.pointer("/route/mode").and_then(Value::as_str)
        && !matches!(mode, "player_flight" | "camera" | "static_camera")
    {
        errs.push(format!(
            "`/route/mode` must be player_flight, camera or static_camera (got `{mode}`)"
        ));
    }
    for path in [
        "/run/index",
        "/run/of",
        "/route/duration_s",
        "/warmup/frames",
        "/cold_cache/early_spikes",
        "/cold_cache/warmup_spikes",
        "/telemetry/samples",
    ] {
        if !doc.pointer(path).is_some_and(Value::is_number) {
            errs.push(format!("`{path}` must be a number"));
        }
    }
    match doc.pointer("/run/measurement_start_utc") {
        Some(Value::Null) => {}
        Some(Value::String(t)) if is_utc_ms(t) => {}
        _ => errs.push("`/run/measurement_start_utc` must be null or UTC with milliseconds (2026-12-13T14:33:25.123Z)".into()),
    }
    let qpc_fields = [
        doc.pointer("/run/qpc_hz"),
        doc.pointer("/run/capture_start_qpc_ticks"),
        doc.pointer("/run/capture_end_qpc_ticks"),
        doc.pointer("/run/capture_start_qpc_ns"),
        doc.pointer("/run/capture_end_qpc_ns"),
    ];
    if qpc_fields.iter().any(|f| f.is_some_and(|v| !v.is_null())) {
        match (
            qpc_fields[0].and_then(Value::as_u64),
            qpc_fields[1].and_then(Value::as_u64),
            qpc_fields[2].and_then(Value::as_u64),
            qpc_fields[3].and_then(Value::as_u64),
            qpc_fields[4].and_then(Value::as_u64),
        ) {
            (Some(hz), Some(start_ticks), Some(end_ticks), Some(start_ns), Some(end_ns)) => {
                if hz == 0 {
                    errs.push("`/run/qpc_hz` must be > 0".into());
                }
                if start_ticks > end_ticks {
                    errs.push("`/run/capture_start_qpc_ticks` must be <= `/run/capture_end_qpc_ticks`".into());
                }
                if hz > 0 {
                    if qpc_to_ns(start_ticks, hz) != Some(start_ns) {
                        errs.push("`/run/capture_start_qpc_ns` does not match qpc_to_ns(capture_start_qpc_ticks, qpc_hz)".into());
                    }
                    if qpc_to_ns(end_ticks, hz) != Some(end_ns) {
                        errs.push("`/run/capture_end_qpc_ns` does not match qpc_to_ns(capture_end_qpc_ticks, qpc_hz)".into());
                    }
                }
            }
            _ => errs.push(
                "when any `/run/*qpc*` field is non-null, all five (`qpc_hz`, `capture_start_qpc_ticks`, `capture_end_qpc_ticks`, `capture_start_qpc_ns`, `capture_end_qpc_ns`) must be non-null unsigned integers".into(),
            ),
        }
    }
    // Absent or null in documents written before the overlay was recorded.
    match doc.get("overlay") {
        None | Some(Value::Null) => {}
        Some(o) => {
            let mode = o.get("mode").and_then(Value::as_str);
            let shown = o.get("shown_while_measuring").and_then(Value::as_bool);
            let well_formed = o.as_object().is_some_and(|m| m.len() == 2)
                && mode.is_some_and(|m| ["on", "between_runs", "off"].contains(&m))
                && shown.is_some();
            if !well_formed {
                errs.push("`overlay` must be null or {mode: on|between_runs|off, shown_while_measuring: bool}".into());
            } else if mode == Some("off") && shown == Some(true) {
                errs.push("an overlay that is off was never on screen".into());
            }
        }
    }
    match doc.get("port_settings") {
        None | Some(Value::Null) => {}
        Some(p) => {
            if let Err(e) = crate::port_settings::check_recorded(p) {
                errs.push(format!("port_settings: {e}"));
            }
        }
    }
    // Absent or null in documents written before collector summaries existed.
    match doc.get("collectors") {
        None | Some(Value::Null) => {}
        Some(Value::Array(list)) => {
            for (i, c) in list.iter().enumerate() {
                if let Err(e) = collector_summary_ok(c) {
                    errs.push(format!("collectors[{i}]: {e}"));
                }
            }
        }
        Some(_) => errs.push("`collectors` must be null or an array".into()),
    }
    // Absent in documents written before it was recorded.
    match doc.get("story_intro") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if StoryIntro::from_key(s).is_some() => {}
        Some(_) => errs.push("`story_intro` must be null, not_running, running or unknown".into()),
    }
    if let Some(passes) = doc.get("passes")
        && !passes.is_null()
    {
        match passes.as_array() {
            Some(list) => {
                for (i, p) in list.iter().enumerate() {
                    if !p.is_object() {
                        errs.push(format!("`/passes/{i}` must be an object"));
                        continue;
                    }
                    if !p.get("index").is_some_and(Value::is_u64) {
                        errs.push(format!("`/passes/{i}/index` must be an unsigned integer"));
                    }
                    if !p.get("name").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
                        errs.push(format!("`/passes/{i}/name` must be a non-empty string"));
                    }
                    if !p.get("frames").is_some_and(Value::is_u64) {
                        errs.push(format!("`/passes/{i}/frames` must be an unsigned integer"));
                    }
                    if !p.get("duration_s").and_then(Value::as_f64).is_some_and(|d| d.is_finite() && d >= 0.0) {
                        errs.push(format!("`/passes/{i}/duration_s` must be a non-negative number"));
                    }
                    for metric in ["avg_fps", "p50_ms", "p95_ms", "p99_ms", "low_1pct_avg_fps"] {
                        if let Some(mv) = p.get(metric)
                            && !mv.is_null()
                            && !mv.as_f64().is_some_and(|v| v.is_finite() && v >= 0.0)
                        {
                            errs.push(format!("`/passes/{i}/{metric}` must be null or a non-negative number"));
                        }
                    }
                    let pq = [
                        p.get("qpc_hz"),
                        p.get("capture_start_qpc_ticks"),
                        p.get("capture_end_qpc_ticks"),
                        p.get("capture_start_qpc_ns"),
                        p.get("capture_end_qpc_ns"),
                    ];
                    let outer_hz = doc.pointer("/run/qpc_hz").and_then(Value::as_u64);
                    let frames = p.get("frames").and_then(Value::as_u64).unwrap_or(0);
                    if pq.iter().any(|f| f.is_some_and(|v| !v.is_null())) {
                        match (
                            pq[0].and_then(Value::as_u64),
                            pq[1].and_then(Value::as_u64),
                            pq[2].and_then(Value::as_u64),
                            pq[3].and_then(Value::as_u64),
                            pq[4].and_then(Value::as_u64),
                        ) {
                            (Some(hz), Some(st), Some(en), Some(sns), Some(ens))
                                if hz > 0
                                    && outer_hz.is_none_or(|ohz| hz == ohz)
                                    && (st < en || (frames == 0 && st == en))
                                    && (sns < ens || (frames == 0 && sns == ens))
                                    && qpc_to_ns(st, hz) == Some(sns)
                                    && qpc_to_ns(en, hz) == Some(ens) => {}
                            _ => errs.push(format!(
                                "`/passes/{i}` QPC window must provide consistent non-zero qpc_hz, start<=end ticks, and exact qpc_to_ns values"
                            )),
                        }
                    }
                }
            }
            None => errs.push("`passes` must be an array or null".into()),
        }
    }
    if let Some(up) = doc.get("upscalers")
        && !up.is_null()
        && UpscalerRecord::from_json(up).is_none()
    {
        errs.push("`upscalers` must be null or {method: string, detected: [string], modules: [string]}".into());
    }
    if let Some(sn) = doc.get("snapshots")
        && !sn.is_null()
    {
        match SnapshotsRecord::from_json(sn) {
            Some(rec) => {
                for (i, item) in rec.items.iter().enumerate() {
                    if !valid_snapshot_filename(&item.file) {
                        errs.push(format!("`/snapshots/items/{i}/file` must be a safe .png file name"));
                    }
                    let hex_ok = item.sha256.len() == 64
                        && item
                            .sha256
                            .bytes()
                            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                    if !hex_ok {
                        errs.push(format!("`/snapshots/items/{i}/sha256` must be a lowercase 64-hex SHA-256"));
                    }
                    if !item.t_s.is_finite() || item.t_s < 0.0 {
                        errs.push(format!("`/snapshots/items/{i}/t_s` must be a finite non-negative number"));
                    }
                    if item.width == 0 || item.height == 0 {
                        errs.push(format!("`/snapshots/items/{i}` dimensions must be > 0"));
                    }
                }
            }
            None => errs.push("`snapshots` must be null or {enabled: bool, status: string, items: [...]}".into()),
        }
    }
    if doc.pointer("/cold_cache/suspected") != doc.get("suspected_cold_cache") {
        errs.push("cold_cache.suspected must equal suspected_cold_cache".into());
    }
    if doc.get("native_engine_fps") != doc.get("avg_fps") {
        errs.push("native_engine_fps must equal avg_fps".into());
    }
    for (i, s) in doc["top_spikes"].as_array().into_iter().flatten().enumerate() {
        let ok = ["rank", "frame_idx", "t_s", "dt_ms", "local_median_ms", "x", "y", "z", "sys_pause"]
            .iter()
            .all(|k| s.get(*k).is_some_and(Value::is_number))
            && s.get("streaming").is_some_and(Value::is_boolean);
        if !ok {
            errs.push(format!("top_spikes[{i}] malformed"));
        }
    }
    match telemetry_rows(doc) {
        Some(rows) if doc.pointer("/telemetry/samples").and_then(Value::as_u64) == Some(rows.len() as u64) => {}
        _ => errs.push("telemetry.series must be [t_s, vram, shared, ram, commit] rows matching telemetry.samples".into()),
    }
    if doc.get("valid") == Some(&Value::Bool(true)) {
        if doc.get("avg_fps").is_none_or(Value::is_null) {
            errs.push("a valid run needs metrics".into());
        }
        if doc.get("frames").and_then(Value::as_u64).unwrap_or(0) == 0 {
            errs.push("a valid run needs measured frames".into());
        }
        if !doc.get("invalid_reason").is_some_and(Value::is_null) {
            errs.push("a valid run has no invalid_reason".into());
        }
    }
    let hex64 = |v: Option<&Value>| {
        v.and_then(Value::as_str).is_some_and(|h| {
            h.len() == 64
                && h.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
    };
    if !hex64(doc.pointer("/route/sha256")) {
        errs.push("route.sha256 must be 64 lower-case hex digits".into());
    }
    for k in [
        "mod_sha256",
        "port_binary_sha256",
        "route_sha256",
        "csv_sha256",
        "report_sha256",
    ] {
        let v = doc.pointer(&format!("/integrity/{k}"));
        // An unreadable mod or port file is reported as an empty string.
        let empty_ok = matches!(k, "mod_sha256" | "port_binary_sha256")
            && v.and_then(Value::as_str) == Some("");
        if !empty_ok && !hex64(v) {
            errs.push(format!("integrity.{k} must be 64 lower-case hex digits"));
        }
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::verify::parse_csv;

    /// Frames of a synthetic 10 s run: steady `fps` with a 40 ms frame every
    /// 100 frames and one 300 ms spike at frame 50 when `cold`.
    pub(crate) fn sample_frames(fps: f64, cold: bool) -> Vec<FrameSample> {
        let dt = ((1000.0 / fps) * 1e4f64).round() / 1e4;
        let mut t = 0.0;
        (0..600)
            .map(|i| {
                let d = if cold && i == 50 {
                    300.0
                } else if i % 100 == 0 {
                    40.0
                } else {
                    dt
                };
                t += d;
                FrameSample {
                    elapsed_ms: t,
                    dt_ms: d,
                    pos: Vec3::new(-432.0 + i as f32 * 0.5, 737.0, 5.5),
                    sys_pause: 0,
                    live: true,
                }
            })
            .collect()
    }

    /// `rep` as the engine leaves it after flying `frames`: the route time
    /// it counted over them ([`analysis::route_time_s`]) and, for a valid
    /// run, a route that lasted no longer.
    pub(crate) fn fly(rep: &mut RunReport, frames: &[FrameSample]) {
        rep.route_time_s = analysis::route_time_s(frames);
        if rep.valid {
            rep.route.duration_s = rep.route.duration_s.min((rep.route_time_s * 10.0).floor() / 10.0);
        }
    }

    pub(crate) fn sample_telemetry() -> Telemetry {
        Telemetry {
            source: "dxgi+psapi".into(),
            adapter: "Test GPU".into(),
            vram_budget_mb: Some(7800.0),
            shared_vram_budget_mb: Some(16_000.0),
            samples: (0..20)
                .map(|i| TelemetrySample {
                    t_s: f64::from(i) * 0.5,
                    vram_mb: Some(5000.0 + f64::from(i) * 10.04),
                    shared_vram_mb: Some(300.0 + f64::from(i % 3)),
                    process_ram_mb: 6000.0 + f64::from(i),
                    commit_mb: 9000.0 - f64::from(i),
                })
                .collect(),
        }
    }

    pub(crate) fn sample_report(index: u32, fps: f64, valid: bool) -> RunReport {
        let mut r = RunReport {
            run_index: index,
            runs_planned: 3,
            series_id: "20261213-101500Z_city_60s".into(),
            started_utc: "2026-12-13T10:15:00Z".into(),
            label: "test".into(),
            route: RouteInfo {
                name: "city_60s".into(),
                file: "city_60s.flight".into(),
                sha256: "a".repeat(64),
                mode: "player_flight".into(),
                warmup_s: 10.0,
                duration_s: 60.0,
                speed_kmh: 100.0,
                length_m: 1712.5,
                waypoints: 17,
                time_of_day: Some((15, 0)),
                weather: Some("am_clear".into()),
                disable_dof: true,
            },
            build: BuildInfo {
                title_build: "1.0.2.1".into(),
                verified: true,
                image_base: 0x1_4000_0000,
                base_source: "preferred".into(),
                pe_timestamp: Some(0x6AF7_83D4),
                sites: vec![("camManager::CommitRenderedFrame".into(), "ok".into())],
            },
            system: SystemInfo {
                os: "Windows 10 Pro".into(),
                os_build: "19045.5737".into(),
                cpu: "Test CPU".into(),
                logical_cores: 8,
                ram_mb: 16_384,
                gpus: vec![GpuInfo {
                    name: "Test GPU".into(),
                    vendor_id: 0x10DE,
                    device_id: 0x2684,
                    driver_version: "31.0.15.5222".into(),
                    dedicated_vram_mb: 8192,
                    shared_memory_mb: 16_000,
                }],
                host_exe: "Port.exe".into(),
            },
            valid,
            invalid_reason: (!valid).then(|| "user_abort".into()),
            route_time_s: 60.0,
            streaming: StreamingInfo {
                pauses: 1,
                frames: 1,
                total_ms: 16.7,
                longest_ms: 16.7,
            },
            restore_error_m: Some(0.0031),
            player_restored: Some(true),
            environment_restored: Some(true),
            telemetry: sample_telemetry(),
            integrity: Integrity {
                mod_sha256: "1".repeat(64),
                port_binary_sha256: "2".repeat(64),
                route_sha256: "a".repeat(64),
                csv_sha256: "3".repeat(64),
            },
            // The settings as the reader of a verified build records them
            // (no prewarm run in a sample series).
            settings: SettingsRecord {
                start: Ok(crate::settings::tests::sample_snapshot()),
                end: Ok(crate::settings::tests::sample_snapshot()),
                prewarm: None,
            },
            ..RunReport::default()
        };
        for _ in 0..600 {
            r.warmup.push(1000.0 / 60.0, 0);
        }
        if valid {
            // Exactly as the .asi does it: write the CSV, parse it back, analyse.
            let csv = frames_csv(&sample_frames(fps, false), &[]);
            r.set_frames(&parse_csv(&csv).unwrap());
        }
        r
    }

    #[test]
    fn collector_summaries_are_checked() {
        let c = Config::default();
        let good = json!({"collector": "vodka", "metric": "render.dropped_draws", "samples": 3,
            "min": 1.0, "mean": 2.0, "p50": 2.0, "p95": 3.0, "max": 3.0, "first": 1.0, "last": 3.0, "delta": 4.0});
        let with = |v: Value| {
            let mut doc = sample_report(1, 60.0, true).to_json(&c);
            doc["collectors"] = v;
            validate_run(&doc)
        };
        assert!(with(Value::Null).is_ok());
        assert!(with(json!([good.clone()])).is_ok());
        let mut null_delta = good.clone();
        null_delta["delta"] = Value::Null;
        assert!(with(json!([null_delta])).is_ok());
        assert!(with(json!("garbage")).is_err());
        for (k, v) in [("samples", json!(0)), ("p50", json!(9.0)), ("first", json!(0.5)), ("delta", json!(-1.0))] {
            let mut bad = good.clone();
            bad[k] = v;
            assert!(with(json!([bad])).is_err(), "{k}");
        }
        let mut missing = good;
        missing.as_object_mut().unwrap().remove("last");
        assert!(with(json!([missing])).is_err());
    }

    #[test]
    fn json_document_validates_and_round_trips_through_text() {
        let c = Config::default();
        for valid in [true, false] {
            let doc = sample_report(1, 60.0, valid).to_json(&c);
            validate_run(&doc).unwrap();
            let text = serde_json::to_string_pretty(&doc).unwrap();
            let back: Value = serde_json::from_str(&text).unwrap();
            validate_run(&back).unwrap();
            assert_eq!(back["valid"], json!(valid));
        }
        let doc = sample_report(1, 60.0, true).to_json(&c);
        assert_eq!(doc["image_base"], Value::Null);
        assert_eq!(doc["build"]["image_base"], json!("0x140000000"));
        assert_eq!(doc["build"]["pe_timestamp"], json!("0x6af783d4"));
        assert_eq!(doc["route"]["time_of_day"], json!("15:00"));
        assert_eq!(doc["frames"], json!(600));
        assert_eq!(doc["restore_error_m"], json!(0.0031));
        assert_eq!(doc["config"]["measured_runs"], json!(1));
        assert_eq!(doc["config"]["warmup_runs"], json!(0));
        assert_eq!(doc["is_warmup_run"], json!(false));
        assert_eq!(doc["native_engine_fps"], doc["avg_fps"]);
        assert_eq!(doc["measurement"]["frame_source"], json!("native_engine_frames"));
        assert_eq!(doc["measurement"]["frame_generation_counted"], json!(false));
        assert_eq!(doc["system"]["gpus"][0]["driver_version"], json!("31.0.15.5222"));
        assert_eq!(doc["system"]["gpus"][0]["driver_version_vendor"], json!("552.22"));
        assert_eq!(doc["system"]["gpus"][0]["vendor"], json!("NVIDIA"));
        assert_eq!(doc["warmup"]["frames"], json!(600));
        assert_eq!(doc["warmup"]["excluded_from_stats"], json!(true));
        for k in ["low_1pct_avg_fps", "p99_fps", "stutter_pct", "native_engine_fps", "telemetry"] {
            assert!(doc["definitions"].get(k).is_some() || k == "native_engine_fps" && doc["definitions"]["native_engine_fps"].is_string(), "{k}");
        }
    }

    #[test]
    fn new_metrics_appear_with_their_values() {
        let c = Config::default();
        let doc = sample_report(1, 60.0, true).to_json(&c);
        // 600 frames at 16.6667 ms with a 40 ms frame every 100 frames:
        // 40 > 2 x 16.6667, so the six spikes are stutter.
        assert_eq!(doc["stutter_frames"], json!(6));
        let total = 594.0 * 16.6667 + 6.0 * 40.0;
        assert_eq!(doc["stutter_pct"], json!(round(240.0 / total * 100.0, 4)));
        assert_eq!(doc["hitches_50ms"], json!(0));
        assert_eq!(doc["top_spikes"].as_array().unwrap().len(), 3);
        let s0 = &doc["top_spikes"][0];
        assert_eq!(s0["frame_idx"], json!(0), "ties resolve to the earliest frame");
        assert_eq!(s0["dt_ms"], json!(40.0));
        assert_eq!(s0["local_median_ms"], json!(16.6667));
        assert_eq!(s0["x"], json!(-432.0));
        assert_eq!(doc["top_spikes"][1]["frame_idx"], json!(100));
        assert_eq!(doc["suspected_cold_cache"], json!(false));
        assert!(doc["low_1pct_avg_fps"].as_f64().unwrap() < doc["avg_fps"].as_f64().unwrap());
        // Telemetry: peaks are the maxima of the rounded series.
        assert_eq!(doc["telemetry"]["samples"], json!(20));
        assert_eq!(doc["vram_peak_mb"], json!(5190.8));
        assert_eq!(doc["shared_vram_peak_mb"], json!(302.0));
        assert_eq!(doc["process_ram_peak_mb"], json!(6019.0));
        assert_eq!(doc["commit_peak_mb"], json!(9000.0));
        assert_eq!(doc["telemetry"]["series"][1], json!([0.5, 5010.0, 301.0, 6001.0, 8999.0]));
        // A cold run: 300 ms spike at frame 50 (0.8 s into the measurement).
        let mut cold = sample_report(1, 60.0, true);
        let csv = frames_csv(&sample_frames(60.0, true), &[]);
        cold.set_frames(&parse_csv(&csv).unwrap());
        let d = cold.to_json(&c);
        assert_eq!(d["suspected_cold_cache"], json!(true));
        assert_eq!(d["cold_cache"]["early_spikes"], json!(1));
        assert_eq!(d["hitches_250ms"], json!(1));
        assert_eq!(d["top_spikes"][0]["frame_idx"], json!(50));
        assert!(cold.to_txt(&c).contains("COLD CACHE SUSPECTED"));
        // Cold cache from the warm-up alone.
        let mut w = sample_report(1, 60.0, true);
        w.warmup.push(400.0, 0);
        assert!(w.suspected_cold_cache());
        assert_eq!(w.to_json(&c)["cold_cache"]["warmup_spikes"], json!(1));
    }

    #[test]
    fn telemetry_without_dxgi_has_null_vram() {
        let mut r = sample_report(1, 60.0, true);
        r.telemetry.source = "psapi".into();
        for s in &mut r.telemetry.samples {
            s.vram_mb = None;
            s.shared_vram_mb = None;
        }
        r.telemetry.vram_budget_mb = None;
        let doc = r.to_json(&Config::default());
        validate_run(&doc).unwrap();
        assert!(doc["vram_peak_mb"].is_null() && doc["shared_vram_peak_mb"].is_null());
        assert_eq!(doc["process_ram_peak_mb"], json!(6019.0));
        assert!(r.to_txt(&Config::default()).contains("VRAM n/a"));
        let empty = Telemetry::default();
        assert_eq!(telemetry_peaks(&empty.rows()), [None; 4]);
        let mut d = doc.clone();
        d["telemetry"]["series"][0] = json!([0.0, 1.0]);
        assert!(validate_run(&d).is_err());
        assert_eq!(telemetry_rows(&doc).unwrap().len(), 20);
    }

    #[test]
    fn driver_versions() {
        assert_eq!(nvidia_driver_version("31.0.15.5222").as_deref(), Some("552.22"));
        assert_eq!(nvidia_driver_version("32.0.15.6094").as_deref(), Some("560.94"));
        assert_eq!(nvidia_driver_version("27.21.14.5671").as_deref(), Some("456.71"));
        assert_eq!(nvidia_driver_version("31.0.15.0005").as_deref(), Some("500.05"));
        assert_eq!(nvidia_driver_version("garbage"), None);
        assert_eq!(nvidia_driver_version("1.2.3"), None);
        assert_eq!((vendor_name(0x1002), vendor_name(0x8086), vendor_name(7)), ("AMD", "Intel", "unknown"));
    }

    #[test]
    fn report_hash_covers_everything_but_notes() {
        let c = Config::default();
        let doc = sample_report(1, 60.0, true).to_json(&c);
        let h = doc["integrity"]["report_sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(h, report_sha256(&doc), "stable after insertion");
        let text = serde_json::to_string_pretty(&doc).unwrap();
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            report_sha256(&back),
            h,
            "stable across pretty-print and parse"
        );
        for (ptr, v) in [
            ("/avg_fps", json!(61.0)),
            ("/valid", json!(false)),
            ("/frames", json!(1)),
            ("/integrity/csv_sha256", json!("4".repeat(64))),
            ("/route/name", json!("other")),
            ("/system/host_exe", json!("Other.exe")),
            ("/system/gpus/0/driver_version", json!("1.2.3.4")),
            ("/run/index", json!(9)),
            ("/stutter_pct", json!(12.345)),
            ("/top_spikes/0/x", json!(0.0)),
            ("/suspected_cold_cache", json!(true)),
            ("/vram_peak_mb", json!(1.0)),
            ("/telemetry/series/3/1", json!(1.0)),
            ("/config/weather", json!("rain")),
            ("/config/preset", json!("1440p-high")),
            ("/settings/seal", json!("VALIDATED \u{b7} 1440P-HIGH")),
            ("/settings/start/graphics/hairQuality", json!("Ultra")),
            ("/settings/fingerprint_short", json!("cfg#000000000000")),
            ("/settings/compliance/rated", json!(true)),
        ] {
            let mut t = back.clone();
            *t.pointer_mut(ptr).unwrap() = v;
            assert_ne!(report_sha256(&t), h, "{ptr} must be covered");
        }
        let mut t = back.clone();
        t["notes"] = json!(["edited"]);
        assert_eq!(report_sha256(&t), h);
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// The number format the schema documents for the report hash.
    #[test]
    fn canonical_numbers_are_written_as_documented() {
        let v = json!([3u64, 60.0, 16.6667, 0.0001, 1e-7, 1e16, -0.5]);
        assert_eq!(canonical_json(&v), "[3,60.0,16.6667,0.0001,1e-7,1e+16,-0.5]");
        let schema: Value = serde_json::from_str(include_str!("../../../docs/schema/run.v1.schema.json")).unwrap();
        let d = schema.pointer("/properties/integrity/properties/report_sha256/description").and_then(Value::as_str).unwrap();
        assert!(d.contains("60.0, 16.6667, 0.0001, 1e-7, 1e+16"), "{d}");
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_level() {
        let v: Value = serde_json::from_str(r#"{"b":1,"a":{"z":[{"y":2,"x":"é\""}],"c":null},"A":true}"#).unwrap();
        assert_eq!(
            canonical_json(&v),
            r#"{"A":true,"a":{"c":null,"z":[{"x":"é\"","y":2}]},"b":1}"#
        );
    }

    #[test]
    fn validator_reports_missing_and_mistyped_members() {
        let c = Config::default();
        let mut doc = sample_report(1, 60.0, true).to_json(&c);
        doc.as_object_mut().unwrap().remove("p99_ms");
        doc["valid"] = json!("yes");
        doc["schema_version"] = json!(2);
        let errs = validate_run(&doc).unwrap_err();
        assert!(errs.len() >= 3, "{errs:?}");
        let mut doc = sample_report(1, 60.0, true).to_json(&c);
        doc["avg_fps"] = Value::Null;
        doc["native_engine_fps"] = Value::Null;
        doc["route"]["sha256"] = json!("abc");
        doc["integrity"]["csv_sha256"] = json!("ABC");
        assert_eq!(validate_run(&doc).unwrap_err().len(), 3);
        let mut doc = sample_report(1, 60.0, true).to_json(&c);
        doc["native_engine_fps"] = json!(999.0);
        doc["cold_cache"]["suspected"] = json!(true);
        doc["top_spikes"][1] = json!({"rank": 2});
        assert_eq!(validate_run(&doc).unwrap_err().len(), 3);
        assert!(validate_run(&json!({})).is_err());
    }

    #[test]
    fn documented_schema_lists_exactly_the_validated_members() {
        let schema: Value =
            serde_json::from_str(include_str!("../../../docs/schema/run.v1.schema.json")).unwrap();
        let mut documented: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let mut validated: Vec<&str> = RUN_REQUIRED.iter().map(|(k, _)| *k).collect();
        documented.sort_unstable();
        validated.sort_unstable();
        assert_eq!(documented, validated);
        for k in validated {
            assert!(schema["properties"].get(k).is_some(), "{k} not documented");
        }
        // Every member the writer emits is documented, and nothing else.
        let doc = sample_report(1, 60.0, true).to_json(&Config::default());
        let mut emitted: Vec<&String> = doc.as_object().unwrap().keys().collect();
        let mut props: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
        emitted.sort();
        props.sort();
        assert_eq!(emitted, props);
    }

    #[test]
    fn csv_has_the_documented_columns_and_one_row_per_frame() {
        let frames = [
            FrameSample {
                elapsed_ms: 16.667,
                dt_ms: 16.667,
                pos: Vec3::new(-432.0, 737.0, 5.5),
                sys_pause: 0,
                live: true,
            },
            FrameSample {
                elapsed_ms: 50.0,
                dt_ms: 33.333,
                pos: Vec3::new(-432.0, 736.5, 5.5),
                sys_pause: 2,
                live: false,
            },
        ];
        let csv = frames_csv(&frames, &[]);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(
            lines[0],
            "frame_idx,elapsed_ms,dt_ms,inst_fps,pos_x,pos_y,pos_z,sys_pause,live"
        );
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[1],
            "0,16.667,16.6670,60.00,-432.000,737.000,5.500,0,1"
        );
        assert_eq!(
            lines[2],
            "1,50.000,33.3330,30.00,-432.000,736.500,5.500,2,0"
        );
        assert!(lines.iter().all(|l| l.split(',').count() == 9));
    }

    #[test]
    fn txt_summary_is_ascii_and_mentions_the_essentials() {
        for valid in [true, false] {
            let t = sample_report(2, 60.0, valid).to_txt(&Config::default());
            assert!(t.is_ascii());
            assert!(t.contains("city_60s") && t.contains("run 2/3") && t.contains("Port.exe"));
            assert!(t.contains("VALID"));
            assert_eq!(t.contains("INVALID (user_abort)"), !valid);
            assert!(t.contains("driver 552.22 / 31.0.15.5222"));
            assert!(t.contains("Memory peaks: VRAM 5191 MiB (budget 7800 MiB)"));
            assert_eq!(t.contains("Native engine FPS"), valid);
            assert_eq!(t.contains("Worst spikes: #1 40.0 ms @ 0.04 s (-432.0, 737.0, 5.5)"), valid, "{t}");
            assert_eq!(t.contains("Stutter 2.37 % of time (6 frames > 2x local median)"), valid, "{t}");
            assert_eq!(t.contains("1% low: avg"), valid);
            assert!(t.contains("\nSettings: CUSTOM / UNRANKED | 1440p | Render 1706x960 | Base:X | "), "{t}");
            assert!(t.lines().count() >= 4);
        }
        let mut unread = sample_report(2, 60.0, true);
        unread.settings = SettingsRecord::default();
        let t = unread.to_txt(&Config::default());
        assert!(t.contains("\nSettings: CUSTOM / UNRANKED | not read (unavailable: not read)\n"), "{t}");
        let mut pre = sample_report(0, 60.0, true);
        pre.is_warmup_run = true;
        assert!(pre.to_txt(&Config::default()).contains("| PREWARM run (not measured) |"));
        let doc = pre.to_json(&Config::default());
        validate_run(&doc).unwrap();
        assert_eq!((doc["is_warmup_run"].as_bool(), doc["run"]["index"].as_u64()), (Some(true), Some(0)));
    }

    #[test]
    fn the_overlay_of_a_run_is_recorded_in_json_txt_and_the_report_hash() {
        let c = Config::default();
        let plain = sample_report(1, 60.0, true);
        let doc = plain.to_json(&c);
        assert_eq!(doc["overlay"], Value::Null, "not recorded");
        assert_eq!(doc["config"]["overlay"], json!("on"));
        assert!(!plain.to_txt(&c).contains("Overlay:"));
        let cases = [
            (OverlayMode::On, true, "on", "Overlay: on, on screen while measuring"),
            (OverlayMode::BetweenRuns, false, "between_runs", "Overlay: between_runs, not on screen while measuring"),
            (OverlayMode::Off, false, "off", "Overlay: off"),
        ];
        for (mode, shown, key, line) in cases {
            let mut r = sample_report(1, 60.0, true);
            r.overlay = Some(OverlayRecord { mode, shown_while_measuring: shown });
            let doc = r.to_json(&c);
            validate_run(&doc).unwrap();
            assert_eq!(doc["overlay"], json!({ "mode": key, "shown_while_measuring": shown }));
            let t = r.to_txt(&c);
            assert!(t.contains(&format!("\n{line}\n")), "{t}");
        }
        // Part of the hashed document: flipping it breaks the report hash.
        let mut r = sample_report(1, 60.0, true);
        r.overlay = Some(OverlayRecord { mode: OverlayMode::On, shown_while_measuring: false });
        let mut doc = r.to_json(&c);
        let h = doc["integrity"]["report_sha256"].as_str().unwrap().to_owned();
        assert_eq!(report_sha256(&doc), h);
        doc["overlay"]["shown_while_measuring"] = json!(true);
        assert_ne!(report_sha256(&doc), h);
        // The validator refuses a malformed or contradictory record.
        for bad in [
            json!({ "mode": "sometimes", "shown_while_measuring": true }),
            json!({ "mode": "on", "shown_while_measuring": "yes" }),
            json!({ "mode": "on", "shown_while_measuring": true, "x": 1 }),
            json!({ "mode": "off", "shown_while_measuring": true }),
            json!("on"),
        ] {
            doc["overlay"] = bad.clone();
            assert!(validate_run(&doc).is_err(), "{bad}");
        }
        doc.as_object_mut().unwrap().remove("overlay");
        assert!(validate_run(&doc).is_ok(), "documents from before the overlay stay valid");
    }

    #[test]
    fn the_story_intro_at_the_start_is_recorded_in_json_csv_txt_and_the_report_hash() {
        let c = Config::default();
        // Not checked: null, a CSV line that says so, no TXT line.
        let plain = sample_report(1, 60.0, true);
        let doc = plain.to_json(&c);
        assert_eq!(doc["story_intro"], Value::Null);
        validate_run(&doc).unwrap();
        assert!(csv_meta(&doc).contains(&("story_intro".to_owned(), "n/a (not checked)".to_owned())));
        assert!(!plain.to_txt(&c).contains("Story introduction"));
        assert!(definitions_json()["story_intro"].as_str().unwrap().contains("lighter scene"));
        let cases = [
            (StoryIntro::NotRunning, "not_running", "not running"),
            (StoryIntro::Running, "running", "RUNNING (the title renders a much lighter scene: not comparable with runs without it)"),
            (StoryIntro::Unknown, "unknown", "unknown (the title's script list could not be read)"),
        ];
        for (state, key, words) in cases {
            let mut r = sample_report(1, 60.0, true);
            r.story_intro = Some(state);
            let doc = r.to_json(&c);
            validate_run(&doc).unwrap();
            assert_eq!(doc["story_intro"], json!(key));
            assert_eq!(StoryIntro::from_key(key), Some(state));
            assert!(csv_meta(&doc).contains(&("story_intro".to_owned(), key.to_owned())));
            let t = r.to_txt(&c);
            assert!(t.contains(&format!("\nStory introduction at the start: {words}\n")), "{t}");
        }
        assert_eq!(StoryIntro::from_key("RUNNING"), None);
        // Part of the hashed document: changing it breaks the report hash.
        let mut r = sample_report(1, 60.0, true);
        r.story_intro = Some(StoryIntro::Running);
        let mut doc = r.to_json(&c);
        let h = doc["integrity"]["report_sha256"].as_str().unwrap().to_owned();
        assert_eq!(report_sha256(&doc), h);
        doc["story_intro"] = json!("not_running");
        assert_ne!(report_sha256(&doc), h);
        // The validator refuses anything but the three words and null.
        for bad in [json!("RUNNING"), json!(""), json!(true), json!(0), json!({ "state": "running" })] {
            doc["story_intro"] = bad.clone();
            assert!(validate_run(&doc).is_err(), "{bad}");
        }
        // Documents from before it was recorded: valid, and no CSV line.
        doc.as_object_mut().unwrap().remove("story_intro");
        assert!(validate_run(&doc).is_ok());
        assert!(csv_meta(&doc).iter().all(|(k, _)| k != "story_intro"));
    }

    #[test]
    fn validated_seal_in_txt_json_and_csv_header() {
        let c = Config { preset: crate::settings::Preset::High1440, ..Config::default() };
        let mut rep = sample_report(1, 60.0, true);
        rep.frame_generation = crate::framegen::FrameGenCheck::measured(3600, 1, 3600);
        rep.settings = crate::settings::tests::compliant_record();
        let (csv, doc) = finish_run(&mut rep, &sample_frames(60.0, false), &c).unwrap();
        validate_run(&doc).unwrap();
        let seal = "VALIDATED \u{b7} 1440P-HIGH";
        assert_eq!(doc["settings"]["seal"], json!(seal));
        assert_eq!(doc["settings"]["compliance"], json!({ "preset": "1440p-high", "rated": true, "reasons": [] }));
        assert_eq!(doc["config"]["preset"], json!("1440p-high"));
        let label = doc["settings"]["label"].as_str().unwrap();
        assert!(csv.contains(&format!("\n# settings_seal: {seal}\n# settings_label: {label}\n")), "{}", &csv[..400]);
        let txt = rep.to_txt(&c);
        assert!(txt.contains(&format!("\nSettings: {seal} | {label}\n")), "{txt}");
        // The middle dot of the seal is the only character outside ASCII.
        assert_eq!(txt.chars().filter(|c| !c.is_ascii()).collect::<String>(), "\u{b7}");
        // The same run without its prewarm run is not rated.
        rep.settings.prewarm = None;
        let doc = rep.to_json(&c);
        assert_eq!(doc["settings"]["seal"], json!("CUSTOM (NON-COMPLIANT: no prewarm run before this run (warmup_runs = 1))"));
        assert_eq!(doc["settings"]["compliance"]["rated"], json!(false));
    }

    #[test]
    fn names_and_timestamps() {
        assert_eq!(utc_iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_iso8601(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(utc_iso8601(1_797_154_800), "2026-12-13T09:40:00Z");
        assert_eq!(utc_iso8601_ms(1_797_154_800_007), "2026-12-13T09:40:00.007Z");
        assert_eq!(utc_iso8601_ms(999), "1970-01-01T00:00:00.999Z");
        assert!(is_utc_ms(&utc_iso8601_ms(1_797_154_800_007)) && is_utc_ms(&utc_iso8601_ms(0)));
        for bad in ["2026-12-13T09:40:00Z", "2026-12-13 09:40:00.007Z", "2026-12-13T09:40:00.07Z", "2026-12-13T09:40:00.007", "x"] {
            assert!(!is_utc_ms(bad), "{bad}");
        }
        assert_eq!(run_stem(1), "run_01");
        assert_eq!(run_stem(100), "run_100");
        assert_eq!(
            series_folder_name("2026-12-13T09:40:00Z", "city_60s", "Legend FAC/1"),
            "20261213-094000Z_city_60s_Legend_FAC_1"
        );
        assert_eq!(series_folder_name("bad", "r", ""), "unknown_r");
        // Windows drops trailing dots from folder names, and `..` names the
        // parent: a name part never ends in a dot (found by the audit).
        let t = "2026-12-13T10:15:00Z";
        assert_eq!(series_folder_name(t, "city_60s", "v1."), "20261213-101500Z_city_60s_v1_");
        assert_eq!(series_folder_name(t, "city_60s", ".."), "20261213-101500Z_city_60s___");
        assert_eq!(series_folder_name(t, "x.", ""), "20261213-101500Z_x_");
        assert_eq!(series_folder_name(t, "a.b", "v1.2"), "20261213-101500Z_a.b_v1.2");
        assert_eq!(name_part("..", 48), "__");
        assert_eq!(
            series_id_of_folder(std::path::Path::new(r"D:\Runs\20261213-101500Z_city_60s_ab 01.")),
            "20261213-101500Z_city_60s_ab_01_"
        );
        assert_eq!(series_id_of_folder(std::path::Path::new(r"D:\")), "unknown");
    }

    #[test]
    fn qpc_to_ns_preserves_full_u64_precision_and_handles_edge_cases() {
        assert_eq!(qpc_to_ns(0, 10_000_000), Some(0));
        assert_eq!(qpc_to_ns(10_000_000, 10_000_000), Some(1_000_000_000));
        assert_eq!(qpc_to_ns(123, 0), None);
        assert_eq!(qpc_to_ns(u64::MAX, 1), None);
        // Above 2^53 ns (9_007_199_254_740_992): f64 cannot represent odd integers,
        // while 128-bit integer conversion stays exact to the single nanosecond.
        let over_f64_exact: u64 = (1u64 << 53) + 1;
        assert_eq!(qpc_to_ns(over_f64_exact, 1_000_000_000), Some(over_f64_exact));
        let acpi_hz: u64 = 3_579_545;
        let ticks = acpi_hz * 10_000_000 + 1;
        let expected_ns: u64 = 10_000_000_000_000_279;
        assert!(expected_ns > (1u64 << 53));
        assert_ne!((expected_ns as f64) as u64, expected_ns);
        assert_eq!(qpc_to_ns(ticks, acpi_hz), Some(expected_ns));
    }

    #[test]
    fn qpc_window_serialization_validation_and_hashing() {
        let c = Config::default();
        // Default report: all five QPC fields are null and valid.
        let plain = sample_report(1, 60.0, true).to_json(&c);
        validate_run(&plain).unwrap();
        for k in [
            "qpc_hz",
            "capture_start_qpc_ticks",
            "capture_end_qpc_ticks",
            "capture_start_qpc_ns",
            "capture_end_qpc_ns",
        ] {
            assert_eq!(plain["run"][k], Value::Null, "{k}");
        }
        assert!(
            definitions_json()["capture_qpc_window"]
                .as_str()
                .unwrap()
                .contains("[capture_start_qpc_ns, capture_end_qpc_ns)")
        );

        // Older document without any /run/*qpc* keys still validates.
        let mut older = plain.clone();
        for k in [
            "qpc_hz",
            "capture_start_qpc_ticks",
            "capture_end_qpc_ticks",
            "capture_start_qpc_ns",
            "capture_end_qpc_ns",
        ] {
            older["run"].as_object_mut().unwrap().remove(k);
        }
        validate_run(&older).unwrap();

        // Populated QPC window above 2^53 ns round-trips exactly and is hashed.
        let win = QpcWindow {
            qpc_hz: 3_579_545,
            start_ticks: 3_579_545 * 10_000_000 + 1,
            end_ticks: 3_579_545 * 10_000_060 + 1,
        };
        assert_eq!(win.start_ns(), Some(10_000_000_000_000_279));
        assert_eq!(win.end_ns(), Some(10_000_060_000_000_279));
        let mut rep = sample_report(1, 60.0, true);
        rep.qpc_window = Some(win);
        let doc = rep.to_json(&c);
        validate_run(&doc).unwrap();
        let back: Value = serde_json::from_str(&serde_json::to_string_pretty(&doc).unwrap()).unwrap();
        validate_run(&back).unwrap();
        assert_eq!(back["run"]["qpc_hz"].as_u64(), Some(win.qpc_hz));
        assert_eq!(back["run"]["capture_start_qpc_ticks"].as_u64(), Some(win.start_ticks));
        assert_eq!(back["run"]["capture_end_qpc_ticks"].as_u64(), Some(win.end_ticks));
        assert_eq!(back["run"]["capture_start_qpc_ns"].as_u64(), Some(10_000_000_000_000_279));
        assert_eq!(back["run"]["capture_end_qpc_ns"].as_u64(), Some(10_000_060_000_000_279));

        let orig_hash = back["integrity"]["report_sha256"].as_str().unwrap().to_owned();
        assert_eq!(report_sha256(&back), orig_hash);

        // Tampering any of the five fields breaks the report hash and fails validation.
        for (ptr, bad) in [
            ("/run/capture_end_qpc_ns", Value::Null),
            ("/run/qpc_hz", json!(0)),
            ("/run/qpc_hz", json!(3579545.5)),
            ("/run/capture_start_qpc_ticks", json!(-1)),
            ("/run/capture_start_qpc_ticks", json!(win.end_ticks + 1)),
            ("/run/capture_start_qpc_ns", json!(10_000_000_000_000_280u64)),
            ("/run/capture_end_qpc_ns", json!(10_000_060_000_000_278u64)),
        ] {
            let mut tampered = back.clone();
            *tampered.pointer_mut(ptr).unwrap() = bad;
            assert_ne!(report_sha256(&tampered), orig_hash, "{ptr}");
            assert!(validate_run(&tampered).is_err(), "{ptr} should fail validate_run");
        }
        // Invalid /route/mode enum value is rejected by validate_run.
        let mut bad_mode = back.clone();
        *bad_mode.pointer_mut("/route/mode").unwrap() = json!("bogus_mode");
        assert!(validate_run(&bad_mode).is_err());
    }

    #[test]
    fn snapshot_filename_allowlist_and_pass_metric_validation_reject_unsafe_inputs() {
        assert!(valid_snapshot_filename("run_01_snap_01.png"));
        for bad in [
            "C:secret.png",
            "CON",
            "CON.png",
            "aux.png",
            "COM1.png",
            "run_01.json:Zone.Identifier.png",
            "../escape.png",
            ".hidden.png",
            "sub/run_01.png",
            "not_png.jpg",
        ] {
            assert!(!valid_snapshot_filename(bad), "must reject `{bad}`");
        }

        let c = Config::default();
        let mut rep = sample_report(1, 60.0, true);
        rep.passes.push(PassSummary {
            index: 0,
            name: "p0".into(),
            frames: 100,
            duration_s: 2.0,
            avg_fps: Some(50.0),
            ..PassSummary::default()
        });
        rep.snapshots = Some(SnapshotsRecord {
            enabled: true,
            status: "ok".into(),
            items: vec![SnapshotEntry {
                pose_index: 0,
                t_s: 0.0,
                file: "run_01_snap_01.png".into(),
                sha256: "a".repeat(64),
                width: 640,
                height: 360,
            }],
        });
        let doc = rep.to_json(&c);
        validate_run(&doc).unwrap();

        // Corrupt pass metric, uppercase snapshot sha256, negative t_s, and Windows device filename.
        let mut bad_pass = doc.clone();
        bad_pass["passes"][0]["avg_fps"] = json!("corrupt");
        assert!(validate_run(&bad_pass).is_err());

        let mut bad_hex = doc.clone();
        bad_hex["snapshots"]["items"][0]["sha256"] = json!("A".repeat(64));
        assert!(validate_run(&bad_hex).is_err());

        let mut bad_t = doc.clone();
        bad_t["snapshots"]["items"][0]["t_s"] = json!(-1.0);
        assert!(validate_run(&bad_t).is_err());

        let mut bad_file = doc;
        bad_file["snapshots"]["items"][0]["file"] = json!("C:secret.png");
        assert!(validate_run(&bad_file).is_err());
    }
}
