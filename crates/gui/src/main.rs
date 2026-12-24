// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 The BenchFlight contributors
//! `VIrage-App`: companion runner (native Windows `egui` GUI + cross-platform CLI).
//!
//! - `(no arguments on Windows)` or `gui` / `--gui` opens the native `egui`
//!   companion GUI (port profiles, read-only game folder guard, non-destructive
//!   mod install with INI backup, multi-process series orchestration, live host
//!   idle check, results table, live A/B settings diff, one-click `report.html`).
//! - `verify <run.json | series folder>...` checks run documents (with the
//!   CSV and the route file next to them) and the series summary with
//!   `virage_model::verify`.
//! - `report <series folder>... [--out <file>]` writes one offline
//!   `report.html` over the series folders: each folder is one side of the
//!   comparison, named after the folder, and every run is verified first.
//! - `check-ini <VIrage.ini>` prints every setting as VIrage reads
//!   the file, and a warning for every line it does not accept.
//! - `check-idle [options]` samples host background CPU/RAM/VRAM/GPU load
//!   (numbers only, no process names) and waits until the host is idle or
//!   streams JSONL samples with `--stream`.
//!
//! Exit codes: 0 every check passed / host idle / report written / GUI closed,
//! 1 a check failed or host busy/timed out, 2 a usage or file-read error, 3 a
//! runtime counter/sampling or GUI launch error.

mod app_state;
#[cfg(windows)]
mod gui_app;
#[cfg(windows)]
mod gui_theme;
mod installer;
mod orchestrator;
mod results;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use virage_model::config::Config;
use virage_model::folder;
use virage_model::html;
#[cfg(any(windows, test))]
use virage_model::report::round;
use virage_model::report::utc_iso8601;
use virage_model::verify::{self, RunInputs};
use serde_json::Value;
#[cfg(any(windows, test))]
use serde_json::json;

const USAGE: &str = "\
VIrage-App [gui | --gui]
    Opens the native Windows companion GUI (default when launched with no
    arguments on Windows). Manages port profiles, non-destructive mod install
    with INI backup, multi-process series runs, host idle checks, verification,
    live A/B settings diff, and one-click report.html generation.

VIrage-App verify <run_NN.json | series folder>... [--official <sha256>]... [--restore-tolerance <m>]
    Checks run documents with their CSV and route file, and in a folder also
    series_summary.json. Exit code 0 when every check passes, 1 otherwise.
    --official: a SHA-256 of an official VIrage.asi release build
    (repeatable); without it, mod_sha256 is shown for a manual comparison.

VIrage-App report <series folder>... [--out <file>]
    Writes one offline report.html over the series folders (default: report.html
    in the current folder). Each folder is one side of the comparison.

VIrage-App resolve-track <track.toml> [--json]
    Resolves a VIrage track (includes, overrides, passes) and prints its passes
    and track_sha256 as JSON (schema virage.resolved_track v1). Exit code 2 when
    the track is invalid; the message names the mistake.

VIrage-App check-ini <VIrage.ini>
    Prints every setting as VIrage reads the file (defaults filled in) and
    a warning for every line it does not accept. Exit code 1 with warnings.
    VIRAGE_* (and legacy BENCHFLIGHT_*) environment variables are not applied here.

VIrage-App check-idle [--timeout <secs>] [--interval-ms <ms>] [--consecutive <n>]
                             [--max-cpu <pct>] [--max-gpu <pct>] [--max-vram-mib <mib>]
                             [--min-ram-mib <mib>] [--exclude-pid <pid>]...
                             [--game-pid <pid>]... [--stream]
    Samples host background CPU, RAM, VRAM and GPU load (numbers only, no
    process names) via native Windows counters and waits until the machine is
    idle for --consecutive samples (default: 2, or 1 when --timeout 0).
    --exclude-pid leaves a process out of every total. --game-pid does the
    same for the game, and once it uses a GPU, --max-gpu looks only at that
    GPU (on hybrid laptops the display GPU copies the game's frames). It also
    leaves Windows' own System, Memory Compression and dwm (desktop
    compositor) processes out of --max-cpu, which then work mostly for the
    game; their load is reported.
    Writes JSON to stdout (or JSONL lines with --stream). Exit code 0 when idle
    (or --stream ends cleanly), 1 when busy/timed out, 2 on usage error, 3 on
    runtime/counter error.
";

/// Why a command could not run (exit code 2 with `USAGE`).
#[derive(Debug, PartialEq)]
pub(crate) struct UsageError(pub(crate) String);

/// Top-level CLI error distinguishing bad arguments (exit 2 + `USAGE`) from
/// runtime/counter failures (exit 3, single-line diagnostic on stderr).
#[derive(Debug, PartialEq)]
enum CliError {
    Usage(String),
    Runtime(String),
}

