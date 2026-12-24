// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent companion GUI configuration (`virage_gui.json`, with fallback
//! read of legacy `benchflight_gui.json`), port profiles, and benchmark run
//! settings.
//!
//! Configuration is stored portably next to the runner executable so nothing
//! reads OS account profiles or writes outside the runner folder.

#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};

use virage_model::config::{Config, OverlayMode, Override, parse_hotkey};
use virage_model::route::SHIPPED_ROUTES;
use virage_model::settings::Preset;
use serde_json::{Value, json};

pub const GUI_CONFIG_SCHEMA: &str = "virage.gui.config";
/// Legacy v0.1 GUI config schema accepted across 1.x (#49).
pub const LEGACY_GUI_CONFIG_SCHEMA: &str = "benchflight.gui.config";
pub const GUI_CONFIG_VERSION: u64 = 1;
pub const GUI_CONFIG_FILENAME: &str = "virage_gui.json";
/// Legacy v0.1 GUI config filename read as fallback when `virage_gui.json`
/// does not exist yet (#49).
pub const LEGACY_GUI_CONFIG_FILENAME: &str = "benchflight_gui.json";

/// How the runner launches a benchmark series across processes (ROADMAP F2 / F2b).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunMode {
    /// One game process executes the optional prewarm and all measured runs.
    #[default]
    SameSession,
    /// If prewarm is enabled, launch a prewarm-only process first, then restart
    /// the port executable so all measured runs run in a fresh process with a
    /// warm shader/asset cache.
    RestartAfterPrewarm,
    /// Optional prewarm-only process first, then one fresh port process per
    /// measured run (`VIRAGE_RUN_INDEX=1..=N`).
    FreshProcessPerRun,
}

impl RunMode {
    pub const ALL: [Self; 3] = [
        Self::SameSession,
        Self::RestartAfterPrewarm,
        Self::FreshProcessPerRun,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::SameSession => "same_session",
            Self::RestartAfterPrewarm => "restart_after_prewarm",
            Self::FreshProcessPerRun => "fresh_process_per_run",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SameSession => "Same session (one game process)",
            Self::RestartAfterPrewarm => "Restart after prewarm (warm cache, fresh process)",
            Self::FreshProcessPerRun => "Fresh process per run (isolated per run)",
        }
    }

    #[cfg(any(windows, test))]
    pub fn short_label(self) -> &'static str {
        match self {
            Self::SameSession => "Same session",
            Self::RestartAfterPrewarm => "Restart post-prewarm",
            Self::FreshProcessPerRun => "Fresh/run",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "same_session" => Some(Self::SameSession),
            "restart_after_prewarm" => Some(Self::RestartAfterPrewarm),
            "fresh_process_per_run" => Some(Self::FreshProcessPerRun),
            _ => None,
        }
    }
}

/// How the port loads `VIrage.asi` (ROADMAP A2/F3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoadMode {
    #[default]
    ModsFolder,
}

impl LoadMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::ModsFolder => "mods_folder",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "mods_folder" => Some(Self::ModsFolder),
            _ => None,
        }
    }
}

/// One port installation profile managed by the runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortProfile {
    pub name: String,
    pub port_exe: String,
    pub mods_dir: String,
    /// Optional read-only game asset folder; the installer refuses to write
    /// inside this folder or into any directory containing the title executable.
    pub game_dir: String,
    pub extra_args: String,
    pub load_mode: LoadMode,
    pub label: String,
}

impl Default for PortProfile {
    fn default() -> Self {
        Self {
            name: "Default Port".to_owned(),
            port_exe: String::new(),
            mods_dir: String::new(),
            game_dir: String::new(),
            extra_args: String::new(),
            load_mode: LoadMode::ModsFolder,
            label: String::new(),
        }
    }
}

