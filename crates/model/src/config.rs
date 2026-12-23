// SPDX-License-Identifier: GPL-3.0-or-later
//! `VIrage.ini` parser and environment overrides.
//!
//! A missing file or bad value never stops the mod: defaults apply and every
//! problem is reported as a warning in the log and in the result notes.

use std::path::{Path, PathBuf};

use crate::route::{parse_bool, parse_hhmm, valid_weather};
use crate::settings::Preset;

/// When the live status overlay is on screen (ROADMAP stage C). It is never
/// drawn into the game's frames: it is a window of its own above the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayMode {
    /// Shown whenever the game is the foreground window.
    On,
    /// Hidden while a run measures (and in the last seconds before it), shown
    /// for the start, the warm-up, the pauses and the result: no window above
    /// the game while frames are measured.
    BetweenRuns,
    /// No overlay window at all (headless runs).
    Off,
}

impl OverlayMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::BetweenRuns => "between_runs",
            Self::Off => "off",
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "on" | "true" => Some(Self::On),
            "between_runs" => Some(Self::BetweenRuns),
            "off" | "false" => Some(Self::Off),
            _ => None,
        }
    }
}

/// `Route` = use the route file's value, `Keep` = leave the title alone.
#[derive(Clone, Debug, PartialEq)]
pub enum Override<T> {
    Route,
    Keep,
    Set(T),
}

impl<T: Clone> Override<T> {
    pub fn resolve(&self, route: Option<T>) -> Option<T> {
        match self {
            Self::Route => route,
            Self::Keep => None,
            Self::Set(v) => Some(v.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub hotkey_vk: u16,
    pub hotkey_name: String,
    pub auto_start: bool,
    pub auto_start_delay_s: f64,
    pub exit_after_run: bool,
    pub route: PathBuf,
    pub output_dir: PathBuf,
    pub label: String,
    pub time_of_day: Override<(u8, u8)>,
    pub weather: Override<String>,
    pub disable_dof: Override<bool>,
    pub strict_sys_pause: bool,
    /// Longest single streaming pause tolerated in the default mode (ms);
    /// `0` = no limit.
    pub max_streaming_pause_ms: f64,
    pub beep: bool,
    /// How long the worker looks for the title image before giving up.
    pub image_wait_s: f64,
    /// Measured runs per series (1..=100) in one game session. `0` is only
    /// accepted from `VIRAGE_RUNS` together with a prewarm run (the
    /// runner's prewarm-only process before a restart).
    pub measured_runs: u32,
    /// Prewarm runs (0 or 1) flown before the measured runs and never
    /// aggregated; `None` = auto: one for a series (`measured_runs > 1`),
    /// none for a single run.
    pub warmup_runs: Option<u32>,
    /// Settle time between two runs of a series (player is already back).
    pub between_runs_pause_s: f64,
    /// Standard profile the runs are checked against (`custom` = none):
    /// decides the settings seal, never changes a setting of the title.
    pub preset: Preset,
    /// The live status overlay (see [`OverlayMode`]).
    pub overlay: OverlayMode,
    /// Post-run non-invasive verification snapshots at fixed route poses
    /// (captured after the measured window closes; never hooks DXGI/D3D12).
    pub proof_screenshots: bool,
    /// Environment only (`VIRAGE_SERIES_DIR`): write runs straight into
    /// this folder and leave the series summary to the runner (used by the
    /// runner's "fresh process per run" mode).
    pub series_dir: Option<PathBuf>,
    /// Environment only (`VIRAGE_RUN_INDEX`): number of the first run
    /// written by this process (1-based).
    pub first_run_index: u32,
    /// Environment only (`VIRAGE_SERIES_RUNS`): measured runs of the
    /// whole series when the runner flies them in several processes
    /// (`run.of` and the series summary's `runs_planned`).
    pub series_runs: Option<u32>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            // F6: free in the ports tested (Legend binds F5 and F7 to F10).
            hotkey_vk: 0x75,
            hotkey_name: "F6".to_owned(),
            auto_start: false,
            auto_start_delay_s: 10.0,
            exit_after_run: false,
            route: PathBuf::from(r"routes\city_60s.flight"),
            output_dir: PathBuf::from(r"VIrage\results"),
            label: String::new(),
            time_of_day: Override::Route,
            weather: Override::Route,
            disable_dof: Override::Route,
            strict_sys_pause: false,
            max_streaming_pause_ms: 2000.0,
            beep: true,
            image_wait_s: 900.0,
            measured_runs: 1,
            warmup_runs: None,
            between_runs_pause_s: 5.0,
            preset: Preset::Custom,
            overlay: OverlayMode::On,
            proof_screenshots: false,
            series_dir: None,
            first_run_index: 1,
            series_runs: None,
        }
    }
}

/// Virtual-key code for `F1`..`F24`, a letter/digit, or `0x..` hex.
pub fn parse_hotkey(v: &str) -> Option<u16> {
    let u = v.trim().to_ascii_uppercase();
    if let Some(n) = u.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
        return (1..=24).contains(&n).then_some(0x70 + n - 1);
    }
    if let Some(hex) = u.strip_prefix("0X") {
        return u16::from_str_radix(hex, 16)
            .ok()
            .filter(|k| (1..=0xFE).contains(k));
    }
    match u.as_bytes() {
        [c] if c.is_ascii_alphanumeric() => Some(u16::from(*c)),
        _ => match u.as_str() {
            "PAUSE" => Some(0x13),
            "SCROLLLOCK" => Some(0x91),
            "INSERT" => Some(0x2D),
            "HOME" => Some(0x24),
            "END" => Some(0x23),
            _ => None,
        },
    }
}

fn set<T>(slot: &mut T, v: T) -> Option<()> {
    *slot = v;
    Some(())
}

fn parse_secs(v: &str, max: f64) -> Option<f64> {
    v.parse::<f64>()
        .ok()
        .filter(|s| s.is_finite() && (0.0..=max).contains(s))
}