impl From<UsageError> for CliError {
    fn from(e: UsageError) -> Self {
        Self::Usage(e.0)
    }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct VerifyArgs {
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) official: Vec<String>,
    pub(crate) restore_tolerance_m: Option<f64>,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct ReportArgs {
    pub(crate) folders: Vec<PathBuf>,
    pub(crate) out: Option<PathBuf>,
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CheckIdleArgs {
    pub(crate) timeout_s: f64,
    pub(crate) interval_ms: u64,
    pub(crate) consecutive: u32,
    pub(crate) max_cpu_pct: f64,
    pub(crate) max_gpu_pct: f64,
    pub(crate) max_vram_mib: Option<f64>,
    pub(crate) min_ram_mib: f64,
    pub(crate) exclude_pids: Vec<u32>,
    pub(crate) game_pids: Vec<u32>,
    pub(crate) stream: bool,
}

impl Default for CheckIdleArgs {
    fn default() -> Self {
        Self {
            timeout_s: 30.0,
            interval_ms: 1000,
            consecutive: 2,
            max_cpu_pct: 5.0,
            max_gpu_pct: 5.0,
            max_vram_mib: None,
            min_ram_mib: 1024.0,
            exclude_pids: Vec::new(),
            game_pids: Vec::new(),
            stream: false,
        }
    }
}

#[derive(Debug, PartialEq)]
enum Command {
    Gui,
    Verify(VerifyArgs),
    Report(ReportArgs),
    CheckIni(PathBuf),
    ResolveTrack(PathBuf),
    CheckIdle(CheckIdleArgs),
    Help,
}

fn parse_args(args: &[String]) -> Result<Command, UsageError> {
    let err = |m: &str| Err(UsageError(m.to_owned()));
    let Some((cmd, rest)) = args.split_first() else {
        return Ok(if cfg!(windows) { Command::Gui } else { Command::Help });
    };
    match cmd.as_str() {
        "gui" | "--gui" => match rest {
            [] => Ok(Command::Gui),
            [other, ..] => Err(UsageError(format!("unexpected argument {other}"))),
        },
        "help" | "--help" | "-h" | "/?" => Ok(Command::Help),
        "verify" => {
            let mut a = VerifyArgs::default();
            let mut it = rest.iter();
            while let Some(x) = it.next() {
                match x.as_str() {
                    "--official" => {
                        let Some(h) = it.next().filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())) else {
                            return err("--official needs a SHA-256 (64 hex digits)");
                        };
                        a.official.push(h.to_ascii_lowercase());
                    }
                    "--restore-tolerance" => {
                        let Some(t) = it.next().and_then(|t| t.parse::<f64>().ok()).filter(|t| t.is_finite() && *t >= 0.0) else {
                            return err("--restore-tolerance needs a distance in metres");
                        };
                        a.restore_tolerance_m = Some(t);
                    }
                    o if o.starts_with("--") => return Err(UsageError(format!("unknown option {o}"))),
                    p => a.paths.push(PathBuf::from(p)),
                }
            }
            if a.paths.is_empty() {
                return err("verify needs a run document or a series folder");
            }
            Ok(Command::Verify(a))
        }
        "report" => {
            let mut a = ReportArgs::default();
            let mut it = rest.iter();
            while let Some(x) = it.next() {
                match x.as_str() {
                    "--out" | "-o" => {
                        let Some(o) = it.next() else {
                            return err("--out needs a file name");
                        };
                        a.out = Some(PathBuf::from(o));
                    }
                    o if o.starts_with("--") => return Err(UsageError(format!("unknown option {o}"))),
                    p => a.folders.push(PathBuf::from(p)),
                }
            }
            if a.folders.is_empty() {
                return err("report needs at least one series folder");
            }
            Ok(Command::Report(a))
        }
        "resolve-track" => match rest {
            [file] | [file, _] if rest.get(1).is_none_or(|f| f == "--json") => Ok(Command::ResolveTrack(PathBuf::from(file))),
            _ => err("resolve-track needs exactly one track .toml (and optionally --json)"),
        },
        "check-ini" => match rest {
            [file] => Ok(Command::CheckIni(PathBuf::from(file))),
            _ => err("check-ini needs exactly one VIrage.ini"),
        },
        "check-idle" => {
            let mut a = CheckIdleArgs::default();
            let mut explicit_consecutive = None;
            let mut it = rest.iter();
            while let Some(x) = it.next() {
                match x.as_str() {
                    "--timeout" => {
                        let Some(v) = it.next().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0) else {
                            return err("--timeout needs a non-negative number of seconds");
                        };
                        a.timeout_s = v;
                    }
                    "--interval-ms" => {
                        let Some(v) = it.next().and_then(|v| v.parse::<u64>().ok()).filter(|v| (100..=60_000).contains(v)) else {
                            return err("--interval-ms needs an integer from 100 to 60000");
                        };
                        a.interval_ms = v;
                    }
                    "--consecutive" => {
                        let Some(v) = it.next().and_then(|v| v.parse::<u32>().ok()).filter(|v| (1..=60).contains(v)) else {
                            return err("--consecutive needs an integer from 1 to 60");
                        };
                        explicit_consecutive = Some(v);
                    }
                    "--max-cpu" => {
                        let Some(v) = it.next().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && (0.0..=100.0).contains(v)) else {
                            return err("--max-cpu needs a percentage from 0 to 100");
                        };
                        a.max_cpu_pct = v;
                    }
                    "--max-gpu" => {
                        let Some(v) = it.next().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && (0.0..=100.0).contains(v)) else {
                            return err("--max-gpu needs a percentage from 0 to 100");
                        };
                        a.max_gpu_pct = v;
                    }
                    "--max-vram-mib" => {
                        let Some(v) = it.next().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0) else {
                            return err("--max-vram-mib needs a non-negative number of MiB");
                        };
                        a.max_vram_mib = Some(v);
                    }
                    "--min-ram-mib" => {
                        let Some(v) = it.next().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0) else {
                            return err("--min-ram-mib needs a non-negative number of MiB");
                        };
                        a.min_ram_mib = v;
                    }
                    "--exclude-pid" => {
                        let Some(pid) = it.next().and_then(|v| v.parse::<u32>().ok()) else {
                            return err("--exclude-pid needs a numeric process ID");
                        };
                        a.exclude_pids.push(pid);
                    }
                    "--game-pid" => {
                        let Some(pid) = it.next().and_then(|v| v.parse::<u32>().ok()) else {
                            return err("--game-pid needs a numeric process ID");
                        };
                        a.game_pids.push(pid);
                    }
                    "--stream" => a.stream = true,
                    o if o.starts_with("--") => return Err(UsageError(format!("unknown option {o}"))),
                    other => return Err(UsageError(format!("unexpected argument {other}"))),
                }
            }
            a.consecutive = explicit_consecutive.unwrap_or(if a.timeout_s == 0.0 { 1 } else { 2 });
            Ok(Command::CheckIdle(a))
        }
        other => Err(UsageError(format!("unknown command {other}"))),
    }
}

/// The INI as VIrage reads it, and the warnings of the lines it does
/// not accept.
fn check_ini(text: &str) -> (String, Vec<String>) {
    let mut warnings = Vec::new();
    let config = Config::parse(text, &mut warnings);
    (config.to_ini(), warnings)
}

/// Cross-platform idle-check sample view (populated from
/// `virage_sys::background::IdleSample` on Windows and constructed
/// directly in unit tests on every platform).
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct IdleReading {
    pub(crate) qpc_ticks: u64,
    pub(crate) qpc_hz: u64,
    pub(crate) qpc_ns: Option<u64>,
    pub(crate) interval_s: f64,
    pub(crate) background_cpu_pct: f64,
    pub(crate) windows_system_cpu_pct: Option<f64>,
    pub(crate) windows_memory_compression_cpu_pct: Option<f64>,
    pub(crate) windows_dwm_cpu_pct: Option<f64>,
    pub(crate) background_gpu_pct: Option<f64>,
    pub(crate) background_gpu_other_adapters_pct: Option<f64>,
    /// The game's GPU as `luid_0x..._0x...`.
    pub(crate) render_adapter: Option<String>,
    pub(crate) vram_other_mib: Option<f64>,
    pub(crate) ram_total_mib: f64,
    pub(crate) ram_other_mib: f64,
    pub(crate) ram_available_mib: f64,
    pub(crate) process_count: u32,
    pub(crate) gpu_status: String,
    pub(crate) vram_status: String,
    pub(crate) invalid_gpu_counters: u32,
    pub(crate) sampling_cost_ms: f64,
}