impl PortProfile {
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "port_exe": self.port_exe,
            "mods_dir": self.mods_dir,
            "game_dir": self.game_dir,
            "extra_args": self.extra_args,
            "load_mode": self.load_mode.key(),
            "label": self.label,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let s = |k: &str, d: &str| v.get(k).and_then(Value::as_str).unwrap_or(d).to_owned();
        Self {
            name: s("name", "Default Port"),
            port_exe: s("port_exe", ""),
            mods_dir: s("mods_dir", ""),
            game_dir: s("game_dir", ""),
            extra_args: s("extra_args", ""),
            load_mode: v
                .get("load_mode")
                .and_then(Value::as_str)
                .and_then(LoadMode::parse)
                .unwrap_or_default(),
            label: s("label", ""),
        }
    }
}

/// Benchmark run configuration edited in the GUI and converted to both
/// `VIrage.ini` and `VIRAGE_*` process overrides.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSettings {
    pub route: String,
    pub preset: Preset,
    pub measured_runs: u32,
    pub prewarm_first: bool,
    pub between_runs_pause_s: f64,
    pub overlay: OverlayMode,
    pub proof_screenshots: bool,
    pub strict_sys_pause: bool,
    pub max_streaming_pause_ms: f64,
    pub auto_start_delay_s: f64,
    pub hotkey: String,
    pub label: String,
    pub run_mode: RunMode,
}

impl Default for RunSettings {
    fn default() -> Self {
        Self {
            route: format!(r"routes\{}", SHIPPED_ROUTES[0].0),
            preset: Preset::Custom,
            measured_runs: 3,
            prewarm_first: true,
            between_runs_pause_s: 5.0,
            overlay: OverlayMode::BetweenRuns,
            proof_screenshots: false,
            strict_sys_pause: false,
            max_streaming_pause_ms: 2000.0,
            auto_start_delay_s: 10.0,
            hotkey: "F6".to_owned(),
            label: String::new(),
            run_mode: RunMode::SameSession,
        }
    }
}

/// Sanitizes free-form text into a valid `VIrage.ini` / `VIRAGE_LABEL`
/// token (`[A-Za-z0-9_.-]{0,48}`, no leading/trailing `.`).
pub fn sanitize_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(48));
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let mapped = if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
            prev_dash = false;
            ch
        } else if !prev_dash {
            prev_dash = true;
            '-'
        } else {
            continue;
        };
        if out.len() >= 48 {
            break;
        }
        out.push(mapped);
    }
    out.trim_matches(['.', '-']).to_owned()
}