/// True if `s` begins with a Windows drive prefix (`X:` where `X` is ASCII
/// alphabetic), whether absolute (`X:\...`) or drive-relative (`X:foo`).
fn has_win_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// True if `s` is an absolute Windows path on a local drive (`X:\...`,
/// `X:/...`) or a UNC/device path (`\\...`, `//...`).
fn is_windows_absolute(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/'))
        || s.starts_with(r"\\")
        || s.starts_with("//")
}

/// `route` and `output_dir`: relative paths only, resolved against the
/// folder of the `.asi`, and never climbing out of it with `..`. Absolute,
/// rooted (`\x`, `/x`), drive-relative (`D:x`) and network (`\\server\share`)
/// paths are refused: BenchFlight reads and writes only below its own
/// folder, and never opens a network path (which would log in to that
/// server with the user's credentials).
///
/// Evaluated with an explicit host-independent Windows path grammar so
/// `virage-model` and `VIrage-App check-ini` enforce the exact
/// same rules on Windows and Linux.
fn sane_rel_path(v: &str) -> Option<PathBuf> {
    let v = v.trim().trim_matches('"');
    let ok = !v.is_empty()
        && !v.starts_with(['\\', '/'])
        && !has_win_drive_prefix(v)
        && !v.contains(':')
        && v.split(['\\', '/']).all(|seg| seg != "..");
    ok.then(|| PathBuf::from(v))
}

/// `VIRAGE_SERIES_DIR` (or legacy `BENCHFLIGHT_SERIES_DIR`): an absolute path
/// on a local drive (`X:\...` or `X:/...`), without `..`; network, device,
/// rooted and drive-relative paths are refused. Evaluated host-independently so
/// Windows and Linux agree.
pub fn local_absolute_dir(v: &str) -> Option<PathBuf> {
    let v = v.trim();
    let b = v.as_bytes();
    let local_drive = b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && matches!(b[2], b'\\' | b'/');
    if !local_drive {
        return None;
    }
    let rest = &v[3..];
    let rest_ok = !rest.contains(':') && rest.split(['\\', '/']).all(|seg| seg != "..");
    rest_ok.then(|| PathBuf::from(v))
}

/// A section name as it may appear in a warning: a plain identifier, else
/// nothing (prevents echoing paths, usernames or arbitrary text from `[...]`).
fn shown_section(section: &str) -> String {
    if (1..=32).contains(&section.len())
        && section
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        format!("[{section}]")
    } else {
        "an unknown section".into()
    }
}

/// A setting name as it may appear in a warning: a plain identifier, else
/// nothing (the INI may hold anything left of `=`; warnings reach the
/// result files and never echo what the user typed beyond a known shape).
fn shown_key(key: &str) -> String {
    if (1..=32).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
        format!("`{key}`")
    } else {
        "a setting".into()
    }
}

impl Config {
    /// Parses INI text. Unknown keys and invalid values become warnings.
    pub fn parse(text: &str, warnings: &mut Vec<String>) -> Self {
        let mut c = Self::default();
        let mut section = String::new();
        for (idx, raw) in text.trim_start_matches('\u{FEFF}').lines().enumerate() {
            let n = idx + 1;
            let line = raw.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = s.trim().to_ascii_lowercase();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                warnings.push(format!("ini line {n}: expected `key = value`"));
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            // Inline comments: `value ; comment`.
            let value = value.split([';', '#']).next().unwrap_or_default().trim();
            // `[VIrage]`; `[BenchFlight]` is the BenchFlight 0.1 / VIrage 0.7 name.
            if !section.is_empty() && section != "virage" && section != "benchflight" {
                warnings.push(format!("ini line {n}: unknown section {}", shown_section(&section)));
                continue;
            }
            if !c.apply(&key, value) {
                // The value itself is never repeated: it may be a path or a
                // name, and warnings reach the result files.
                warnings.push(if KEYS.contains(&key.as_str()) {
                    format!("ini line {n}: invalid value for {} (kept the default)", shown_key(&key))
                } else {
                    format!("ini line {n}: unknown setting {} (ignored)", shown_key(&key))
                });
            }
        }
        c
    }