#[cfg(windows)]
impl From<virage_sys::background::IdleSample> for IdleReading {
    fn from(s: virage_sys::background::IdleSample) -> Self {
        Self {
            qpc_ticks: s.qpc_ticks,
            qpc_hz: s.qpc_hz,
            qpc_ns: s.qpc_ns,
            interval_s: s.interval_s,
            background_cpu_pct: s.background_cpu_pct,
            windows_system_cpu_pct: s.windows_cpu.system_pct,
            windows_memory_compression_cpu_pct: s.windows_cpu.memory_compression_pct,
            windows_dwm_cpu_pct: s.windows_cpu.dwm_pct,
            background_gpu_pct: s.background_gpu_pct,
            background_gpu_other_adapters_pct: s.background_gpu_other_adapters_pct,
            render_adapter: s.render_adapter.map(virage_sys::background::luid_text),
            vram_other_mib: s.vram_other_mib,
            ram_total_mib: s.ram_total_mib,
            ram_other_mib: s.ram_other_mib,
            ram_available_mib: s.ram_available_mib,
            process_count: s.process_count,
            gpu_status: s.gpu_status,
            vram_status: s.vram_status,
            invalid_gpu_counters: s.invalid_gpu_counters,
            sampling_cost_ms: s.sampling_cost_ms,
        }
    }
}

/// Evaluates one background-load sample against `args`, returning
/// `(is_idle, numeric_reasons)`. Counters permanently absent on the machine
/// (`unavailable: ...`) do not fail the check, whereas a mid-run counter
/// collection error (`error: ...`) refuses to certify the host as idle.
#[cfg(any(windows, test))]
pub(crate) fn evaluate_idle(sample: &IdleReading, args: &CheckIdleArgs) -> (bool, Vec<String>) {
    let mut reasons = Vec::new();
    if sample.background_cpu_pct > args.max_cpu_pct {
        reasons.push(format!("background_cpu={:.1}%", sample.background_cpu_pct));
    }
    match sample.background_gpu_pct {
        Some(gpu) if gpu > args.max_gpu_pct => {
            reasons.push(format!("background_gpu={gpu:.1}%"));
        }
        None if sample.gpu_status.starts_with("error:") => {
            reasons.push("gpu_counter=error".to_owned());
        }
        _ => {}
    }
    if let Some(limit) = args.max_vram_mib {
        match sample.vram_other_mib {
            Some(vram) if vram > limit => {
                reasons.push(format!("background_vram={vram:.0} MiB"));
            }
            None if sample.vram_status.starts_with("error:") => {
                reasons.push("vram_counter=error".to_owned());
            }
            _ => {}
        }
    }
    if sample.ram_available_mib < args.min_ram_mib {
        reasons.push(format!("ram_available={:.0} MiB", sample.ram_available_mib));
    }
    (reasons.is_empty(), reasons)
}

#[cfg(any(windows, test))]
const IDLE_SCHEMA: &str = "virage.idle";
#[cfg(any(windows, test))]
const IDLE_SAMPLE_SCHEMA: &str = "virage.idle.sample";

#[cfg(any(windows, test))]
fn idle_sample_json(sample: &IdleReading, idle: bool, reasons: &[String]) -> Value {
    json!({
        "schema": IDLE_SAMPLE_SCHEMA,
        "schema_version": 1,
        "privacy": "numbers only: no process name, window title, path or user name is read or stored",
        "qpc_ticks": sample.qpc_ticks,
        "qpc_hz": sample.qpc_hz,
        "qpc_ns": sample.qpc_ns,
        "interval_s": round(sample.interval_s, 3),
        "idle": idle,
        "overloaded": !idle,
        "reasons": reasons,
        "background_cpu_pct": round(sample.background_cpu_pct, 2),
        "windows_system_cpu_pct": sample.windows_system_cpu_pct.map(|v| round(v, 2)),
        "windows_memory_compression_cpu_pct": sample.windows_memory_compression_cpu_pct.map(|v| round(v, 2)),
        "windows_dwm_cpu_pct": sample.windows_dwm_cpu_pct.map(|v| round(v, 2)),
        "background_gpu_pct": sample.background_gpu_pct.map(|v| round(v, 2)),
        "background_gpu_other_adapters_pct": sample.background_gpu_other_adapters_pct.map(|v| round(v, 2)),
        "render_adapter": sample.render_adapter,
        "vram_other_mib": sample.vram_other_mib.map(|v| round(v, 1)),
        "ram_total_mib": round(sample.ram_total_mib, 0),
        "ram_other_mib": round(sample.ram_other_mib, 1),
        "ram_available_mib": round(sample.ram_available_mib, 1),
        "process_count": sample.process_count,
        "gpu_status": sample.gpu_status,
        "vram_status": sample.vram_status,
        "invalid_gpu_counters": sample.invalid_gpu_counters,
        "sampling_cost_ms": round(sample.sampling_cost_ms, 3),
    })
}

#[cfg(any(windows, test))]
struct IdleSummary<'a> {
    idle: bool,
    elapsed_s: f64,
    samples: u32,
    consecutive_idle: u32,
    reasons: &'a [String],
    last_sample: Option<&'a IdleReading>,
}

#[cfg(any(windows, test))]
fn idle_result_json(args: &CheckIdleArgs, summary: &IdleSummary<'_>) -> Value {
    let status = if summary.idle { "IDLE" } else { "BUSY" };
    let last_sample = summary.last_sample.map(|s| {
        let (sample_idle, sample_reasons) = evaluate_idle(s, args);
        idle_sample_json(s, sample_idle, &sample_reasons)
    });
    json!({
        "schema": IDLE_SCHEMA,
        "schema_version": 1,
        "privacy": "numbers only: no process name, window title, path or user name is read or stored",
        "status": status,
        "idle": summary.idle,
        "elapsed_s": round(summary.elapsed_s, 3),
        "samples": summary.samples,
        "consecutive_idle": summary.consecutive_idle,
        "required_consecutive": args.consecutive,
        "reasons": summary.reasons,
        "thresholds": {
            "timeout_s": args.timeout_s,
            "interval_ms": args.interval_ms,
            "consecutive": args.consecutive,
            "max_cpu_pct": args.max_cpu_pct,
            "max_gpu_pct": args.max_gpu_pct,
            "max_vram_mib": args.max_vram_mib,
            "min_ram_mib": args.min_ram_mib,
            "excluded_pids": args.exclude_pids,
            "game_pids": args.game_pids,
        },
        "last_sample": last_sample,
    })
}