impl RunSettings {
    /// Converts GUI settings into a validated [`Config`] ready for `to_ini()`.
    pub fn to_config(&self) -> Config {
        let defaults = Config::default();
        let (hotkey_vk, hotkey_name) = match parse_hotkey(&self.hotkey) {
            Some(vk) => (vk, self.hotkey.trim().to_ascii_uppercase()),
            None => (defaults.hotkey_vk, defaults.hotkey_name),
        };
        let route = if self.route.trim().is_empty() {
            defaults.route
        } else {
            PathBuf::from(self.route.trim())
        };
        Config {
            hotkey_vk,
            hotkey_name,
            auto_start: false,
            auto_start_delay_s: self.auto_start_delay_s.clamp(0.0, 600.0),
            exit_after_run: false,
            route,
            output_dir: defaults.output_dir,
            label: sanitize_label(&self.label),
            time_of_day: Override::Route,
            weather: Override::Route,
            disable_dof: Override::Route,
            strict_sys_pause: self.strict_sys_pause,
            max_streaming_pause_ms: if self.max_streaming_pause_ms.is_finite() {
                self.max_streaming_pause_ms.clamp(0.0, 60_000.0)
            } else {
                defaults.max_streaming_pause_ms
            },
            beep: true,
            image_wait_s: defaults.image_wait_s,
            measured_runs: self.measured_runs.clamp(1, 100),
            warmup_runs: Some(u32::from(self.prewarm_first)),
            between_runs_pause_s: if self.between_runs_pause_s.is_finite() {
                self.between_runs_pause_s.clamp(0.0, 600.0)
            } else {
                defaults.between_runs_pause_s
            },
            preset: self.preset,
            overlay: self.overlay,
            proof_screenshots: self.proof_screenshots,
            series_dir: None,
            first_run_index: 1,
            series_runs: None,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "route": self.route,
            "preset": self.preset.key(),
            "measured_runs": self.measured_runs,
            "prewarm_first": self.prewarm_first,
            "between_runs_pause_s": self.between_runs_pause_s,
            "overlay": self.overlay.key(),
            "proof_screenshots": self.proof_screenshots,
            "strict_sys_pause": self.strict_sys_pause,
            "max_streaming_pause_ms": self.max_streaming_pause_ms,
            "auto_start_delay_s": self.auto_start_delay_s,
            "hotkey": self.hotkey,
            "label": self.label,
            "run_mode": self.run_mode.key(),
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let d = Self::default();
        let num_f64 = |k: &str, fallback: f64, lo: f64, hi: f64| {
            v.get(k)
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite())
                .map_or(fallback, |x| x.clamp(lo, hi))
        };
        Self {
            route: v.get("route").and_then(Value::as_str).map_or(d.route, str::to_owned),
            preset: v
                .get("preset")
                .and_then(Value::as_str)
                .and_then(Preset::parse)
                .unwrap_or(d.preset),
            measured_runs: v
                .get("measured_runs")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .map_or(d.measured_runs, |n| n.clamp(1, 100)),
            prewarm_first: v.get("prewarm_first").and_then(Value::as_bool).unwrap_or(d.prewarm_first),
            between_runs_pause_s: num_f64("between_runs_pause_s", d.between_runs_pause_s, 0.0, 600.0),
            overlay: v
                .get("overlay")
                .and_then(Value::as_str)
                .and_then(OverlayMode::parse)
                .unwrap_or(d.overlay),
            proof_screenshots: v
                .get("proof_screenshots")
                .and_then(Value::as_bool)
                .unwrap_or(d.proof_screenshots),
            strict_sys_pause: v
                .get("strict_sys_pause")
                .and_then(Value::as_bool)
                .unwrap_or(d.strict_sys_pause),
            max_streaming_pause_ms: num_f64("max_streaming_pause_ms", d.max_streaming_pause_ms, 0.0, 60_000.0),
            auto_start_delay_s: num_f64("auto_start_delay_s", d.auto_start_delay_s, 0.0, 600.0),
            hotkey: v.get("hotkey").and_then(Value::as_str).map_or(d.hotkey, str::to_owned),
            label: v.get("label").and_then(Value::as_str).map_or(d.label, str::to_owned),
            run_mode: v
                .get("run_mode")
                .and_then(Value::as_str)
                .and_then(RunMode::parse)
                .unwrap_or(d.run_mode),
        }
    }
}

/// Host background-load guardrails shown in the live idle panel.
#[derive(Clone, Debug, PartialEq)]
pub struct IdleLimits {
    pub max_cpu_pct: f64,
    pub max_gpu_pct: f64,
    pub max_vram_mib: Option<f64>,
    pub min_ram_mib: f64,
    pub block_launch_when_busy: bool,
}

impl Default for IdleLimits {
    fn default() -> Self {
        Self {
            max_cpu_pct: 5.0,
            max_gpu_pct: 5.0,
            max_vram_mib: None,
            min_ram_mib: 1024.0,
            block_launch_when_busy: false,
        }
    }
}

impl IdleLimits {
    pub fn to_json(&self) -> Value {
        json!({
            "max_cpu_pct": self.max_cpu_pct,
            "max_gpu_pct": self.max_gpu_pct,
            "max_vram_mib": self.max_vram_mib,
            "min_ram_mib": self.min_ram_mib,
            "block_launch_when_busy": self.block_launch_when_busy,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let d = Self::default();
        let num = |k: &str, fb: f64, lo: f64, hi: f64| {
            v.get(k)
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite())
                .map_or(fb, |x| x.clamp(lo, hi))
        };
        Self {
            max_cpu_pct: num("max_cpu_pct", d.max_cpu_pct, 0.0, 100.0),
            max_gpu_pct: num("max_gpu_pct", d.max_gpu_pct, 0.0, 100.0),
            max_vram_mib: v
                .get("max_vram_mib")
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite() && *x >= 0.0),
            min_ram_mib: num("min_ram_mib", d.min_ram_mib, 0.0, 1_048_576.0),
            block_launch_when_busy: v
                .get("block_launch_when_busy")
                .and_then(Value::as_bool)
                .unwrap_or(d.block_launch_when_busy),
        }
    }
}