    /// Applies one setting; `false` if the key or value is invalid.
    pub fn apply(&mut self, key: &str, value: &str) -> bool {
        let lower = value.to_ascii_lowercase();
        match key {
            "hotkey" => parse_hotkey(value).map(|vk| {
                self.hotkey_vk = vk;
                self.hotkey_name = value.trim().to_ascii_uppercase();
            }),
            "auto_start" => parse_bool(value).map(|v| self.auto_start = v),
            "auto_start_delay_s" => parse_secs(value, 600.0).map(|v| self.auto_start_delay_s = v),
            "exit_after_run" => parse_bool(value).map(|v| self.exit_after_run = v),
            "route" => sane_rel_path(value).map(|v| self.route = v),
            "output_dir" => sane_rel_path(value).map(|v| self.output_dir = v),
            // The label ends the result folder's name: Windows drops a
            // trailing dot from a folder name, so a label never ends (or
            // starts) with one and the folder keeps the name it was given.
            "label" => {
                let ok = value.len() <= 48
                    && !value.starts_with('.')
                    && !value.ends_with('.')
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
                ok.then(|| self.label = value.to_owned())
            }
            "time_of_day" => match lower.as_str() {
                "route" => set(&mut self.time_of_day, Override::Route),
                "keep" => set(&mut self.time_of_day, Override::Keep),
                _ => parse_hhmm(value).map(|hm| self.time_of_day = Override::Set(hm)),
            },
            "weather" => match lower.as_str() {
                "route" => set(&mut self.weather, Override::Route),
                "keep" => set(&mut self.weather, Override::Keep),
                w if valid_weather(w) => set(&mut self.weather, Override::Set(w.to_owned())),
                _ => None,
            },
            "disable_dof" => match lower.as_str() {
                "route" => set(&mut self.disable_dof, Override::Route),
                "keep" => set(&mut self.disable_dof, Override::Keep),
                _ => parse_bool(value).map(|v| self.disable_dof = Override::Set(v)),
            },
            "strict_sys_pause" => parse_bool(value).map(|v| self.strict_sys_pause = v),
            "max_streaming_pause_ms" => {
                parse_secs(value, 600_000.0).map(|v| self.max_streaming_pause_ms = v)
            }
            "beep" => parse_bool(value).map(|v| self.beep = v),
            "image_wait_s" => parse_secs(value, 86_400.0).map(|v| self.image_wait_s = v),
            // `runs` is the older name of `measured_runs`.
            "measured_runs" | "runs" => value
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=MAX_RUNS).contains(n))
                .map(|n| self.measured_runs = n),
            "warmup_runs" => match lower.as_str() {
                "auto" => set(&mut self.warmup_runs, None),
                v => v
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n <= MAX_WARMUP_RUNS)
                    .map(|n| self.warmup_runs = Some(n)),
            },
            "between_runs_pause_s" => {
                parse_secs(value, 600.0).map(|v| self.between_runs_pause_s = v)
            }
            "preset" => Preset::parse(value).map(|p| self.preset = p),
            "overlay" => OverlayMode::parse(value).map(|m| self.overlay = m),
            "proof_screenshots" => parse_bool(value).map(|v| self.proof_screenshots = v),
            _ => None,
        }
        .is_some()
    }

    /// `VIRAGE_AUTO=1`, `VIRAGE_EXIT=1`, `VIRAGE_ROUTE`, `VIRAGE_OUTPUT`,
    /// `VIRAGE_LABEL`, `VIRAGE_RUNS` (measured runs, 0 = prewarm only),
    /// `VIRAGE_WARMUP_RUNS`, `VIRAGE_PRESET` and `VIRAGE_OVERLAY` override
    /// the INI; `VIRAGE_SERIES_DIR` (absolute), `VIRAGE_RUN_INDEX` and
    /// `VIRAGE_SERIES_RUNS` exist only as environment variables (for a
    /// series flown in several processes).
    ///
    /// Legacy `BENCHFLIGHT_*` names are accepted as aliases whenever the
    /// corresponding `VIRAGE_*` variable is unset or blank (#49: write the
    /// new name, read both), emitting one warning naming the legacy keys.
    pub fn apply_env(&mut self, get: impl Fn(&str) -> Option<String>, warnings: &mut Vec<String>) {
        let mut legacy_used: Vec<&'static str> = Vec::new();
        let mut read_env =
            |primary: &'static str, legacy: &'static str| -> Option<(&'static str, String)> {
                if let Some(v) = get(primary).filter(|v| !v.trim().is_empty()) {
                    return Some((primary, v));
                }
                if let Some(v) = get(legacy).filter(|v| !v.trim().is_empty()) {
                    legacy_used.push(legacy);
                    return Some((legacy, v));
                }
                None
            };

        if let Some((var, v)) = read_env("VIRAGE_SERIES_DIR", "BENCHFLIGHT_SERIES_DIR") {
            match local_absolute_dir(&v) {
                Some(p) => self.series_dir = Some(p),
                None => warnings.push(format!(
                    "environment {var} ignored (must be an absolute folder on a local drive, without `..`)"
                )),
            }
        }
        if let Some((var, v)) = read_env("VIRAGE_RUN_INDEX", "BENCHFLIGHT_RUN_INDEX") {
            match v.trim().parse::<u32>() {
                Ok(n) if (1..=9999).contains(&n) => self.first_run_index = n,
                _ => warnings.push(format!("environment {var} ignored (1 to 9999)")),
            }
        }
        if let Some((var, v)) = read_env("VIRAGE_SERIES_RUNS", "BENCHFLIGHT_SERIES_RUNS") {
            match v.trim().parse::<u32>() {
                Ok(n) if (1..=MAX_RUNS).contains(&n) => self.series_runs = Some(n),
                _ => warnings.push(format!("environment {var} ignored (1 to {MAX_RUNS})")),
            }
        }
        if let Some((var, v)) = read_env("VIRAGE_RUNS", "BENCHFLIGHT_RUNS") {
            match v.trim().parse::<u32>() {
                Ok(n) if n <= MAX_RUNS => self.measured_runs = n,
                _ => warnings.push(format!("environment {var} ignored (0 to {MAX_RUNS})")),
            }
        }
        for (primary, legacy, key) in [
            ("VIRAGE_WARMUP_RUNS", "BENCHFLIGHT_WARMUP_RUNS", "warmup_runs"),
            ("VIRAGE_AUTO", "BENCHFLIGHT_AUTO", "auto_start"),
            ("VIRAGE_EXIT", "BENCHFLIGHT_EXIT", "exit_after_run"),
            ("VIRAGE_ROUTE", "BENCHFLIGHT_ROUTE", "route"),
            ("VIRAGE_OUTPUT", "BENCHFLIGHT_OUTPUT", "output_dir"),
            ("VIRAGE_LABEL", "BENCHFLIGHT_LABEL", "label"),
            ("VIRAGE_PRESET", "BENCHFLIGHT_PRESET", "preset"),
            ("VIRAGE_OVERLAY", "BENCHFLIGHT_OVERLAY", "overlay"),
            ("VIRAGE_SNAPSHOTS", "BENCHFLIGHT_SNAPSHOTS", "proof_screenshots"),
            ("VIRAGE_STRICT_SYS_PAUSE", "BENCHFLIGHT_STRICT_SYS_PAUSE", "strict_sys_pause"),
            (
                "VIRAGE_MAX_STREAMING_PAUSE_MS",
                "BENCHFLIGHT_MAX_STREAMING_PAUSE_MS",
                "max_streaming_pause_ms",
            ),
            (
                "VIRAGE_BETWEEN_RUNS_PAUSE_S",
                "BENCHFLIGHT_BETWEEN_RUNS_PAUSE_S",
                "between_runs_pause_s",
            ),
        ] {
            if let Some((var, v)) = read_env(primary, legacy)
                && !self.apply(key, v.trim())
            {
                warnings.push(format!("environment {var} ignored (invalid value)"));
            }
        }
        if !legacy_used.is_empty() {
            warnings.push(format!(
                "read legacy BENCHFLIGHT_* environment variable(s): {} (rename to VIRAGE_*)",
                legacy_used.join(", ")
            ));
        }
        if self.measured_runs == 0 && self.warmup_runs_effective() == 0 {
            warnings.push("VIRAGE_RUNS=0 needs VIRAGE_WARMUP_RUNS=1; flying one measured run".into());
            self.measured_runs = 1;
        }
    }

    /// Prewarm runs actually flown (`auto` resolved).
    pub fn warmup_runs_effective(&self) -> u32 {
        self.warmup_runs.unwrap_or(u32::from(self.measured_runs > 1))
    }

    /// The runs this process flies, in order: the prewarm run (if any), then
    /// the measured runs numbered from `first_run_index`.
    pub fn run_plan(&self) -> Vec<RunKind> {
        let mut plan: Vec<RunKind> = (0..self.warmup_runs_effective())
            .map(|_| RunKind::Prewarm)
            .collect();
        plan.extend((0..self.measured_runs).map(|i| RunKind::Measured(self.first_run_index + i)));
        plan
    }

    pub fn resolve(&self, root: &Path, p: &Path) -> PathBuf {
        if p.is_absolute() || p.to_str().is_some_and(is_windows_absolute) {
            return p.to_path_buf();
        }
        if root.as_os_str().is_empty() {
            return p.to_path_buf();
        }
        if let (Some(r), Some(rel)) = (root.to_str(), p.to_str()) {
            let win_style = is_windows_absolute(r)
                || r.contains('\\')
                || (!r.starts_with('/') && rel.contains('\\'));
            if win_style {
                if r.ends_with(['\\', '/']) {
                    return PathBuf::from(format!("{r}{rel}"));
                }
                return PathBuf::from(format!("{r}\\{rel}"));
            }
        }
        root.join(p)
    }

    /// Renders an INI that [`Config::parse`] reads back to the same values
    /// (environment-only fields excluded): `VIrage-App check-ini`
    /// shows every setting as BenchFlight reads it.
    pub fn to_ini(&self) -> String {
        fn ov<T>(o: &Override<T>, f: impl Fn(&T) -> String) -> String {
            match o {
                Override::Route => "route".to_owned(),
                Override::Keep => "keep".to_owned(),
                Override::Set(v) => f(v),
            }
        }
        let b = |v: bool| if v { "true" } else { "false" };
        let mut out = String::from(
            "; VIrage.ini as VIrage reads it (VIrage-App check-ini).\n\
             ; See the shipped VIrage.ini for a description of every setting.\n\n[VIrage]\n",
        );
        let lines = [
            ("hotkey", self.hotkey_name.clone()),
            ("auto_start", b(self.auto_start).to_owned()),
            ("auto_start_delay_s", fmt_num(self.auto_start_delay_s)),
            ("exit_after_run", b(self.exit_after_run).to_owned()),
            ("measured_runs", self.measured_runs.to_string()),
            (
                "warmup_runs",
                self.warmup_runs.map_or("auto".to_owned(), |n| n.to_string()),
            ),
            ("between_runs_pause_s", fmt_num(self.between_runs_pause_s)),
            ("preset", self.preset.key().to_owned()),
            ("overlay", self.overlay.key().to_owned()),
            ("proof_screenshots", b(self.proof_screenshots).to_owned()),
            ("route", self.route.display().to_string()),
            ("output_dir", self.output_dir.display().to_string()),
            ("label", self.label.clone()),
            (
                "time_of_day",
                ov(&self.time_of_day, |(h, m)| format!("{h:02}:{m:02}")),
            ),
            ("weather", ov(&self.weather, Clone::clone)),
            ("disable_dof", ov(&self.disable_dof, |v| b(*v).to_owned())),
            ("strict_sys_pause", b(self.strict_sys_pause).to_owned()),
            (
                "max_streaming_pause_ms",
                fmt_num(self.max_streaming_pause_ms),
            ),
            ("beep", b(self.beep).to_owned()),
            ("image_wait_s", fmt_num(self.image_wait_s)),
        ];
        for (k, v) in lines {
            out.push_str(&format!("{k} = {v}\n"));
        }
        out
    }
}