#[cfg(windows)]
fn run_check_idle(a: &CheckIdleArgs) -> Result<bool, CliError> {
    use std::io::{self, Write as _};
    use std::time::{Duration, Instant};

    use virage_sys::background::HostSampler;

    let mut sampler = HostSampler::new(a.exclude_pids.clone(), a.game_pids.clone());
    let interval = Duration::from_millis(a.interval_ms);
    let started = Instant::now();

    if a.stream {
        let mut stdout = io::stdout().lock();
        loop {
            std::thread::sleep(interval);
            let reading: IdleReading = sampler.sample().map_err(CliError::Runtime)?.into();
            let (idle, reasons) = evaluate_idle(&reading, a);
            let line = serde_json::to_string(&idle_sample_json(&reading, idle, &reasons))
                .map_err(|e| CliError::Runtime(format!("cannot encode idle sample: {e}")))?;
            match writeln!(stdout, "{line}").and_then(|()| stdout.flush()) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(true),
                Err(e) => return Err(CliError::Runtime(format!("cannot write stdout: {e}"))),
            }
            if a.timeout_s > 0.0 && started.elapsed().as_secs_f64() >= a.timeout_s {
                return Ok(true);
            }
        }
    }

    let mut samples_taken = 0u32;
    let mut consecutive_idle = 0u32;
    loop {
        std::thread::sleep(interval);
        let reading: IdleReading = sampler.sample().map_err(CliError::Runtime)?.into();
        samples_taken = samples_taken.saturating_add(1);
        let (idle, mut reasons) = evaluate_idle(&reading, a);
        consecutive_idle = if idle { consecutive_idle.saturating_add(1) } else { 0 };
        if consecutive_idle >= a.consecutive {
            let doc = idle_result_json(
                a,
                &IdleSummary {
                    idle: true,
                    elapsed_s: started.elapsed().as_secs_f64(),
                    samples: samples_taken,
                    consecutive_idle,
                    reasons: &[],
                    last_sample: Some(&reading),
                },
            );
            let out = serde_json::to_string_pretty(&doc)
                .map_err(|e| CliError::Runtime(format!("cannot encode idle result: {e}")))?;
            println!("{out}");
            return Ok(true);
        }
        if started.elapsed().as_secs_f64() >= a.timeout_s {
            if reasons.is_empty() {
                reasons.push(format!("consecutive_idle={consecutive_idle}/{}", a.consecutive));
            }
            let doc = idle_result_json(
                a,
                &IdleSummary {
                    idle: false,
                    elapsed_s: started.elapsed().as_secs_f64(),
                    samples: samples_taken,
                    consecutive_idle,
                    reasons: &reasons,
                    last_sample: Some(&reading),
                },
            );
            let out = serde_json::to_string_pretty(&doc)
                .map_err(|e| CliError::Runtime(format!("cannot encode idle result: {e}")))?;
            println!("{out}");
            return Ok(false);
        }
    }
}

#[cfg(not(windows))]
fn run_check_idle(_a: &CheckIdleArgs) -> Result<bool, CliError> {
    Err(CliError::Runtime("check-idle is only supported on Windows".to_owned()))
}