/// Top-level persisted state (`virage_gui.json`).
#[derive(Clone, Debug, PartialEq)]
pub struct GuiConfig {
    pub profiles: Vec<PortProfile>,
    pub selected_profile: usize,
    pub settings: RunSettings,
    pub results_root: String,
    pub idle_limits: IdleLimits,
    pub dark_mode: bool,
    /// `false` = Simple default view (Setup -> Install -> Run -> Result);
    /// `true` = Advanced view with Profiles, Queue, A/B compare, CSV matrix & About.
    pub advanced_mode: bool,
}

impl Default for GuiConfig {
    fn default() -> Self {
        Self {
            profiles: vec![PortProfile::default()],
            selected_profile: 0,
            settings: RunSettings::default(),
            results_root: String::new(),
            idle_limits: IdleLimits::default(),
            dark_mode: true,
            advanced_mode: false,
        }
    }
}

impl GuiConfig {
    /// Portable config path next to `VIrage-App.exe` (falls back to
    /// the current working directory if `current_exe` is unavailable).
    pub fn default_path() -> PathBuf {
        let base = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join(GUI_CONFIG_FILENAME)
    }

    pub fn active_profile(&self) -> Option<&PortProfile> {
        self.profiles.get(self.selected_profile).or_else(|| self.profiles.first())
    }

    pub fn active_profile_mut(&mut self) -> &mut PortProfile {
        if self.profiles.is_empty() {
            self.profiles.push(PortProfile::default());
            self.selected_profile = 0;
        } else if self.selected_profile >= self.profiles.len() {
            self.selected_profile = 0;
        }
        &mut self.profiles[self.selected_profile]
    }

    /// Resolves the active results root: explicit `results_root` if set,
    /// otherwise `<mods_dir>\VIrage\results` when the active profile has
    /// a mods folder (`<mods_dir>\BenchFlight\results` when only that one
    /// exists: an install from before #49), otherwise `./VIrage/results`.
    pub fn effective_results_root(&self) -> PathBuf {
        self.effective_results_root_for(self.active_profile())
    }

    /// Resolves the results root for a specific `profile` (used by queued jobs
    /// so switching the active profile never redirects another queued profile's output).
    pub fn effective_results_root_for(&self, profile: Option<&PortProfile>) -> PathBuf {
        if !self.results_root.trim().is_empty() {
            return PathBuf::from(self.results_root.trim());
        }
        if let Some(p) = profile
            && !p.mods_dir.trim().is_empty()
        {
            let mods = Path::new(p.mods_dir.trim());
            let results = mods.join("VIrage").join("results");
            let legacy = mods.join("BenchFlight").join("results");
            return if !results.is_dir() && legacy.is_dir() { legacy } else { results };
        }
        PathBuf::from("VIrage").join("results")
    }