/// Upper bound for `measured_runs`.
pub const MAX_RUNS: u32 = 100;

/// Every key [`Config::apply`] knows (`runs` is the older name of
/// `measured_runs`).
pub const KEYS: [&str; 21] = [
    "hotkey",
    "auto_start",
    "auto_start_delay_s",
    "exit_after_run",
    "route",
    "output_dir",
    "label",
    "time_of_day",
    "weather",
    "disable_dof",
    "strict_sys_pause",
    "max_streaming_pause_ms",
    "beep",
    "image_wait_s",
    "measured_runs",
    "runs",
    "warmup_runs",
    "between_runs_pause_s",
    "preset",
    "overlay",
    "proof_screenshots",
];
/// Upper bound for `warmup_runs`.
pub const MAX_WARMUP_RUNS: u32 = 1;

/// One entry of [`Config::run_plan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunKind {
    /// Flies the whole route to fill shader/PSO/asset caches; written as
    /// `prewarm.*` with `"is_warmup_run": true` and never aggregated.
    Prewarm,
    /// Measured run with its 1-based index.
    Measured(u32),
}

impl RunKind {
    /// File stem of the run's result files.
    pub fn stem(self) -> String {
        match self {
            Self::Prewarm => "prewarm".to_owned(),
            Self::Measured(i) => crate::report::run_stem(i),
        }
    }

    /// `run.index` in the run document (0 for the prewarm run).
    pub fn index(self) -> u32 {
        match self {
            Self::Prewarm => 0,
            Self::Measured(i) => i,
        }
    }
}