/// The last part of a path as shown; `.` and `..` are resolved first, so
/// a folder given as `.` is named by its own name.
pub(crate) fn name_of(p: &Path) -> String {
    let full = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    full.file_name()
        .or_else(|| p.file_name())
        .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Checks one run document with the CSV of the same name and the route
/// file it names, both next to it. An unreadable document is a failed
/// check, so the other paths are still checked and reported.
fn verify_run_file(path: &Path, a: &VerifyArgs) -> verify::Verification {
    let json = match std::fs::read_to_string(path) {
        Ok(j) => j,
        Err(e) => {
            let mut v = verify::Verification::default();
            v.add("readable", false, format!("cannot read {}: {e}", path.display()));
            return v;
        }
    };
    let csv = std::fs::read(path.with_extension("csv")).ok();
    let dir = path.parent().unwrap_or(Path::new("."));
    let route = serde_json::from_str::<Value>(&json).ok().and_then(|doc| folder::route_file_of(dir, &doc));
    verify::verify_run(&RunInputs {
        json: &json,
        csv: csv.as_deref(),
        route: route.as_deref(),
        official_mod_sha256: &a.official,
        restore_tolerance_m: a.restore_tolerance_m,
        snapshot_dir: Some(dir),
    })
}

/// Checks every run document of a series folder, then the folder as one
/// series (file names, duplicates, one series, run numbers, the prewarm
/// run, the summary's presence) and the summary when there is one.
/// Returns the report text and whether everything passed.
pub(crate) fn verify_folder(dir: &Path, a: &VerifyArgs) -> Result<(String, bool), UsageError> {
    let (docs, problems) = folder::run_documents(dir);
    if docs.is_empty() && problems.is_empty() {
        return Err(UsageError(format!("no run documents (prewarm.json, run_NN.json) in {}", dir.display())));
    }
    let mut text = String::new();
    let mut ok = problems.is_empty();
    for p in &problems {
        text += &format!("[FAIL] {p}\n");
    }
    for (file, _) in &docs {
        let v = verify_run_file(&dir.join(file), a);
        ok &= v.passed();
        text += &format!("== {file}\n{}", v.to_text());
    }
    let summary = std::fs::read_to_string(dir.join("series_summary.json")).ok();
    let m = verify::verify_membership(&docs, summary.is_some());
    ok &= m.passed();
    text += &format!("== the run files as one series\n{}", m.to_text());
    if let Some(sum) = summary {
        let v = verify::verify_series(&sum, &docs);
        ok &= v.passed();
        text += &format!("== series_summary.json\n{}", v.to_text());
    }
    Ok((text, ok))
}

fn verify_paths(a: &VerifyArgs) -> Result<(String, bool), UsageError> {
    let (mut text, mut ok) = (String::new(), true);
    for p in &a.paths {
        let (t, passed) = if p.is_dir() {
            verify_folder(p, a)?
        } else if name_of(p) == "series_summary.json" {
            verify_folder(p.parent().unwrap_or(Path::new(".")), a)?
        } else {
            let mut v = verify_run_file(p, a);
            let names_prewarm = std::fs::read_to_string(p)
                .ok()
                .and_then(|j| serde_json::from_str::<Value>(&j).ok())
                .is_some_and(|d| d.pointer("/settings/prewarm").is_some_and(|x| !x.is_null()));
            if names_prewarm {
                v.info("prewarm_reference", "not checked for a single file: verify its folder to check the prewarm run and the series");
            }
            (format!("== {}\n{}", name_of(p), v.to_text()), v.passed())
        };
        text += &format!("#### {}\n{t}", p.display());
        ok &= passed;
    }
    text += if ok { "ALL PASSED\n" } else { "SOME CHECKS FAILED\n" };
    Ok((text, ok))
}

/// The side names: each folder's name, made unique.
fn side_names(folders: &[PathBuf]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for f in folders {
        let base = name_of(f);
        let mut name = base.clone();
        let mut n = 2;
        while names.contains(&name) {
            name = format!("{base} ({n})");
            n += 1;
        }
        names.push(name);
    }
    names
}

/// The report page over the series folders, how many runs passed the
/// verifier of how many, and how many series problems the folders have
/// (each is named on the page and on stderr).
pub(crate) fn build_report(a: &ReportArgs, generated_utc: &str) -> Result<(String, usize, usize, usize), UsageError> {
    let mut runs = Vec::new();
    let mut sides = Vec::new();
    for (dir, side) in a.folders.iter().zip(side_names(&a.folders)) {
        let (docs, unreadable) = folder::run_documents(dir);
        if docs.is_empty() {
            return Err(UsageError(format!("no run documents in {}", dir.display())));
        }
        let problems = folder::series_problems(dir, &docs, &unreadable);
        for p in &problems {
            eprintln!("{}: {p}", dir.display());
        }
        sides.push(html::SideCheck { group: side.clone(), problems });
        for (file, doc) in &docs {
            let json = std::fs::read_to_string(dir.join(file)).map_err(|e| UsageError(format!("cannot read {file}: {e}")))?;
            let csv = std::fs::read(dir.join(file).with_extension("csv")).ok();
            let route = folder::route_file_of(dir, doc);
            let files = html::RunFiles { file, json: &json, csv: csv.as_deref(), route: route.as_deref() };
            let mut run = html::report_run_in_dir(&side, &files, Some(dir)).map_err(UsageError)?;
            run.attach_collectors_from_dir(dir);
            runs.push(run);
        }
    }
    let passed = runs.iter().filter(|r| r.verified == Some(true)).count();
    let problems = sides.iter().map(|s| s.problems.len()).sum();
    let page = html::render_checked(&runs, &sides, generated_utc).map_err(UsageError)?;
    Ok((page, passed, runs.len(), problems))
}

pub(crate) fn now_utc() -> String {
    utc_iso8601(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

#[cfg(windows)]
fn launch_gui() -> Result<bool, CliError> {
    gui_app::run_gui().map(|()| true).map_err(CliError::Runtime)
}

#[cfg(not(windows))]
fn launch_gui() -> Result<bool, CliError> {
    Err(CliError::Runtime("the graphical runner is only supported on Windows".to_owned()))
}

fn run(args: &[String]) -> Result<bool, CliError> {
    match parse_args(args)? {
        Command::Gui => launch_gui(),
        Command::Help => {
            print!("{USAGE}");
            Ok(true)
        }
        Command::Verify(a) => {
            let (text, ok) = verify_paths(&a)?;
            print!("{text}");
            Ok(ok)
        }
        Command::CheckIni(path) => {
            let text = std::fs::read_to_string(&path).map_err(|e| UsageError(format!("cannot read {}: {e}", path.display())))?;
            let (ini, warnings) = check_ini(&text);
            for w in &warnings {
                eprintln!("warning: {w}");
            }
            print!("{ini}");
            Ok(warnings.is_empty())
        }
        Command::CheckIdle(a) => run_check_idle(&a),
        Command::ResolveTrack(path) => {
            let track = virage_model::track::resolve_track(&path).map_err(UsageError)?;
            let text = serde_json::to_string_pretty(&track.to_json())
                .map_err(|e| CliError::Runtime(format!("cannot encode the track: {e}")))?;
            println!("{text}");
            Ok(true)
        }
        Command::Report(a) => {
            let (page, passed, total, problems) = build_report(&a, &now_utc())?;
            let out = a.out.clone().unwrap_or_else(|| PathBuf::from("report.html"));
            std::fs::write(&out, page).map_err(|e| UsageError(format!("cannot write {}: {e}", out.display())))?;
            let series = if problems == 0 {
                "every folder is one intact series".to_owned()
            } else {
                format!("{problems} series problem(s), named above and on the page, which says NOT verified")
            };
            println!("{} written: {passed} of {total} run(s) pass the verifier; {series}", out.display());
            Ok(true)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(CliError::Usage(m)) => {
            eprintln!("VIrage-App: {m}\n\n{USAGE}");
            ExitCode::from(2)
        }
        Err(CliError::Runtime(m)) => {
            eprintln!("VIrage-App: {m}");
            ExitCode::from(3)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use virage_model::config::Config;
    use virage_model::report::{FrameSample, RouteInfo, RunReport, finish_run, sha256_hex};
    use virage_model::route::{ArcSpline, FlightRoute, SHIPPED_ROUTES};
    use virage_model::series;

    pub(crate) fn write_series_fixture(dir: &Path, fps: f64) -> Vec<(String, Value)> {
        write_series(dir, fps)
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    /// A temp folder of this test, removed by the test at its end.
    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bf-runner-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A series folder as the `.asi` writes it: the route copy, two
    /// measured runs (JSON, CSV) of the shipped route and the summary.
    fn write_series(dir: &Path, fps: f64) -> Vec<(String, Value)> {
        let text = SHIPPED_ROUTES[0].1;
        let route = FlightRoute::parse(text).unwrap();
        let spline = ArcSpline::build(&route.waypoints).unwrap();
        let c = Config::default();
        std::fs::write(dir.join("city_60s.flight"), text).unwrap();
        let speed = route.speed_mps(spline.total_len());
        let mut docs = Vec::new();
        for index in 1..=2u32 {
            // Two real runs never have the same frame times.
            let dt = ((1000.0 / (fps + f64::from(index - 1) * 0.5)) * 1e4f64).round() / 1e4;
            let (mut t, mut route_t, mut frames) = (0.0f64, 0.0f64, Vec::new());
            while route_t < route.duration_s {
                t += dt;
                route_t += dt / 1000.0;
                let pos = spline.sample_pos((speed * route_t.min(route.duration_s)).min(spline.total_len()));
                frames.push(FrameSample { elapsed_ms: t, dt_ms: dt, pos, sys_pause: 0, live: true });
            }
            let mut r = RunReport {
                run_index: index,
                runs_planned: 2,
                series_id: name_of(dir),
                started_utc: "2026-12-13T12:00:00Z".into(),
                route: RouteInfo {
                    file: "city_60s.flight".into(),
                    sha256: sha256_hex(text.as_bytes()),
                    time_of_day: c.time_of_day.resolve(route.time_of_day),
                    weather: c.weather.resolve(route.weather.clone()),
                    disable_dof: c.disable_dof.resolve(Some(route.disable_dof)).unwrap_or(false),
                    ..RouteInfo::of_route(&route, spline.total_len())
                },
                valid: true,
                route_time_s: route_t,
                restore_error_m: Some(0.0),
                player_restored: Some(true),
                ..RunReport::default()
            };
            r.system.host_exe = "Port.exe".into();
            r.integrity.route_sha256 = r.route.sha256.clone();
            let (csv, doc) = finish_run(&mut r, &frames, &c).unwrap();
            let stem = format!("run_{index:02}");
            std::fs::write(dir.join(format!("{stem}.csv")), csv).unwrap();
            std::fs::write(dir.join(format!("{stem}.json")), serde_json::to_string_pretty(&doc).unwrap()).unwrap();
            docs.push((format!("{stem}.json"), doc));
        }
        let sum = series::series_summary(&docs, 2, Vec::new());
        std::fs::write(dir.join("series_summary.json"), serde_json::to_string_pretty(&sum).unwrap()).unwrap();
        docs
    }

    #[test]
    fn arguments_are_parsed_and_mistakes_named() {
        #[cfg(windows)]
        assert_eq!(parse_args(&[]), Ok(Command::Gui));
        #[cfg(not(windows))]
        assert_eq!(parse_args(&[]), Ok(Command::Help));
        assert_eq!(parse_args(&s(&["gui"])), Ok(Command::Gui));
        assert_eq!(parse_args(&s(&["--gui"])), Ok(Command::Gui));
        assert!(parse_args(&s(&["gui", "extra"])).is_err());
        assert_eq!(parse_args(&s(&["--help"])), Ok(Command::Help));
        let h = "a".repeat(64);
        assert_eq!(
            parse_args(&s(&["verify", "x", "--official", &h.to_ascii_uppercase(), "--restore-tolerance", "0.5", "y"])),
            Ok(Command::Verify(VerifyArgs { paths: vec!["x".into(), "y".into()], official: vec![h], restore_tolerance_m: Some(0.5) }))
        );
        assert_eq!(
            parse_args(&s(&["report", "a", "b", "--out", "r.html"])),
            Ok(Command::Report(ReportArgs { folders: vec!["a".into(), "b".into()], out: Some("r.html".into()) }))
        );
        assert_eq!(parse_args(&s(&["check-ini", "VIrage.ini"])), Ok(Command::CheckIni("VIrage.ini".into())));
        for bad in [&["verify"][..], &["verify", "x", "--official", "12"], &["verify", "x", "--restore-tolerance", "-1"], &["verify", "x", "--frobnicate"], &["report"], &["report", "a", "--out"], &["check-ini"], &["check-ini", "a", "b"], &["fly"]] {
            assert!(parse_args(&s(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_shipped_ini_is_read_without_warnings_and_typos_are_named() {
        let (ini, warnings) = check_ini(virage_model::config::SHIPPED_INI);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(ini.contains("\nhotkey = F6\n") && ini.contains("\npreset = custom\n"), "{ini}");
        // What it prints reads back to the same settings.
        let mut w = Vec::new();
        assert_eq!(Config::parse(&ini, &mut w), Config::parse(virage_model::config::SHIPPED_INI, &mut Vec::new()));
        assert!(w.is_empty(), "{w:?}");
        let (ini, warnings) = check_ini("[BenchFlight]\nhotkey = F6\nmeasured_runs = lots\nwheather = am_clear\n");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        // The rejected value leaves the default in place.
        assert!(ini.contains(&format!("\nmeasured_runs = {}\n", Config::default().measured_runs)), "{ini}");
    }

    #[test]
    fn a_series_folder_verifies_and_an_edit_fails_it() {
        let dir = temp_dir("verify");
        write_series(&dir, 60.0);
        let a = VerifyArgs { paths: vec![dir.clone()], ..VerifyArgs::default() };
        let (text, ok) = verify_paths(&a).unwrap();
        assert!(ok, "{text}");
        assert!(text.contains("== run_01.json\n") && text.contains("== run_02.json\n") && text.contains("== series_summary.json\n"), "{text}");
        assert!(text.contains("[PASS] route_members") && text.ends_with("ALL PASSED\n"), "{text}");
        // A single run document, and the summary named directly.
        let one = VerifyArgs { paths: vec![dir.join("run_02.json"), dir.join("series_summary.json")], ..VerifyArgs::default() };
        assert!(verify_paths(&one).unwrap().1);
        // An official hash list that does not hold this build fails it.
        let strict = VerifyArgs { official: vec!["0".repeat(64)], ..VerifyArgs { paths: vec![dir.join("run_01.json")], ..VerifyArgs::default() } };
        assert!(!verify_paths(&strict).unwrap().1);
        // An edited CSV row fails the run and the folder.
        let csv = std::fs::read_to_string(dir.join("run_01.csv")).unwrap();
        std::fs::write(dir.join("run_01.csv"), csv.replacen(",16.6667,60.00,", ",10.0000,100.00,", 1)).unwrap();
        let (text, ok) = verify_paths(&a).unwrap();
        assert!(!ok && text.contains("[FAIL] csv_sha256") && text.ends_with("SOME CHECKS FAILED\n"), "{text}");
        // Without the CSV a run cannot pass.
        std::fs::remove_file(dir.join("run_01.csv")).unwrap();
        let (text, ok) = verify_paths(&a).unwrap();
        assert!(!ok && text.contains("[FAIL] csv "), "{text}");
        // A broken run document is named and fails the folder.
        std::fs::write(dir.join("run_03.json"), "{").unwrap();
        let (text, _) = verify_paths(&a).unwrap();
        assert!(text.contains("[FAIL] run_03.json in the series folder is not readable JSON"), "{text}");
        // Nothing to verify: a usage error (exit code 2).
        let empty = temp_dir("verify-empty");
        assert!(verify_paths(&VerifyArgs { paths: vec![empty.clone()], ..VerifyArgs::default() }).is_err());
        // A file that cannot be read fails, and the other paths are still checked.
        let (text, ok) = verify_paths(&VerifyArgs { paths: vec![empty.join("run_01.json")], ..VerifyArgs::default() }).unwrap();
        assert!(!ok && text.contains("[FAIL] readable"), "{text}");
        std::fs::remove_dir_all(&empty).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_copied_run_fails_the_folder_and_the_page_names_it() {
        let dir = temp_dir("copied");
        write_series(&dir, 60.0);
        let a = VerifyArgs { paths: vec![dir.clone()], ..VerifyArgs::default() };
        let (text, ok) = verify_paths(&a).unwrap();
        assert!(ok && text.contains("== the run files as one series\n[PASS] file_names"), "{text}");
        // Audit C01b: a genuine run copied over another one, byte for byte.
        for ext in ["json", "csv"] {
            std::fs::copy(dir.join(format!("run_02.{ext}")), dir.join(format!("run_01.{ext}"))).unwrap();
        }
        let (text, ok) = verify_paths(&a).unwrap();
        assert!(!ok, "{text}");
        for f in ["[FAIL] file_names           run_01.json holds run 2", "[FAIL] no_duplicates", "[FAIL] run_numbers"] {
            assert!(text.contains(f), "{f}\n{text}");
        }
        // Each copy passes on its own; the page still names the series problem.
        let (page, passed, total, problems) =
            build_report(&ReportArgs { folders: vec![dir.clone()], out: None }, "2026-12-13T12:00:00Z").unwrap();
        assert_eq!((passed, total), (2, 2));
        assert!(problems >= 3, "{problems}");
        let open = r#"<script type="application/json" id="bf-data">"#;
        let start = page.find(open).unwrap() + open.len();
        let data: Value = serde_json::from_str(&page[start..start + page[start..].find("</script>").unwrap()]).unwrap();
        let named: Vec<&str> = data["groups"][0]["problems"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(named.iter().any(|p| p.starts_with("file_names: run_01.json holds run 2")), "{named:?}");
        // A folder given as `.` or through `..` is named by its own name.
        assert_eq!(name_of(&dir.join(".")), name_of(&dir));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        assert_eq!(name_of(&dir.join("sub").join("..")), name_of(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_report_compares_the_folders_as_sides() {
        let (a, b) = (temp_dir("report-a"), temp_dir("report-b"));
        write_series(&a, 60.0);
        write_series(&b, 50.0);
        let args = ReportArgs { folders: vec![a.clone(), b.clone(), a.clone()], out: None };
        let (page, passed, total, problems) = build_report(&args, "2026-12-13T12:00:00Z").unwrap();
        assert_eq!((passed, total, problems), (6, 6, 0));
        let open = r#"<script type="application/json" id="bf-data">"#;
        let start = page.find(open).unwrap() + open.len();
        let data: Value = serde_json::from_str(&page[start..start + page[start..].find("</script>").unwrap()]).unwrap();
        let groups: Vec<&str> = data["groups"].as_array().unwrap().iter().map(|g| g["name"].as_str().unwrap()).collect();
        let (na, nb) = (name_of(&a), name_of(&b));
        assert_eq!(groups, [na.clone(), nb, format!("{na} (2)")]);
        assert!(data["runs"].as_array().unwrap().iter().all(|r| r["verified"] == Value::Bool(true)));
        for grp in data["groups"].as_array().unwrap() {
            assert_eq!((&grp["series_checked"], &grp["problems"]), (&Value::Bool(true), &serde_json::json!([])));
        }
        // The page names folders, never the machine's paths.
        let temp = std::env::temp_dir();
        assert!(!page.contains(&*temp.to_string_lossy()), "absolute path in the page");
        assert!(build_report(&ReportArgs { folders: vec![temp_dir("report-empty")], out: None }, "x").is_err());
        for d in [a, b, temp_dir("report-empty")] {
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn check_idle_arguments_are_parsed_and_mistakes_named() {
        assert_eq!(parse_args(&s(&["check-idle"])), Ok(Command::CheckIdle(CheckIdleArgs::default())));
        assert_eq!(
            parse_args(&s(&["check-idle", "--timeout", "0"])),
            Ok(Command::CheckIdle(CheckIdleArgs { timeout_s: 0.0, consecutive: 1, ..CheckIdleArgs::default() }))
        );
        assert_eq!(
            parse_args(&s(&["check-idle", "--timeout", "0", "--consecutive", "3"])),
            Ok(Command::CheckIdle(CheckIdleArgs { timeout_s: 0.0, consecutive: 3, ..CheckIdleArgs::default() }))
        );
        assert_eq!(
            parse_args(&s(&["check-idle", "--consecutive", "3", "--timeout", "0"])),
            Ok(Command::CheckIdle(CheckIdleArgs { timeout_s: 0.0, consecutive: 3, ..CheckIdleArgs::default() }))
        );
        assert_eq!(
            parse_args(&s(&[
                "check-idle",
                "--timeout",
                "15.5",
                "--interval-ms",
                "500",
                "--consecutive",
                "4",
                "--max-cpu",
                "8.5",
                "--max-gpu",
                "10",
                "--max-vram-mib",
                "2048",
                "--min-ram-mib",
                "4096",
                "--exclude-pid",
                "1234",
                "--exclude-pid",
                "5678",
                "--game-pid",
                "4242",
                "--stream",
            ])),
            Ok(Command::CheckIdle(CheckIdleArgs {
                timeout_s: 15.5,
                interval_ms: 500,
                consecutive: 4,
                max_cpu_pct: 8.5,
                max_gpu_pct: 10.0,
                max_vram_mib: Some(2048.0),
                min_ram_mib: 4096.0,
                exclude_pids: vec![1234, 5678],
                game_pids: vec![4242],
                stream: true,
            }))
        );
        for bad in [
            &["check-idle", "--timeout", "-1"][..],
            &["check-idle", "--timeout", "nan"],
            &["check-idle", "--timeout"],
            &["check-idle", "--interval-ms", "50"],
            &["check-idle", "--interval-ms", "60001"],
            &["check-idle", "--consecutive", "0"],
            &["check-idle", "--consecutive", "61"],
            &["check-idle", "--max-cpu", "-0.1"],
            &["check-idle", "--max-cpu", "100.1"],
            &["check-idle", "--max-gpu", "101"],
            &["check-idle", "--max-vram-mib", "-1"],
            &["check-idle", "--min-ram-mib", "-1"],
            &["check-idle", "--exclude-pid", "abc"],
            &["check-idle", "--game-pid", "abc"],
            &["check-idle", "--game-pid"],
            &["check-idle", "--unknown"],
            &["check-idle", "extra"],
        ] {
            assert!(parse_args(&s(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn check_idle_verdict_and_json_schemas_are_numeric_only() {
        let base = IdleReading {
            qpc_ticks: 100_000_000,
            qpc_hz: 10_000_000,
            qpc_ns: Some(10_000_000_000),
            interval_s: 1.002,
            background_cpu_pct: 2.4,
            windows_system_cpu_pct: Some(0.2),
            windows_memory_compression_cpu_pct: None,
            windows_dwm_cpu_pct: Some(0.1),
            background_gpu_pct: Some(1.5),
            background_gpu_other_adapters_pct: Some(0.0),
            render_adapter: None,
            vram_other_mib: Some(512.0),
            ram_total_mib: 32_768.0,
            ram_other_mib: 8_192.0,
            ram_available_mib: 24_000.0,
            process_count: 180,
            gpu_status: "ok".to_owned(),
            vram_status: "ok".to_owned(),
            invalid_gpu_counters: 0,
            sampling_cost_ms: 1.8,
        };
        let args = CheckIdleArgs::default();
        assert_eq!(evaluate_idle(&base, &args), (true, Vec::new()));

        // Exact boundary values stay idle (so --max-cpu 100 --max-gpu 100 never rejects).
        let boundary = IdleReading {
            background_cpu_pct: 5.0,
            background_gpu_pct: Some(5.0),
            ram_available_mib: 1024.0,
            ..base.clone()
        };
        assert_eq!(evaluate_idle(&boundary, &args), (true, Vec::new()));

        // Permanently unavailable GPU/VRAM counters stay null and do not fail idle.
        let no_gpu = IdleReading {
            background_gpu_pct: None,
            vram_other_mib: None,
            gpu_status: "unavailable: PDH counter missing".to_owned(),
            vram_status: "unavailable: PDH counter missing".to_owned(),
            ..base.clone()
        };
        assert_eq!(evaluate_idle(&no_gpu, &args), (true, Vec::new()));

        // A mid-run PDH collection error (`error: ...`) must NOT certify idle.
        let gpu_err = IdleReading {
            background_gpu_pct: None,
            gpu_status: "error: PdhCollectQueryData failed".to_owned(),
            ..base.clone()
        };
        assert_eq!(evaluate_idle(&gpu_err, &args), (false, vec!["gpu_counter=error".to_owned()]));

        let vram_err = IdleReading {
            vram_other_mib: None,
            vram_status: "error: PDH memory counter read failed".to_owned(),
            ..base.clone()
        };
        let with_vram_limit = CheckIdleArgs { max_vram_mib: Some(2048.0), ..args.clone() };
        assert_eq!(
            evaluate_idle(&vram_err, &with_vram_limit),
            (false, vec!["vram_counter=error".to_owned()])
        );

        // Load on a GPU the game does not render on is reported, never judged.
        let hybrid = IdleReading {
            background_gpu_other_adapters_pct: Some(30.456),
            render_adapter: Some("luid_0x00000000_0x000142db".to_owned()),
            ..base.clone()
        };
        assert_eq!(evaluate_idle(&hybrid, &args), (true, Vec::new()));
        let hybrid_doc = idle_sample_json(&hybrid, true, &[]);
        assert_eq!(hybrid_doc["background_gpu_pct"], json!(1.5));
        assert_eq!(hybrid_doc["background_gpu_other_adapters_pct"], json!(30.46));
        assert_eq!(hybrid_doc["render_adapter"], json!("luid_0x00000000_0x000142db"));
        assert_eq!(idle_sample_json(&base, true, &[])["render_adapter"], Value::Null);

        // Windows' own load is reported, never judged on its own.
        let paging = IdleReading {
            windows_system_cpu_pct: Some(17.004),
            windows_memory_compression_cpu_pct: Some(8.0),
            windows_dwm_cpu_pct: Some(3.996),
            ..base.clone()
        };
        assert_eq!(evaluate_idle(&paging, &args), (true, Vec::new()));
        let paging_doc = idle_sample_json(&paging, true, &[]);
        assert_eq!(paging_doc["background_cpu_pct"], json!(2.4));
        assert_eq!(paging_doc["windows_system_cpu_pct"], json!(17.0));
        assert_eq!(paging_doc["windows_memory_compression_cpu_pct"], json!(8.0));
        assert_eq!(paging_doc["windows_dwm_cpu_pct"], json!(4.0));
        assert_eq!(idle_sample_json(&base, true, &[])["windows_memory_compression_cpu_pct"], Value::Null);

        // Each threshold produces its numeric-only reason.
        let busy = IdleReading {
            background_cpu_pct: 18.5,
            background_gpu_pct: Some(12.3),
            vram_other_mib: Some(2500.0),
            ram_available_mib: 512.0,
            ..base.clone()
        };
        let strict = CheckIdleArgs { max_vram_mib: Some(2048.0), ..args.clone() };
        let (idle, reasons) = evaluate_idle(&busy, &strict);
        assert!(!idle);
        assert_eq!(
            reasons,
            vec![
                "background_cpu=18.5%".to_owned(),
                "background_gpu=12.3%".to_owned(),
                "background_vram=2500 MiB".to_owned(),
                "ram_available=512 MiB".to_owned(),
            ]
        );

        let sample_doc = idle_sample_json(&busy, idle, &reasons);
        assert_eq!(sample_doc["schema"], json!("virage.idle.sample"));
        assert_eq!(sample_doc["idle"], json!(false));
        assert_eq!(sample_doc["overloaded"], json!(true));
        assert_eq!(sample_doc["qpc_ns"], json!(10_000_000_000u64));

        let result_doc = idle_result_json(
            &strict,
            &IdleSummary {
                idle: false,
                elapsed_s: 30.1,
                samples: 30,
                consecutive_idle: 0,
                reasons: &reasons,
                last_sample: Some(&busy),
            },
        );
        assert_eq!(result_doc["schema"], json!("virage.idle"));
        assert_eq!(result_doc["status"], json!("BUSY"));
        assert_eq!(result_doc["last_sample"]["schema"], json!("virage.idle.sample"));
        assert_eq!(result_doc["thresholds"]["max_vram_mib"], json!(2048.0));
    }
}