    pub fn to_json(&self) -> Value {
        json!({
            "schema": GUI_CONFIG_SCHEMA,
            "schema_version": GUI_CONFIG_VERSION,
            "profiles": self.profiles.iter().map(PortProfile::to_json).collect::<Vec<_>>(),
            "selected_profile": self.selected_profile,
            "settings": self.settings.to_json(),
            "results_root": self.results_root,
            "idle_limits": self.idle_limits.to_json(),
            "dark_mode": self.dark_mode,
            "advanced_mode": self.advanced_mode,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let mut profiles: Vec<PortProfile> = v
            .get("profiles")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(PortProfile::from_json).collect())
            .unwrap_or_default();
        if profiles.is_empty() {
            profiles.push(PortProfile::default());
        }
        let selected_profile = v
            .get("selected_profile")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|i| *i < profiles.len())
            .unwrap_or(0);
        Self {
            profiles,
            selected_profile,
            settings: v.get("settings").map_or_else(RunSettings::default, RunSettings::from_json),
            results_root: v
                .get("results_root")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            idle_limits: v
                .get("idle_limits")
                .map_or_else(IdleLimits::default, IdleLimits::from_json),
            dark_mode: v.get("dark_mode").and_then(Value::as_bool).unwrap_or(true),
            advanced_mode: v
                .get("advanced_mode")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }

    /// Loads `virage_gui.json` (falling back to sibling `benchflight_gui.json`
    /// from before #49 when `virage_gui.json` does not exist yet). Returns
    /// `(Default, None)` when neither file exists, or `(Default, Some(warning))`
    /// on malformed JSON so the GUI always opens cleanly.
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let (read_path, legacy_note) = match std::fs::read_to_string(path) {
            Ok(t) => return Self::parse_loaded(path, &t, None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let legacy = path
                    .file_name()
                    .is_some_and(|n| n == GUI_CONFIG_FILENAME)
                    .then(|| path.with_file_name(LEGACY_GUI_CONFIG_FILENAME));
                match legacy.filter(|p| p.is_file()) {
                    Some(old) => (
                        old,
                        Some(format!(
                            "loaded legacy {LEGACY_GUI_CONFIG_FILENAME}; next save writes {GUI_CONFIG_FILENAME}"
                        )),
                    ),
                    None => return (Self::default(), None),
                }
            }
            Err(e) => return (Self::default(), Some(format!("could not read {}: {e}", path.display()))),
        };
        match std::fs::read_to_string(&read_path) {
            Ok(t) => Self::parse_loaded(&read_path, &t, legacy_note),
            Err(e) => (Self::default(), Some(format!("could not read {}: {e}", read_path.display()))),
        }
    }

    fn parse_loaded(path: &Path, text: &str, extra_note: Option<String>) -> (Self, Option<String>) {
        match serde_json::from_str::<Value>(text) {
            Ok(v) => {
                let schema_note = match v.get("schema") {
                    None => None,
                    Some(Value::String(s)) if s == GUI_CONFIG_SCHEMA || s == LEGACY_GUI_CONFIG_SCHEMA => None,
                    Some(other) => Some(format!(
                        "unrecognized schema {other} in {} (expected {GUI_CONFIG_SCHEMA}; loading known fields)",
                        path.display()
                    )),
                };
                let note = match (schema_note, extra_note) {
                    (Some(a), Some(b)) => Some(format!("{a}; {b}")),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                };
                (Self::from_json(&v), note)
            }
            Err(e) => (
                Self::default(),
                Some(format!("invalid JSON in {} (using defaults): {e}", path.display())),
            ),
        }
    }