/// The `VIrage.ini` shipped next to the `.asi` (all defaults).
pub const SHIPPED_INI: &str = include_str!("../../../VIrage.ini");
/// The `VIrage.ini` shipped with the headless (`--no-default-features`) build.
pub const SHIPPED_HEADLESS_INI: &str = include_str!("../../../VIrage.headless.ini");

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_ini_has_crlf_line_ends_on_every_checkout() {
        // Compiled into the .asi: other line ends would change mod_sha256
        // (.gitattributes pins them).
        for (name, ini) in [
            ("VIrage.ini", SHIPPED_INI),
            ("VIrage.headless.ini", SHIPPED_HEADLESS_INI),
        ] {
            let lf = ini.matches('\n').count();
            assert!(lf > 30, "{name}");
            assert_eq!(ini.matches("\r\n").count(), lf, "{name} must have CRLF line ends");
            assert_eq!(ini.matches('\r').count(), lf, "{name}");
        }
    }

    #[test]
    fn shipped_ini_parses_cleanly_to_the_defaults() {
        let mut w = Vec::new();
        let c = Config::parse(SHIPPED_INI, &mut w);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c, Config::default());
    }

    #[test]
    fn shipped_headless_ini_parses_cleanly_to_headless_policy() {
        let mut w = Vec::new();
        let c = Config::parse(SHIPPED_HEADLESS_INI, &mut w);
        assert!(w.is_empty(), "{w:?}");
        let expected = Config {
            auto_start: true,
            exit_after_run: true,
            overlay: OverlayMode::Off,
            beep: false,
            ..Config::default()
        };
        assert_eq!(c, expected);
        for line in SHIPPED_HEADLESS_INI
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with([';', '#', '[']))
        {
            let key = line.split('=').next().unwrap().trim();
            assert!(KEYS.contains(&key), "{key}");
        }
    }

    /// Found by the audit: absolute, rooted and network paths were accepted,
    /// `disable_dof = keep` was refused, and warnings repeated what the user
    /// typed (a path, a name) into the result files.
    #[test]
    fn paths_stay_below_the_mod_folder_and_warnings_never_echo_values() {
        let mut w = Vec::new();
        let c = Config::parse(
            "route = routes\\my.flight\noutput_dir = .\\out\\sub\n",
            &mut w,
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!((c.route, c.output_dir), (PathBuf::from(r"routes\my.flight"), PathBuf::from(r".\out\sub")));
        for bad in [
            r"C:\Windows\Temp",
            r"\\nas\home\alice\x.flight",
            r"\\?\C:\x",
            r"\rooted\x",
            "/rooted/x",
            r"D:relative",
            r"..\up",
            r"routes\..\..\up",
            "",
        ] {
            let mut w = Vec::new();
            let c = Config::parse(&format!("route = {bad}\noutput_dir = {bad}\n"), &mut w);
            assert_eq!((c.route.clone(), c.output_dir.clone()), (Config::default().route, Config::default().output_dir), "{bad}");
            assert_eq!(w.len(), 2, "{bad}: {w:?}");
            for warning in &w {
                assert!(warning.contains("invalid value for `"), "{warning}");
                assert!(bad.is_empty() || !warning.contains(bad), "{warning} repeats {bad}");
            }
        }
        // Unknown keys and sections are named only when they look like plain identifiers.
        let mut w = Vec::new();
        Config::parse(
            "ruote = x\nlabel = alice smith\nC:\\Users\\alice\\x = 1\n[C:\\Users\\alice]\nx = 1\n[other_sec]\nx = 1\n",
            &mut w,
        );
        assert_eq!(
            w,
            vec![
                "ini line 1: unknown setting `ruote` (ignored)".to_owned(),
                "ini line 2: invalid value for `label` (kept the default)".to_owned(),
                "ini line 3: unknown setting a setting (ignored)".to_owned(),
                "ini line 5: unknown section an unknown section".to_owned(),
                "ini line 7: unknown section [other_sec]".to_owned(),
            ]
        );
        assert!(w.iter().all(|x| !x.contains("alice")));
        // `keep` is accepted for all three environment settings.
        let mut w = Vec::new();
        let c = Config::parse("time_of_day = keep\nweather = keep\ndisable_dof = keep\n", &mut w);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!((c.time_of_day, c.weather, c.disable_dof), (Override::Keep, Override::Keep, Override::Keep));
        // Every known key is listed, and the shipped INI uses only those.
        for line in SHIPPED_INI.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with([';', '#', '['])) {
            let key = line.split('=').next().unwrap().trim();
            assert!(KEYS.contains(&key), "{key}");
        }
    }

    #[test]
    fn the_series_folder_of_the_runner_must_be_local_and_absolute() {
        let env = |dir: &'static str, runs: &'static str| {
            move |k: &str| match k {
                "VIRAGE_SERIES_DIR" => Some(dir.to_owned()),
                "VIRAGE_SERIES_RUNS" => Some(runs.to_owned()),
                _ => None,
            }
        };
        let mut c = Config::default();
        let mut w = Vec::new();
        c.apply_env(env(r"D:\Runs\20261213-101500Z_city_60s", "5"), &mut w);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!((c.series_dir, c.series_runs), (Some(PathBuf::from(r"D:\Runs\20261213-101500Z_city_60s")), Some(5)));
        for bad in [r"\\nas\runs\x", r"\\?\UNC\nas\x", r"relative\x", r"D:x", r"D:\Runs\..\x", r"\rooted"] {
            let mut c = Config::default();
            let mut w = Vec::new();
            c.apply_env(env(bad, "0"), &mut w);
            assert_eq!(c.series_dir, None, "{bad}");
            assert_eq!(c.series_runs, None);
            assert_eq!(w.len(), 2, "{w:?}");
            assert!(w.iter().all(|x| !x.contains(bad)), "{w:?}");
        }
    }

    #[test]
    fn generated_ini_round_trips_every_setting() {
        let mut w = Vec::new();
        let mut c = Config::default();
        assert_eq!(Config::parse(&c.to_ini(), &mut w), c);
        c.hotkey_vk = 0x79;
        c.hotkey_name = "F10".into();
        c.auto_start = true;
        c.exit_after_run = true;
        c.measured_runs = 7;
        c.warmup_runs = Some(0);
        c.between_runs_pause_s = 2.5;
        c.route = PathBuf::from(r"routes\city_60s_reverse.flight");
        c.label = "legend-fac.1".into();
        c.time_of_day = Override::Set((6, 5));
        c.weather = Override::Keep;
        c.disable_dof = Override::Set(false);
        c.strict_sys_pause = true;
        c.max_streaming_pause_ms = 0.0;
        c.beep = false;
        c.preset = Preset::High1440;
        c.overlay = OverlayMode::BetweenRuns;
        assert_eq!(Config::parse(&c.to_ini(), &mut w), c);
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn overlay_mode_from_ini_and_environment() {
        let mut w = Vec::new();
        assert_eq!(Config::default().overlay, OverlayMode::On);
        for (v, m) in [("between_runs", OverlayMode::BetweenRuns), ("OFF", OverlayMode::Off), ("on", OverlayMode::On), ("false", OverlayMode::Off)] {
            assert_eq!(Config::parse(&format!("overlay = {v}\n"), &mut w).overlay, m, "{v}");
        }
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(Config::parse("overlay = sometimes\n", &mut w).overlay, OverlayMode::On);
        assert_eq!(w, vec!["ini line 1: invalid value for `overlay` (kept the default)".to_owned()]);
        let mut c = Config::default();
        let mut w = Vec::new();
        c.apply_env(|k| (k == "VIRAGE_OVERLAY").then(|| "between_runs".into()), &mut w);
        assert_eq!((c.overlay, w.len()), (OverlayMode::BetweenRuns, 0));
        c.apply_env(|k| (k == "VIRAGE_OVERLAY").then(|| "maybe".into()), &mut w);
        assert_eq!((c.overlay, w.len()), (OverlayMode::BetweenRuns, 1));
        for m in [OverlayMode::On, OverlayMode::BetweenRuns, OverlayMode::Off] {
            assert_eq!(OverlayMode::parse(m.key()), Some(m));
        }
    }

    #[test]
    fn preset_from_ini_and_environment() {
        let mut w = Vec::new();
        assert_eq!(Config::parse("preset = 1080P-Standard\n", &mut w).preset, Preset::Standard1080);
        assert_eq!(Config::parse("preset = custom\n", &mut w).preset, Preset::Custom);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(Config::parse("preset = 4k-ultra\n", &mut w).preset, Preset::Custom);
        assert_eq!(w.len(), 1, "an unknown profile is a warning, not a guess");
        let mut c = Config::default();
        let mut w = Vec::new();
        c.apply_env(|k| (k == "VIRAGE_PRESET").then(|| "1440p-high".into()), &mut w);
        assert_eq!((c.preset, w.len()), (Preset::High1440, 0));
        c.apply_env(|k| (k == "VIRAGE_PRESET").then(|| "best".into()), &mut w);
        assert_eq!((c.preset, w.len()), (Preset::High1440, 1));
    }

    #[test]
    fn runs_and_series_environment() {
        let mut w = Vec::new();
        let c = Config::parse("runs = 10\nbetween_runs_pause_s = 0\n", &mut w);
        assert_eq!((c.measured_runs, c.between_runs_pause_s), (10, 0.0), "old key name");
        let c = Config::parse("measured_runs = 4\n", &mut w);
        assert_eq!(c.measured_runs, 4);
        let bad = Config::parse("measured_runs = 0\nruns = 101\nbetween_runs_pause_s = -1\n", &mut w);
        assert_eq!((bad.measured_runs, w.len()), (1, 3));
        let mut c = Config::default();
        let mut w = Vec::new();
        c.apply_env(
            |k| match k {
                "VIRAGE_SERIES_DIR" => Some(r"D:\Runs\ab-01".into()),
                "VIRAGE_RUN_INDEX" => Some("3".into()),
                "VIRAGE_RUNS" => Some("2".into()),
                _ => None,
            },
            &mut w,
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.series_dir, Some(PathBuf::from(r"D:\Runs\ab-01")));
        assert_eq!((c.first_run_index, c.measured_runs), (3, 2));
        let mut c = Config::default();
        c.apply_env(
            |k| match k {
                "VIRAGE_SERIES_DIR" => Some(r"relative\dir".into()),
                "VIRAGE_RUN_INDEX" => Some("0".into()),
                _ => None,
            },
            &mut w,
        );
        assert_eq!((c.series_dir, w.len()), (None, 2));
    }

    #[test]
    fn prewarm_runs_and_run_plan() {
        use RunKind::{Measured, Prewarm};
        let mut w = Vec::new();
        let series = Config::parse("measured_runs = 3\n", &mut w);
        assert_eq!(series.warmup_runs_effective(), 1, "auto: a series gets one prewarm run");
        assert_eq!(series.run_plan(), vec![Prewarm, Measured(1), Measured(2), Measured(3)]);
        assert_eq!(Config::default().run_plan(), vec![Measured(1)], "auto: single run, no prewarm");
        let forced = Config::parse("warmup_runs = 1\n", &mut w);
        assert_eq!(forced.run_plan(), vec![Prewarm, Measured(1)]);
        let off = Config::parse("measured_runs = 3\nwarmup_runs = 0\n", &mut w);
        assert_eq!(off.run_plan(), vec![Measured(1), Measured(2), Measured(3)]);
        let auto = Config::parse("warmup_runs = AUTO\n", &mut w);
        assert_eq!(auto.warmup_runs, None);
        assert!(w.is_empty(), "{w:?}");
        let bad = Config::parse("warmup_runs = 2\nwarmup_runs = x\n", &mut w);
        assert_eq!((bad.warmup_runs, w.len()), (None, 2));
        // The runner's restart-after-warm-up: a prewarm-only process first ...
        let (mut c, mut w) = (Config::default(), Vec::new());
        c.apply_env(
            |k| match k {
                "VIRAGE_RUNS" => Some("0".into()),
                "VIRAGE_WARMUP_RUNS" => Some("1".into()),
                _ => None,
            },
            &mut w,
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.run_plan(), vec![Prewarm]);
        // ... then measured runs in fresh processes, without another prewarm.
        let mut c = Config::default();
        c.apply_env(
            |k| match k {
                "VIRAGE_RUNS" => Some("2".into()),
                "VIRAGE_RUN_INDEX" => Some("1".into()),
                "VIRAGE_WARMUP_RUNS" => Some("0".into()),
                _ => None,
            },
            &mut w,
        );
        assert_eq!(c.run_plan(), vec![Measured(1), Measured(2)]);
        // Nothing to fly is corrected to one measured run, with a warning.
        let (mut c, mut w) = (Config::default(), Vec::new());
        c.apply_env(|k| (k == "VIRAGE_RUNS").then(|| "0".into()), &mut w);
        assert_eq!(c.measured_runs, 1);
        assert_eq!(w, ["VIRAGE_RUNS=0 needs VIRAGE_WARMUP_RUNS=1; flying one measured run"]);
        assert_eq!((Prewarm.stem(), Prewarm.index()), ("prewarm".to_owned(), 0));
        assert_eq!((Measured(2).stem(), Measured(2).index()), ("run_02".to_owned(), 2));
    }

    #[test]
    fn missing_or_empty_ini_gives_defaults() {
        let mut w = Vec::new();
        assert_eq!(Config::parse("", &mut w), Config::default());
        assert!(w.is_empty());
    }

    #[test]
    fn values_sections_comments_and_overrides() {
        let mut w = Vec::new();
        let c = Config::parse(
            "\u{FEFF}; comment\n[BenchFlight]\nhotkey = F10\nauto_start = yes ; harness\n\
             time_of_day = 06:30\nweather = KEEP\ndisable_dof = false\nstrict_sys_pause=1\n\
             max_streaming_pause_ms = 0\nlabel = larpcity-0.9\nroute = routes\\city_60s_reverse.flight\n",
            &mut w,
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!((c.hotkey_vk, c.hotkey_name.as_str()), (0x79, "F10"));
        assert!(c.auto_start && c.strict_sys_pause);
        assert_eq!(c.time_of_day, Override::Set((6, 30)));
        assert_eq!(c.weather, Override::Keep);
        assert_eq!(c.disable_dof, Override::Set(false));
        assert_eq!(c.max_streaming_pause_ms, 0.0);
        assert_eq!(c.label, "larpcity-0.9");
        assert_eq!(c.route, PathBuf::from(r"routes\city_60s_reverse.flight"));
    }

    #[test]
    fn bad_values_keep_defaults_and_warn() {
        let mut w = Vec::new();
        let c = Config::parse(
            "hotkey = F99\nauto_start = maybe\ntime_of_day = 25:00\nweather = rain!\n\
             output_dir = ..\\..\\Windows\nlabel = a b\nnope = 1\n[other]\nx = 1\njunk line\n",
            &mut w,
        );
        assert_eq!(c, Config::default());
        assert_eq!(w.len(), 9, "{w:?}");
    }

    #[test]
    fn environment_overrides_win_and_bad_ones_warn() {
        let mut c = Config::default();
        let mut w = Vec::new();
        c.apply_env(
            |k| match k {
                "VIRAGE_AUTO" => Some("1".into()),
                "VIRAGE_EXIT" => Some("true".into()),
                "VIRAGE_LABEL" => Some("bad label!".into()),
                "VIRAGE_OUTPUT" => Some("  ".into()),
                _ => None,
            },
            &mut w,
        );
        assert!(c.auto_start && c.exit_after_run);
        assert_eq!(w.len(), 1);
        assert_eq!(c.output_dir, Config::default().output_dir);
    }

    #[test]
    fn legacy_benchflight_env_aliases_work_warn_once_and_lose_to_virage() {
        // Legacy BENCHFLIGHT_* names still apply, emitting exactly one warning
        // naming the legacy variables (and never echoing their values).
        let mut c = Config::default();
        let mut w = Vec::new();
        c.apply_env(
            |k| match k {
                "BENCHFLIGHT_SERIES_DIR" => Some(r"D:\SecretPath\runs\s1".into()),
                "BENCHFLIGHT_AUTO" => Some("1".into()),
                "BENCHFLIGHT_EXIT" => Some("1".into()),
                "BENCHFLIGHT_RUNS" => Some("3".into()),
                "BENCHFLIGHT_OVERLAY" => Some("between_runs".into()),
                "BENCHFLIGHT_LABEL" => Some("legacy-tag".into()),
                _ => None,
            },
            &mut w,
        );
        assert_eq!(c.series_dir, Some(PathBuf::from(r"D:\SecretPath\runs\s1")));
        assert!(c.auto_start && c.exit_after_run);
        assert_eq!(c.measured_runs, 3);
        assert_eq!(c.overlay, OverlayMode::BetweenRuns);
        assert_eq!(c.label, "legacy-tag");
        assert_eq!(w.len(), 1, "multiple legacy vars must emit one log line: {w:?}");
        assert!(w[0].contains("BENCHFLIGHT_SERIES_DIR"), "{w:?}");
        assert!(w[0].contains("BENCHFLIGHT_AUTO"), "{w:?}");
        assert!(w[0].contains("VIRAGE_*"), "{w:?}");
        assert!(!w[0].contains("SecretPath") && !w[0].contains("legacy-tag"), "never echo values: {w:?}");

        // VIRAGE_* takes precedence over BENCHFLIGHT_* with no legacy warning.
        let mut c = Config::default();
        let mut w = Vec::new();
        c.apply_env(
            |k| match k {
                "VIRAGE_OVERLAY" => Some("off".into()),
                "BENCHFLIGHT_OVERLAY" => Some("between_runs".into()),
                "VIRAGE_RUNS" => Some("4".into()),
                "BENCHFLIGHT_RUNS" => Some("2".into()),
                _ => None,
            },
            &mut w,
        );
        assert_eq!((c.overlay, c.measured_runs), (OverlayMode::Off, 4));
        assert!(w.is_empty(), "{w:?}");

        // An invalid VIRAGE_* is reported as VIRAGE_* and does not fall back to BENCHFLIGHT_*.
        let mut c = Config::default();
        let mut w = Vec::new();
        c.apply_env(
            |k| match k {
                "VIRAGE_OVERLAY" => Some("maybe".into()),
                "BENCHFLIGHT_OVERLAY" => Some("off".into()),
                _ => None,
            },
            &mut w,
        );
        assert_eq!(c.overlay, OverlayMode::On);
        assert_eq!(w, ["environment VIRAGE_OVERLAY ignored (invalid value)"]);

        // Blank VIRAGE_* falls through to BENCHFLIGHT_* with the legacy warning.
        let mut c = Config::default();
        let mut w = Vec::new();
        c.apply_env(
            |k| match k {
                "VIRAGE_OVERLAY" => Some("   ".into()),
                "BENCHFLIGHT_OVERLAY" => Some("off".into()),
                _ => None,
            },
            &mut w,
        );
        assert_eq!(c.overlay, OverlayMode::Off);
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("BENCHFLIGHT_OVERLAY"), "{w:?}");

        // Invalid legacy BENCHFLIGHT_* names the exact legacy variable in its warning.
        let mut c = Config::default();
        let mut w = Vec::new();
        c.apply_env(|k| (k == "BENCHFLIGHT_OVERLAY").then(|| "maybe".into()), &mut w);
        assert_eq!(c.overlay, OverlayMode::On);
        assert_eq!(w.len(), 2, "{w:?}");
        assert_eq!(w[0], "environment BENCHFLIGHT_OVERLAY ignored (invalid value)");
        assert!(w[1].contains("BENCHFLIGHT_OVERLAY"), "{w:?}");
    }

    #[test]
    fn a_label_never_starts_or_ends_with_a_dot() {
        // Windows would drop the trailing dot of the result folder's name.
        for bad in ["legend-v0.3.", ".hidden", ".", "..", "a b", "x!"] {
            let mut c = Config::default();
            assert!(!c.apply("label", bad), "{bad}");
            assert_eq!(c.label, "", "{bad}");
        }
        for good in ["legend-v0.3.0", "larpcity_0.9", "a", "", &"x".repeat(48)] {
            let mut c = Config::default();
            assert!(c.apply("label", good), "{good}");
            assert_eq!(c.label, good);
        }
        assert!(!Config::default().apply("label", &"x".repeat(49)));
    }

    #[test]
    fn hotkeys_and_override_resolution() {
        assert_eq!(parse_hotkey("f8"), Some(0x77));
        // The default is F6 (Legend binds F5 and F7 to F10 itself).
        let d = Config::default();
        assert_eq!((d.hotkey_vk, d.hotkey_name.as_str()), (0x75, "F6"));
        assert_eq!(parse_hotkey(&d.hotkey_name), Some(d.hotkey_vk));
        assert_eq!(parse_hotkey("F24"), Some(0x87));
        assert_eq!(parse_hotkey("0x7A"), Some(0x7A));
        assert_eq!(parse_hotkey("k"), Some(u16::from(b'K')));
        assert_eq!(parse_hotkey("Pause"), Some(0x13));
        assert_eq!(parse_hotkey("F0"), None);
        assert_eq!(parse_hotkey("0x0"), None);
        assert_eq!(parse_hotkey("ctrl+f8"), None);
        assert_eq!(Override::Route.resolve(Some(3)), Some(3));
        assert_eq!(Override::Keep.resolve(Some(3)), None);
        assert_eq!(Override::Set(4).resolve(None), Some(4));
        let root = Path::new(r"C:\Game\mods");
        let c = Config::default();
        assert_eq!(
            c.resolve(root, &c.route),
            PathBuf::from(r"C:\Game\mods\routes\city_60s.flight")
        );
    }

    #[test]
    fn windows_path_rules_are_host_independent() {
        // Forward-slash Windows paths and alternate data streams are handled consistently.
        assert_eq!(sane_rel_path("routes/city_60s.flight"), Some(PathBuf::from("routes/city_60s.flight")));
        assert_eq!(sane_rel_path("C:/Windows/Temp"), None);
        assert_eq!(sane_rel_path("routes/foo.flight:ads"), None);
        assert_eq!(sane_rel_path("routes/a/../../up"), None);

        assert_eq!(local_absolute_dir("D:/Runs/ab-01"), Some(PathBuf::from("D:/Runs/ab-01")));
        assert_eq!(local_absolute_dir(r"D:\"), Some(PathBuf::from(r"D:\")));
        assert_eq!(local_absolute_dir("/tmp/runs"), None);
        assert_eq!(local_absolute_dir(r"D:\Runs\C:\nested"), None);
        assert_eq!(local_absolute_dir(r"\\.\pipe\bf"), None);

        let c = Config::default();
        assert_eq!(
            c.resolve(Path::new(r"C:\Game\mods\"), Path::new(r"routes\a.flight")),
            PathBuf::from(r"C:\Game\mods\routes\a.flight")
        );
        assert_eq!(
            c.resolve(Path::new(r"C:\"), Path::new(r"routes\a.flight")),
            PathBuf::from(r"C:\routes\a.flight")
        );
        assert_eq!(
            c.resolve(Path::new(r"C:\Game\mods"), Path::new(r"D:\Runs\x")),
            PathBuf::from(r"D:\Runs\x")
        );
        assert_eq!(
            c.resolve(Path::new("/opt/mods"), Path::new("routes/a.flight")),
            Path::new("/opt/mods").join("routes/a.flight")
        );
    }
}