    /// Atomically writes `virage_gui.json` via a sibling `.tmp` file.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let body = serde_json::to_string_pretty(&self.to_json())
            .map_err(|e| format!("cannot encode gui config: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, format!("{body}\n"))
            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        if let Err(rename_err) = std::fs::rename(&tmp, path) {
            // Windows rename can fail if target exists across some filesystems.
            std::fs::write(path, format!("{body}\n"))
                .map_err(|e| format!("cannot write {} ({rename_err}; fallback: {e})", path.display()))?;
            let _ = std::fs::remove_file(&tmp);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bf-gui-state-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn gui_config_round_trips_on_disk_and_converts_to_valid_ini() {
        let dir = temp_path("roundtrip");
        let cfg_path = dir.join(GUI_CONFIG_FILENAME);

        let cfg = GuiConfig {
            profiles: vec![
                PortProfile {
                    name: "Legend".into(),
                    port_exe: r"D:\Ports\Legend\Legend.exe".into(),
                    mods_dir: r"D:\Ports\Legend\mods".into(),
                    game_dir: r"D:\Games\TitleReadOnly".into(),
                    extra_args: "--windowed --mods-dir mods".into(),
                    load_mode: LoadMode::ModsFolder,
                    label: "legend-dlss".into(),
                },
                PortProfile {
                    name: "Victory".into(),
                    port_exe: r"D:\Ports\Victory\Victory.exe".into(),
                    mods_dir: r"D:\Ports\Victory\mods".into(),
                    game_dir: r"D:\Games\TitleReadOnly".into(),
                    extra_args: String::new(),
                    load_mode: LoadMode::ModsFolder,
                    label: "victory-native".into(),
                },
            ],
            selected_profile: 1,
            settings: RunSettings {
                route: r"routes\night_fog_60s.flight".into(),
                preset: Preset::High1440,
                measured_runs: 5,
                prewarm_first: true,
                between_runs_pause_s: 7.5,
                overlay: OverlayMode::BetweenRuns,
                proof_screenshots: true,
                strict_sys_pause: true,
                max_streaming_pause_ms: 1500.0,
                auto_start_delay_s: 12.0,
                hotkey: "F7".into(),
                label: "rc1".into(),
                run_mode: RunMode::RestartAfterPrewarm,
            },
            results_root: r"D:\BenchResults".into(),
            idle_limits: IdleLimits {
                max_cpu_pct: 4.0,
                max_gpu_pct: 3.0,
                max_vram_mib: Some(2048.0),
                min_ram_mib: 4096.0,
                block_launch_when_busy: true,
            },
            dark_mode: false,
            advanced_mode: true,
        };

        cfg.save(&cfg_path).unwrap();
        let (loaded, warn) = GuiConfig::load(&cfg_path);
        assert!(warn.is_none(), "{warn:?}");
        assert_eq!(loaded, cfg);

        // Legacy benchflight_gui.json is read when virage_gui.json does not exist yet.
        let legacy_dir = temp_path("legacy-fallback");
        let legacy_path = legacy_dir.join(LEGACY_GUI_CONFIG_FILENAME);
        let new_path = legacy_dir.join(GUI_CONFIG_FILENAME);
        cfg.save(&legacy_path).unwrap();
        let (from_legacy, legacy_warn) = GuiConfig::load(&new_path);
        assert_eq!(from_legacy, cfg);
        assert!(
            legacy_warn
                .as_deref()
                .is_some_and(|w| w.contains(LEGACY_GUI_CONFIG_FILENAME)),
            "{legacy_warn:?}"
        );
        let _ = std::fs::remove_dir_all(&legacy_dir);

        // Generated INI must parse back with zero warnings.
        let ini_cfg = loaded.settings.to_config();
        let ini_text = ini_cfg.to_ini();
        let mut warnings = Vec::new();
        let parsed = Config::parse(&ini_text, &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}\n{ini_text}");
        assert_eq!(parsed, ini_cfg);
        assert_eq!(parsed.measured_runs, 5);
        assert_eq!(parsed.warmup_runs, Some(1));
        assert_eq!(parsed.preset, Preset::High1440);
        assert_eq!(parsed.overlay, OverlayMode::BetweenRuns);
        assert!(parsed.proof_screenshots);

        // Corrupt JSON gracefully falls back to defaults with a warning.
        std::fs::write(&cfg_path, "{broken").unwrap();
        let (fallback, warn) = GuiConfig::load(&cfg_path);
        assert!(warn.is_some());
        assert_eq!(fallback, GuiConfig::default());

        // Legacy `benchflight.gui.config` file loads cleanly and re-saves as `virage.gui.config`.
        let mut legacy = cfg.to_json();
        legacy["schema"] = json!(LEGACY_GUI_CONFIG_SCHEMA);
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();
        let (from_legacy, warn) = GuiConfig::load(&cfg_path);
        assert!(warn.is_none(), "{warn:?}");
        assert_eq!(from_legacy, cfg);
        from_legacy.save(&cfg_path).unwrap();
        let resaved: Value = serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(resaved["schema"], json!(GUI_CONFIG_SCHEMA));

        // Non-string schema value produces a clear warning instead of silently passing.
        let mut bad_schema = cfg.to_json();
        bad_schema["schema"] = json!(2);
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&bad_schema).unwrap()).unwrap();
        let (_, bad_warn) = GuiConfig::load(&cfg_path);
        assert!(bad_warn.as_deref().is_some_and(|w| w.contains("unrecognized schema 2")), "{bad_warn:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
