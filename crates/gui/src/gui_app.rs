// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Windows `egui` / `eframe` companion runner UI (ROADMAP F3 / Issue #43).
//!
//! Compiled strictly on Windows (`#[cfg(windows)]`) so Linux CI builds stay
//! headless with zero windowing or display-server dependencies. Uses zero
//! `unsafe` code, zero bundled third-party fonts, and reads no foreign process,
//! window, or account names.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use virage_model::config::{OverlayMode, local_absolute_dir};
use virage_model::report::utc_iso8601;
use virage_model::route::{FlightRoute, SHIPPED_ROUTES};
use virage_model::settings::{self, Preset};
use virage_sys::background::HostSampler;
use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, Frame, Margin, Pos2, Rect, RichText, Sense, Stroke,
    Ui, Vec2,
};

use crate::app_state::{GuiConfig, PortProfile, RunMode, RunSettings};
use crate::gui_theme::{
    Icon, Palette, Tone, apply_theme, build_app_icon, callout_frame, card_frame, console_frame,
    danger_button, empty_state, eyebrow_label, field_label, font_bold, font_mono, font_regular,
    font_semibold, hairline, help_tip, icon_button, install_system_fonts, kpi_tile, link_pill,
    meter_bar, mini_icon_button, mode_toggle, nav_pill, paint_brand_emblem, paint_icon,
    pill_badge, primary_button, progress_bar, secondary_button, section_header, status_dot,
    step_badge, well_frame,
};
use crate::installer::{
    check_target_safe, find_source_asi, install_mod, list_ini_backups, restore_latest_ini_backup,
    uninstall_mod,
};
use crate::orchestrator::{SeriesRunner, build_launch_plan};
use crate::results::{
    ComparisonPreview, ReportOutcome, SeriesRow, compare_selected_settings,
    generate_report_for_folders, inspect_series_folder, scan_results_dir, verify_folder_detail,
};
use crate::{CheckIdleArgs, IdleReading, evaluate_idle};

const URL_FLUXER: &str = "https://fluxer.fixafail.dev/";
const URL_VIRAGE_REPO: &str = "https://github.com/VIrage-bench/VIrage";
const URL_VIRAGE_ISSUES: &str = "https://github.com/VIrage-bench/VIrage/issues";
const URL_VIRAGE_DISCUSSIONS: &str = "https://github.com/VIrage-bench/VIrage/discussions";
const URL_BENCHFLIGHT_REPO: &str = "https://github.com/fixafail/BenchFlight";
const URL_FIXAFAIL: &str = "https://github.com/fixafail";
const URL_ENZO: &str = "https://github.com/enzofrnt";
const URL_SCRIPTHOOK_VI: &str = "https://hexm.net/";
const URL_GTAVI_BENCH: &str = "https://github.com/Kiloutre/GTAVI-Bench";

const ALLOWED_EXTERNAL_URLS: &[&str] = &[
    URL_FLUXER,
    URL_VIRAGE_REPO,
    URL_VIRAGE_ISSUES,
    URL_VIRAGE_DISCUSSIONS,
    URL_BENCHFLIGHT_REPO,
    URL_FIXAFAIL,
    URL_ENZO,
    URL_SCRIPTHOOK_VI,
    URL_GTAVI_BENCH,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Profiles,
    Benchmark,
    Results,
    About,
}

#[derive(Clone, Debug)]
struct RouteMeta {
    file: &'static str,
    rel_path: String,
    mode: String,
    duration_s: f64,
    speed_kmh: f64,
    weather: Option<String>,
    time_of_day: Option<(u8, u8)>,
}

fn load_shipped_route_meta() -> Vec<RouteMeta> {
    SHIPPED_ROUTES
        .iter()
        .map(|(file, text)| {
            let rel_path = format!(r"routes\{file}");
            match FlightRoute::parse(text) {
                Ok(r) => RouteMeta {
                    file,
                    rel_path,
                    mode: r.mode_name().to_owned(),
                    duration_s: r.duration_s,
                    speed_kmh: r.speed_kmh,
                    weather: r.weather,
                    time_of_day: r.time_of_day,
                },
                Err(_) => RouteMeta {
                    file,
                    rel_path,
                    mode: "route".to_owned(),
                    duration_s: 0.0,
                    speed_kmh: 0.0,
                    weather: None,
                    time_of_day: None,
                },
            }
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueueStatus {
    Pending,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl QueueStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Running => "Running",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }

    fn tone(self) -> Tone {
        match self {
            Self::Pending => Tone::Neutral,
            Self::Running => Tone::Accent,
            Self::Done => Tone::Success,
            Self::Failed => Tone::Danger,
            Self::Cancelled => Tone::Warning,
        }
    }
}

#[derive(Clone, Debug)]
struct QueueJob {
    id: u64,
    profile: PortProfile,
    settings: RunSettings,
    status: QueueStatus,
    note: String,
}

impl QueueJob {
    fn route_stem(&self) -> String {
        Path::new(self.settings.route.trim())
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&self.settings.route)
            .to_owned()
    }
}

/// Live host background-load sampler running in a dedicated 1 Hz thread.
/// Automatically pauses PDH queries while a benchmark series is running so
/// `VIrage-App.exe` never adds background sampler noise to measured runs.
struct LiveIdleMonitor {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<Result<IdleReading, String>>>>,
    join: Option<thread::JoinHandle<()>>,
}

impl LiveIdleMonitor {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let latest = Arc::new(Mutex::new(None));
        let stop_bg = Arc::clone(&stop);
        let paused_bg = Arc::clone(&paused);
        let latest_bg = Arc::clone(&latest);
        let join = thread::spawn(move || {
            let mut sampler = HostSampler::new(Vec::new(), Vec::new());
            while !stop_bg.load(Ordering::Relaxed) {
                if paused_bg.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(200));
                    continue;
                }
                for _ in 0..10 {
                    if stop_bg.load(Ordering::Relaxed) || paused_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                if stop_bg.load(Ordering::Relaxed) || paused_bg.load(Ordering::Relaxed) {
                    continue;
                }
                let reading = sampler.sample().map(IdleReading::from);
                if let Ok(mut guard) = latest_bg.lock() {
                    *guard = Some(reading);
                }
            }
        });
        Self {
            stop,
            paused,
            latest,
            join: Some(join),
        }
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    fn clear_latest(&self) {
        if let Ok(mut guard) = self.latest.lock() {
            *guard = None;
        }
    }

    fn latest(&self) -> Option<Result<IdleReading, String>> {
        self.latest.lock().ok().and_then(|g| g.clone())
    }
}

impl Drop for LiveIdleMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

type PendingResult<T> = Arc<Mutex<Option<T>>>;
type VerifyOutcome = (String, Result<(String, bool), String>);
type AddFolderOutcome = (PathBuf, Option<SeriesRow>);

#[derive(Clone, Debug)]
struct MatrixRow {
    label: &'static str,
    cells: Vec<String>,
    delta_text: String,
    delta_tone: Tone,
}

#[derive(Clone, Debug)]
struct CachedCsvMatrix {
    headers: Vec<String>,
    has_ab: bool,
    rows: Vec<MatrixRow>,
}

#[derive(Clone, Debug, PartialEq)]
struct PlanCacheKey {
    profile: Option<PortProfile>,
    settings: RunSettings,
    results_root: String,
}

struct CompanionApp {
    config_path: PathBuf,
    config: GuiConfig,
    applied_dark_mode: Option<bool>,
    window_fitted_to_screen: bool,
    tab: Tab,
    route_meta: Vec<RouteMeta>,
    source_asi_path: String,
    cached_source_asi_exists: bool,
    licenses_path: Option<PathBuf>,
    status_line: String,
    status_is_error: bool,
    install_log: Vec<String>,
    runner: Option<SeriesRunner>,
    runner_was_active: bool,
    // Sequential unattended benchmark queue
    queue: Vec<QueueJob>,
    next_queue_id: u64,
    active_queue_job_id: Option<u64>,
    queue_running: bool,
    queue_waiting_idle: bool,
    // Live host telemetry
    idle_monitor: LiveIdleMonitor,
    // Results & A/B compare
    results: Vec<SeriesRow>,
    show_csv_matrix: bool,
    external_folder_input: String,
    verify_detail_title: String,
    verify_detail_text: String,
    verify_detail_ok: Option<bool>,
    last_report_path: Option<PathBuf>,
    dirty: bool,
    // Cached Tab 1 filesystem checks (invalidated only on path edit / install / uninstall).
    cached_target_key: (String, String),
    cached_target_safety: Result<(), String>,
    cached_backups: Vec<PathBuf>,
    cached_target_asi_installed: bool,
    cached_target_dirty: bool,
    // Cached Tab 2 Launch Plan preview (zero per-frame filesystem stat / plan rebuild).
    cached_plan_key: Option<PlanCacheKey>,
    cached_plan_steps: Result<Vec<String>, String>,
    // Cached Tab 3 A/B comparison preview & CSV matrix (invalidated on selection / scan change).
    cached_comparison: Option<ComparisonPreview>,
    cached_csv_matrix: Option<CachedCsvMatrix>,
    comparison_dirty: bool,
    // Non-blocking background tasks so heavy I/O never stalls the UI thread.
    pending_scan: Option<PendingResult<(PathBuf, Vec<SeriesRow>)>>,
    pending_add: Option<PendingResult<AddFolderOutcome>>,
    pending_report: Option<PendingResult<Result<ReportOutcome, String>>>,
    pending_verify: Option<PendingResult<VerifyOutcome>>,
    // Close confirmation modal when a benchmark series or queue is running.
    confirm_close_modal: bool,
    allow_close_while_running: bool,
}

impl CompanionApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Result<Self, String> {
        let sys_root = system_root_dir();
        install_system_fonts(&cc.egui_ctx, &sys_root)?;
        let config_path = GuiConfig::default_path();
        let (config, load_warn) = GuiConfig::load(&config_path);
        apply_theme(&cc.egui_ctx, config.dark_mode);

        let runner_dir = config_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let source_asi_path = find_source_asi(runner_dir)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cached_source_asi_exists =
            !source_asi_path.is_empty() && Path::new(&source_asi_path).is_file();

        let licenses_candidate = runner_dir.join("THIRD_PARTY_LICENSES.txt");
        let licenses_path = licenses_candidate.is_file().then_some(licenses_candidate);

        let (status_line, status_is_error) = match load_warn {
            Some(w) => {
                let is_err = !w.starts_with("loaded legacy ");
                (w, is_err)
            }
            None => (
                format!(
                    "Ready · {} ({} profile{})",
                    config_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(crate::app_state::GUI_CONFIG_FILENAME),
                    config.profiles.len(),
                    if config.profiles.len() == 1 { "" } else { "s" },
                ),
                false,
            ),
        };

        let applied_dark = config.dark_mode;
        let mut app = Self {
            config_path,
            config,
            applied_dark_mode: Some(applied_dark),
            window_fitted_to_screen: false,
            tab: Tab::Benchmark,
            route_meta: load_shipped_route_meta(),
            source_asi_path,
            cached_source_asi_exists,
            licenses_path,
            status_line,
            status_is_error,
            install_log: Vec::new(),
            runner: None,
            runner_was_active: false,
            queue: Vec::new(),
            next_queue_id: 1,
            active_queue_job_id: None,
            queue_running: false,
            queue_waiting_idle: false,
            idle_monitor: LiveIdleMonitor::start(),
            results: Vec::new(),
            show_csv_matrix: true,
            external_folder_input: String::new(),
            verify_detail_title: String::new(),
            verify_detail_text: String::new(),
            verify_detail_ok: None,
            last_report_path: None,
            dirty: false,
            cached_target_key: (String::new(), String::new()),
            cached_target_safety: Err("mods folder path is empty".to_owned()),
            cached_backups: Vec::new(),
            cached_target_asi_installed: false,
            cached_target_dirty: true,
            cached_plan_key: None,
            cached_plan_steps: Err("no profile selected".to_owned()),
            cached_comparison: None,
            cached_csv_matrix: None,
            comparison_dirty: false,
            pending_scan: None,
            pending_add: None,
            pending_report: None,
            pending_verify: None,
            confirm_close_modal: false,
            allow_close_while_running: false,
        };
        app.start_results_scan();
        Ok(app)
    }

    fn set_ok(&mut self, msg: impl Into<String>) {
        self.status_line = msg.into();
        self.status_is_error = false;
    }

    fn set_err(&mut self, msg: impl Into<String>) {
        self.status_line = msg.into();
        self.status_is_error = true;
    }

    fn open_link(&mut self, url: &str) {
        if let Err(e) = open_external_https(url) {
            self.set_err(e);
        }
    }

    fn save_config(&mut self) {
        match self.config.save(&self.config_path) {
            Ok(()) => {
                self.dirty = false;
                self.set_ok(format!(
                    "Configuration saved to {}",
                    self.config_path.display()
                ));
            }
            Err(e) => self.set_err(format!("Save failed: {e}")),
        }
    }

    fn start_results_scan(&mut self) {
        if self.pending_scan.is_some() {
            return;
        }
        let root = self.config.effective_results_root();
        let slot: PendingResult<(PathBuf, Vec<SeriesRow>)> = Arc::new(Mutex::new(None));
        let slot_bg = Arc::clone(&slot);
        let root_bg = root.clone();
        thread::spawn(move || {
            let rows = scan_results_dir(&root_bg);
            if let Ok(mut guard) = slot_bg.lock() {
                *guard = Some((root_bg, rows));
            }
        });
        self.pending_scan = Some(slot);
    }

    fn poll_background_tasks(&mut self) {
        let scan_ready = self
            .pending_scan
            .as_ref()
            .and_then(|slot| slot.lock().ok()?.take());
        if let Some((root, mut rows)) = scan_ready {
            self.pending_scan = None;
            let prev_selected: Vec<PathBuf> = self
                .results
                .iter()
                .filter(|r| r.selected)
                .map(|r| r.dir.clone())
                .collect();
            for row in &mut rows {
                if prev_selected.contains(&row.dir) {
                    row.selected = true;
                }
            }
            let count = rows.len();
            self.results = rows;
            self.comparison_dirty = true;
            self.set_ok(format!(
                "Scanned {}: {count} series folder{}",
                root.display(),
                if count == 1 { "" } else { "s" }
            ));
        }

        let report_ready = self
            .pending_report
            .as_ref()
            .and_then(|slot| slot.lock().ok()?.take());
        if let Some(outcome) = report_ready {
            self.pending_report = None;
            match outcome {
                Ok(outcome) => {
                    self.last_report_path = Some(outcome.out_path.clone());
                    let msg = format!(
                        "Report ready: {} ({}/{} verified, {} series issue(s))",
                        outcome.out_path.display(),
                        outcome.passed,
                        outcome.total,
                        outcome.problems
                    );
                    if let Err(e) = open_file_default(&outcome.out_path) {
                        self.set_err(format!("{msg}; could not open browser: {e}"));
                    } else {
                        self.set_ok(msg);
                    }
                }
                Err(e) => self.set_err(e),
            }
        }

        let verify_ready = self
            .pending_verify
            .as_ref()
            .and_then(|slot| slot.lock().ok()?.take());
        if let Some((title, res)) = verify_ready {
            self.pending_verify = None;
            match res {
                Ok((text, ok)) => {
                    self.verify_detail_title = title.clone();
                    self.verify_detail_text = text;
                    self.verify_detail_ok = Some(ok);
                    if ok {
                        self.set_ok(format!("Verification PASSED: {title}"));
                    } else {
                        self.set_err(format!("Verification FAILED: {title}"));
                    }
                }
                Err(e) => self.set_err(e),
            }
        }

        let add_ready = self
            .pending_add
            .as_ref()
            .and_then(|slot| slot.lock().ok()?.take());
        if let Some((path, maybe_row)) = add_ready {
            self.pending_add = None;
            if let Some(mut row) = maybe_row {
                row.selected = true;
                if let Some(existing) = self.results.iter_mut().find(|r| r.dir == row.dir) {
                    *existing = row;
                } else {
                    self.results.insert(0, row);
                }
                self.comparison_dirty = true;
                self.external_folder_input.clear();
                self.set_ok(format!("Added {}", path.display()));
            } else {
                self.set_err(format!("No run documents found in {}", path.display()));
            }
        }
    }

    fn refresh_target_cache_if_needed(&mut self, mods_str: &str, game_str: &str) {
        let key = (mods_str.trim().to_owned(), game_str.trim().to_owned());
        if !self.cached_target_dirty && self.cached_target_key == key {
            return;
        }
        let mods_path = PathBuf::from(&key.0);
        let game_opt = (!key.1.is_empty()).then(|| PathBuf::from(&key.1));
        self.cached_target_safety = check_target_safe(&mods_path, game_opt.as_deref());
        self.cached_backups = if mods_path.is_dir() {
            list_ini_backups(&mods_path)
        } else {
            Vec::new()
        };
        self.cached_target_asi_installed =
            mods_path.is_dir() && mods_path.join(crate::installer::ASI_NAME).is_file();
        self.cached_target_key = key;
        self.cached_target_dirty = false;
    }

    fn install_active_profile(&mut self, mods_path: &Path, game_opt: Option<&Path>) {
        let src = PathBuf::from(self.source_asi_path.trim());
        let ini_cfg = self.config.settings.to_config();
        let tag = Self::timestamp_slug();
        match install_mod(&src, mods_path, game_opt, &ini_cfg, &tag) {
            Ok(rep) => {
                let bak_note = rep.backup_path.as_ref().map_or_else(
                    || "no new backup needed".to_owned(),
                    |b| format!("backed up prior INI to {}", b.display()),
                );
                let moved = if rep.removed_legacy.is_empty() {
                    String::new()
                } else {
                    format!(
                        ", moved over the old install: removed {}",
                        rep.removed_legacy
                            .iter()
                            .filter_map(|p| p.file_name())
                            .map(|n| n.to_string_lossy())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                let line = format!(
                    "Installed {} ({} routes, sha256 {}..., {bak_note}{moved})",
                    rep.asi_path.display(),
                    rep.routes_written,
                    &rep.asi_sha256[..12]
                );
                self.install_log.push(line.clone());
                self.set_ok(line);
            }
            Err(e) => {
                self.install_log.push(format!("INSTALL ERROR: {e}"));
                self.set_err(e);
            }
        }
        self.cached_target_dirty = true;
    }

    fn uninstall_active_profile(&mut self, mods_path: &Path, game_opt: Option<&Path>) {
        match uninstall_mod(mods_path, game_opt, true) {
            Ok(rep) => {
                let msg = format!(
                    "Uninstalled: asi_removed={}, routes_removed={}, routes_preserved={}, ini_restored={}, ini_removed={}, ini_preserved={}",
                    rep.removed_asi,
                    rep.removed_routes,
                    rep.preserved_modified_routes,
                    rep.restored_backup.is_some(),
                    rep.removed_ini,
                    rep.preserved_modified_ini
                );
                self.install_log.push(msg.clone());
                self.set_ok(msg);
            }
            Err(e) => {
                self.install_log.push(format!("UNINSTALL ERROR: {e}"));
                self.set_err(e);
            }
        }
        self.cached_target_dirty = true;
    }

    fn start_report_for_dirs(&mut self, dirs: Vec<PathBuf>) {
        if dirs.is_empty() || self.pending_report.is_some() {
            return;
        }
        let out = if dirs.len() == 1 {
            dirs[0].join("report.html")
        } else {
            self.config
                .effective_results_root()
                .join(format!("ab_report_{}.html", Self::timestamp_slug()))
        };
        match verified_local_path(&out) {
            Ok(safe_out) => {
                let slot: PendingResult<Result<ReportOutcome, String>> =
                    Arc::new(Mutex::new(None));
                let slot_bg = Arc::clone(&slot);
                thread::spawn(move || {
                    let res = generate_report_for_folders(&dirs, &safe_out);
                    if let Ok(mut guard) = slot_bg.lock() {
                        *guard = Some(res);
                    }
                });
                self.pending_report = Some(slot);
                self.set_ok("Building report.html in background...");
            }
            Err(e) => self.set_err(e),
        }
    }

    fn start_single_benchmark_series(&mut self, host_is_busy: bool, idle_waiting: bool) {
        if self.config.idle_limits.block_launch_when_busy && host_is_busy {
            if idle_waiting {
                self.set_err("Launch blocked: waiting for initial host idle counter sample");
            } else {
                self.set_err("Launch blocked: host background load exceeds idle thresholds");
            }
        } else if let Some(profile) = self.config.active_profile().cloned() {
            let settings = self.config.settings.clone();
            if let Err(e) = self.launch_job(&profile, &settings, None) {
                self.set_err(e);
            }
        }
    }

    fn cancel_active_run_or_queue(&mut self, is_running: bool) {
        if self.queue_waiting_idle && !is_running {
            self.queue_waiting_idle = false;
            self.queue_running = false;
            self.set_err("Queue stopped (cancelled while waiting for host idle)");
        } else {
            if let Some(r) = &self.runner {
                r.request_cancel();
            } else {
                self.queue_running = false;
            }
            self.set_err("Cancellation requested...");
        }
    }

    fn timestamp_slug() -> String {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        utc_iso8601(secs).replace(':', "-")
    }

    fn sanitize_slug(raw: &str) -> String {
        let s: String = raw
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let trimmed = s.trim_matches('_');
        if trimmed.is_empty() {
            "run".to_owned()
        } else {
            trimmed.chars().take(32).collect()
        }
    }

    /// Builds a purely lexical preview output path for launch-plan validation
    /// (zero filesystem `exists()` probes so it is safe to cache without disk I/O).
    fn lexical_preview_dir_for(&self, profile: &PortProfile) -> Result<PathBuf, String> {
        let root = self.config.effective_results_root_for(Some(profile));
        let abs_root = std::path::absolute(&root)
            .map_err(|e| format!("cannot resolve results folder {}: {e}", root.display()))?;
        Ok(abs_root.join("__preview__"))
    }

    fn refresh_plan_cache_if_needed(&mut self) {
        let key = PlanCacheKey {
            profile: self.config.active_profile().cloned(),
            settings: self.config.settings.clone(),
            results_root: self.config.results_root.clone(),
        };
        if self.cached_plan_key.as_ref() == Some(&key) {
            return;
        }
        self.cached_plan_steps = match &key.profile {
            Some(profile) => self
                .lexical_preview_dir_for(profile)
                .and_then(|dir| build_launch_plan(profile, &key.settings, &dir))
                .map(|steps| steps.into_iter().map(|s| s.label).collect()),
            None => Err("no active profile selected".to_owned()),
        };
        self.cached_plan_key = Some(key);
    }

    fn make_series_dir_for(
        &self,
        profile: &PortProfile,
        settings: &RunSettings,
    ) -> Result<PathBuf, String> {
        let root = self.config.effective_results_root_for(Some(profile));
        let abs_root = std::path::absolute(&root)
            .map_err(|e| format!("cannot resolve results folder {}: {e}", root.display()))?;
        let profile_slug = Self::sanitize_slug(&profile.name);
        let route_stem = Path::new(settings.route.trim())
            .file_stem()
            .and_then(|s| s.to_str())
            .map_or_else(|| "route".to_owned(), Self::sanitize_slug);
        let base_slug = format!("{}_{}_{}", Self::timestamp_slug(), profile_slug, route_stem);
        let first = abs_root.join(&base_slug);
        if !first.exists() {
            return Ok(first);
        }
        for n in 2..=999u32 {
            let candidate = abs_root.join(format!("{base_slug}-{n}"));
            if !candidate.exists() {
                return Ok(candidate);
            }
        }
        Err(format!(
            "cannot pick a unique series folder name under {}",
            abs_root.display()
        ))
    }

    fn idle_args(&self) -> CheckIdleArgs {
        CheckIdleArgs {
            max_cpu_pct: self.config.idle_limits.max_cpu_pct,
            max_gpu_pct: self.config.idle_limits.max_gpu_pct,
            max_vram_mib: self.config.idle_limits.max_vram_mib,
            min_ram_mib: self.config.idle_limits.min_ram_mib,
            ..CheckIdleArgs::default()
        }
    }

    fn enqueue_current(&mut self) {
        let Some(profile) = self.config.active_profile().cloned() else {
            self.set_err("No active profile selected");
            return;
        };
        let settings = self.config.settings.clone();
        // Validate eagerly against a lexical preview path (no disk I/O).
        let preview_dir = match self.lexical_preview_dir_for(&profile) {
            Ok(d) => d,
            Err(e) => {
                self.set_err(format!("Cannot queue job: {e}"));
                return;
            }
        };
        if let Err(e) = build_launch_plan(&profile, &settings, &preview_dir) {
            self.set_err(format!("Cannot queue job: {e}"));
            return;
        }
        let id = self.next_queue_id;
        self.next_queue_id += 1;
        let job = QueueJob {
            id,
            profile,
            settings,
            status: QueueStatus::Pending,
            note: String::new(),
        };
        let summary = format!(
            "Queued #{id}: {} · {} ({}x)",
            job.profile.name,
            job.route_stem(),
            job.settings.measured_runs
        );
        self.queue.push(job);
        self.set_ok(summary);
    }

    fn launch_job(
        &mut self,
        profile: &PortProfile,
        settings: &RunSettings,
        job_id: Option<u64>,
    ) -> Result<(), String> {
        let dir = self.make_series_dir_for(profile, settings)?;
        let steps = build_launch_plan(profile, settings, &dir)?;
        let count = steps.len();
        let pause = settings.between_runs_pause_s;
        self.idle_monitor.set_paused(true);
        self.runner = Some(SeriesRunner::start(steps, dir.clone(), pause));
        self.runner_was_active = true;
        self.active_queue_job_id = job_id;
        if let Some(qid) = job_id
            && let Some(job) = self.queue.iter_mut().find(|j| j.id == qid)
        {
            job.status = QueueStatus::Running;
            job.note = format!(
                "-> {}",
                dir.file_name().and_then(|n| n.to_str()).unwrap_or("series")
            );
        }
        self.set_ok(format!(
            "Running {} ({count}-step series -> {})",
            profile.name,
            dir.display()
        ));
        Ok(())
    }

    fn start_next_queued_job(&mut self) {
        let mut last_err: Option<String> = None;
        loop {
            let next = self
                .queue
                .iter()
                .find(|j| j.status == QueueStatus::Pending)
                .map(|j| (j.id, j.profile.clone(), j.settings.clone()));
            let Some((id, profile, settings)) = next else {
                self.queue_running = false;
                self.queue_waiting_idle = false;
                self.active_queue_job_id = None;
                let done = self
                    .queue
                    .iter()
                    .filter(|j| j.status == QueueStatus::Done)
                    .count();
                let failed = self
                    .queue
                    .iter()
                    .filter(|j| j.status == QueueStatus::Failed)
                    .count();
                if failed > 0 {
                    let detail = last_err.map(|e| format!(" ({e})")).unwrap_or_default();
                    self.set_err(format!(
                        "Queue finished: {done} done, {failed} failed{detail}"
                    ));
                } else {
                    self.set_ok(format!("Queue completed: {done} done, 0 failed"));
                }
                return;
            };
            match self.launch_job(&profile, &settings, Some(id)) {
                Ok(()) => return,
                Err(e) => {
                    if let Some(job) = self.queue.iter_mut().find(|j| j.id == id) {
                        job.status = QueueStatus::Failed;
                        job.note = e.clone();
                    }
                    last_err = Some(format!("job #{id}: {e}"));
                }
            }
        }
    }

    fn handle_runner_completion(&mut self) {
        let snap = self.runner.as_ref().map(SeriesRunner::snapshot);
        let was_cancelled = snap.as_ref().is_some_and(|s| s.cancelled);
        let finished_ok = snap.as_ref().and_then(|s| s.finished_ok).unwrap_or(false);

        if let Some(qid) = self.active_queue_job_id.take()
            && let Some(job) = self.queue.iter_mut().find(|j| j.id == qid)
        {
            if was_cancelled {
                job.status = QueueStatus::Cancelled;
                job.note = "Cancelled by user".to_owned();
            } else if finished_ok {
                job.status = QueueStatus::Done;
                job.note = "Completed OK".to_owned();
            } else {
                job.status = QueueStatus::Failed;
                job.note = "Finished with errors".to_owned();
            }
        }

        self.start_results_scan();

        if self.queue_running {
            if was_cancelled {
                self.queue_running = false;
                self.queue_waiting_idle = false;
                self.set_err("Queue stopped (cancelled by user)");
            } else if self.config.idle_limits.block_launch_when_busy
                && self.queue.iter().any(|j| j.status == QueueStatus::Pending)
            {
                // Re-verify host idle before starting the next queued job.
                self.idle_monitor.clear_latest();
                self.idle_monitor.set_paused(false);
                self.queue_waiting_idle = true;
                self.set_ok("Waiting for host to settle idle before starting next queued job...");
            } else {
                self.start_next_queued_job();
            }
        }
    }

    fn ui_header(&mut self, ctx: &egui::Context, ui: &mut Ui, p: &Palette) {
        let avail_w = ui.available_width();
        let compact = avail_w < 1380.0;
        let two_row = self.config.advanced_mode && avail_w < 1240.0;
        let mut clicked_url: Option<&'static str> = None;
        let mut open_about = false;

        let render_brand = |ui: &mut Ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                paint_brand_emblem(ui, 30.0, p);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.label(RichText::new("VI").font(font_bold(17.5)).color(p.accent));
                    ui.label(
                        RichText::new("rage")
                            .font(font_bold(17.5))
                            .color(p.text_primary),
                    );
                });
                pill_badge(
                    ui,
                    p,
                    concat!("v", env!("CARGO_PKG_VERSION")),
                    Tone::Neutral,
                    false,
                );
            });
        };

        let render_nav = |tab: &mut Tab, ui: &mut Ui| {
            Frame::new()
                .fill(p.bg_canvas)
                .stroke(Stroke::new(1.0_f32, p.border_subtle))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(3))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        let lbl_profiles = if compact {
                            "Profiles"
                        } else {
                            "Profiles & Install"
                        };
                        let lbl_bench = if compact {
                            "Benchmark"
                        } else {
                            "Benchmark & Run"
                        };
                        let lbl_results = if compact { "Results" } else { "Results & A/B" };
                        let lbl_about = if compact { "About" } else { "About & Credits" };

                        if nav_pill(ui, p, Icon::Sliders, lbl_profiles, *tab == Tab::Profiles)
                            .clicked()
                        {
                            *tab = Tab::Profiles;
                        }
                        if nav_pill(ui, p, Icon::Gauge, lbl_bench, *tab == Tab::Benchmark).clicked()
                        {
                            *tab = Tab::Benchmark;
                        }
                        if nav_pill(ui, p, Icon::Chart, lbl_results, *tab == Tab::Results).clicked()
                        {
                            *tab = Tab::Results;
                        }
                        if nav_pill(ui, p, Icon::Info, lbl_about, *tab == Tab::About).clicked() {
                            *tab = Tab::About;
                        }
                    });
                });
        };

        let mut want_save = false;
        let mut toggle_theme = false;
        let mut mode_changed = false;

        let render_right_utils = |dirty: bool,
                                  dark_mode: bool,
                                  advanced_mode: bool,
                                  clicked_url: &mut Option<&'static str>,
                                  want_save: &mut bool,
                                  toggle_theme: &mut bool,
                                  open_about: &mut bool,
                                  ui: &mut Ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 7.0;

                let theme_icon = if dark_mode { Icon::Sun } else { Icon::Moon };
                let theme_tip = if dark_mode {
                    "Switch to Light Theme"
                } else {
                    "Switch to Dark Theme"
                };
                if icon_button(ui, p, theme_icon, theme_tip) {
                    *toggle_theme = true;
                }

                if !advanced_mode && icon_button(ui, p, Icon::Info, "About & Credits") {
                    *open_about = true;
                }

                if dirty {
                    if primary_button(ui, p, "Save *", Some(Icon::Save), true, false, 32.0) {
                        *want_save = true;
                    }
                } else if secondary_button(ui, p, "Saved", Some(Icon::Check), true, 32.0) {
                    *want_save = true;
                }

                if link_pill(
                    ui,
                    p,
                    "GitHub",
                    Icon::Repo,
                    Tone::Accent,
                    "Open VIrage × BenchFlight repository on GitHub",
                ) {
                    *clicked_url = Some(URL_VIRAGE_REPO);
                }

                if link_pill(
                    ui,
                    p,
                    "Fluxer",
                    Icon::Community,
                    Tone::Purple,
                    "Open FiXaFAiL Support & Community on Fluxer",
                ) {
                    *clicked_url = Some(URL_FLUXER);
                }
            });
        };

        if two_row {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    render_brand(ui);
                    mode_changed |= mode_toggle(ui, p, &mut self.config.advanced_mode);
                    render_right_utils(
                        self.dirty,
                        self.config.dark_mode,
                        self.config.advanced_mode,
                        &mut clicked_url,
                        &mut want_save,
                        &mut toggle_theme,
                        &mut open_about,
                        ui,
                    );
                });
                if self.config.advanced_mode {
                    ui.horizontal(|ui| {
                        render_nav(&mut self.tab, ui);
                    });
                }
            });
        } else {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                render_brand(ui);
                mode_changed |= mode_toggle(ui, p, &mut self.config.advanced_mode);
                if self.config.advanced_mode {
                    ui.add_space(if compact { 2.0 } else { 6.0 });
                    render_nav(&mut self.tab, ui);
                }
                render_right_utils(
                    self.dirty,
                    self.config.dark_mode,
                    self.config.advanced_mode,
                    &mut clicked_url,
                    &mut want_save,
                    &mut toggle_theme,
                    &mut open_about,
                    ui,
                );
            });
        }

        if open_about {
            self.config.advanced_mode = true;
            self.tab = Tab::About;
            self.dirty = true;
        }
        if mode_changed {
            self.dirty = true;
        }
        if toggle_theme {
            self.config.dark_mode = !self.config.dark_mode;
            apply_theme(ctx, self.config.dark_mode);
            self.applied_dark_mode = Some(self.config.dark_mode);
            self.dirty = true;
        }
        if want_save {
            self.save_config();
        }
        if let Some(url) = clicked_url {
            self.open_link(url);
        }
    }

    /// Guided 4-step default experience (`Simple` mode): lets a player go from
    /// fresh port setup to a verified `report.html` on one calm, focused page.
    fn ui_simple_view(&mut self, ui: &mut Ui, p: &Palette) {
        let is_running = self.runner.as_ref().is_some_and(SeriesRunner::is_running);
        let queue_busy = self.queue_running || self.queue_waiting_idle;

        // Evaluate current host idle readiness from the background 1 Hz sampler.
        let idle_args = self.idle_args();
        let latest_idle = self.idle_monitor.latest();
        let (idle_waiting, host_is_busy, host_badge_label, host_badge_tone) = if is_running {
            (false, false, "Benchmark Running", Tone::Accent)
        } else {
            match &latest_idle {
                Some(Ok(sample)) => {
                    let (ok, _) = evaluate_idle(sample, &idle_args);
                    if ok {
                        (false, false, "Host Ready", Tone::Success)
                    } else {
                        (false, true, "Host Busy", Tone::Warning)
                    }
                }
                Some(Err(_)) => (false, false, "Host Telemetry N/A", Tone::Neutral),
                None => (true, true, "Sampling Host...", Tone::Neutral),
            }
        };

        // Refresh cached plan & target safety only when inputs changed.
        self.refresh_plan_cache_if_needed();
        let (mods_snapshot, game_snapshot, exe_filled) = self
            .config
            .active_profile()
            .map(|pr| {
                (
                    pr.mods_dir.clone(),
                    pr.game_dir.clone(),
                    !pr.port_exe.trim().is_empty(),
                )
            })
            .unwrap_or_default();
        self.refresh_target_cache_if_needed(&mods_snapshot, &game_snapshot);

        let setup_ready = exe_filled && self.cached_target_safety.is_ok();
        let asi_installed = self.cached_target_asi_installed;
        let plan_ready = self.cached_plan_steps.is_ok();
        let has_result = !self.results.is_empty();

        // Compact intro header row
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(10.0, 4.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(
                    RichText::new("Quick Benchmark")
                        .font(font_bold(18.0))
                        .color(p.text_primary),
                );
                ui.label(
                    RichText::new(
                        "Set your port paths, install the mod, launch a verified series, and inspect the result.",
                    )
                    .font(font_regular(12.5))
                    .color(p.text_secondary),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                help_tip(
                    ui,
                    p,
                    "Host Idle Check",
                    "VIrage monitors background CPU/GPU load before launching so heavy updates or renders do not skew your FPS numbers. You can tune thresholds in Advanced mode.",
                );
                pill_badge(ui, p, host_badge_label, host_badge_tone, is_running);
            });
        });

        ui.add_space(12.0);

        let mut profile_changed = false;
        let mut settings_changed = false;
        let mut switch_to_advanced_tab: Option<Tab> = None;

        // STEP 1 · Setup
        card_frame(p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                step_badge(ui, p, 1, !setup_ready);
                ui.label(
                    RichText::new("Setup Port")
                        .font(font_semibold(14.5))
                        .color(p.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if setup_ready {
                        pill_badge(ui, p, "Ready", Tone::Success, false);
                    } else {
                        pill_badge(ui, p, "Paths Needed", Tone::Warning, false);
                    }
                });
            });
            ui.add_space(10.0);

            if self.config.profiles.len() > 1 {
                let active_name = self
                    .config
                    .active_profile()
                    .map_or_else(|| "(none)".to_owned(), |pr| pr.name.clone());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    field_label(ui, p, "Profile");
                    egui::ComboBox::from_id_salt("simple_profile_select")
                        .selected_text(&active_name)
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for idx in 0..self.config.profiles.len() {
                                let label = self.config.profiles[idx].name.clone();
                                if ui
                                    .selectable_value(
                                        &mut self.config.selected_profile,
                                        idx,
                                        label,
                                    )
                                    .changed()
                                {
                                    profile_changed = true;
                                }
                            }
                        });
                });
                ui.add_space(8.0);
            }

            let avail_w = ui.available_width();
            let prof = self.config.active_profile_mut();

            if avail_w >= 620.0 {
                let half = ((avail_w - 14.0) * 0.5).max(200.0);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    ui.allocate_ui_with_layout(
                        Vec2::new(half, 0.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            field_label(ui, p, "Port Executable (.exe)");
                            if ui
                                .add_sized(
                                    [half, 30.0],
                                    egui::TextEdit::singleline(&mut prof.port_exe)
                                        .hint_text(r"D:\Ports\Victory\Victory.exe")
                                        .font(font_mono(12.2)),
                                )
                                .changed()
                            {
                                profile_changed = true;
                            }
                        },
                    );
                    ui.allocate_ui_with_layout(
                        Vec2::new(half, 0.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            field_label(ui, p, "Port Mods Folder");
                            if ui
                                .add_sized(
                                    [half, 30.0],
                                    egui::TextEdit::singleline(&mut prof.mods_dir)
                                        .hint_text(r"D:\Ports\Victory\mods")
                                        .font(font_mono(12.2)),
                                )
                                .changed()
                            {
                                profile_changed = true;
                            }
                        },
                    );
                });
            } else {
                field_label(ui, p, "Port Executable (.exe)");
                if ui
                    .add_sized(
                        [avail_w, 30.0],
                        egui::TextEdit::singleline(&mut prof.port_exe)
                            .hint_text(r"D:\Ports\Victory\Victory.exe")
                            .font(font_mono(12.2)),
                    )
                    .changed()
                {
                    profile_changed = true;
                }
                ui.add_space(6.0);
                field_label(ui, p, "Port Mods Folder");
                if ui
                    .add_sized(
                        [avail_w, 30.0],
                        egui::TextEdit::singleline(&mut prof.mods_dir)
                            .hint_text(r"D:\Ports\Victory\mods")
                            .font(font_mono(12.2)),
                    )
                    .changed()
                {
                    profile_changed = true;
                }
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                field_label(ui, p, "Read-Only Game Folder (Optional Guard)");
                help_tip(
                    ui,
                    p,
                    "Read-Only Game Folder Guard",
                    "Set your original game directory here to ensure VIrage never writes or deletes any file inside it. All mod files stay isolated in your port's mods folder.",
                );
            });
            if ui
                .add_sized(
                    [avail_w, 28.0],
                    egui::TextEdit::singleline(&mut prof.game_dir)
                        .hint_text(r"Optional: protected game install directory (never written to)")
                        .font(font_mono(12.0)),
                )
                .changed()
            {
                profile_changed = true;
            }

            if let Err(why) = &self.cached_target_safety {
                ui.add_space(8.0);
                callout_frame(p, Tone::Warning).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                        paint_icon(ui.painter(), ir, Icon::Alert, p.amber);
                        ui.label(
                            RichText::new(format!("Mods folder check: {why}"))
                                .font(font_regular(12.0))
                                .color(p.amber),
                        );
                    });
                });
            }
        });

        ui.add_space(12.0);

        // STEP 2 · Install
        let mods_path = PathBuf::from(mods_snapshot.trim());
        let game_opt =
            (!game_snapshot.trim().is_empty()).then(|| PathBuf::from(game_snapshot.trim()));
        let can_install = self.cached_target_safety.is_ok();
        let mut do_install = false;
        let mut do_uninstall = false;

        card_frame(p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                step_badge(ui, p, 2, setup_ready && !asi_installed);
                ui.label(
                    RichText::new("Install Mod")
                        .font(font_semibold(14.5))
                        .color(p.text_primary),
                );
                help_tip(
                    ui,
                    p,
                    "Non-Destructive Mod Install",
                    "Copies VIrage.asi, shipped routes, and VIrage.ini into your port's mods folder while backing up any pre-existing INI first. Older BenchFlight.asi / BenchFlight.ini installs are migrated automatically. Uninstall restores your backup and preserves results.",
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if asi_installed {
                        pill_badge(ui, p, "Installed", Tone::Success, false);
                    } else if self.cached_source_asi_exists {
                        pill_badge(ui, p, "Not Installed", Tone::Neutral, false);
                    } else {
                        pill_badge(ui, p, "ASI Not Found", Tone::Warning, false);
                    }
                });
            });
            ui.add_space(8.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                let install_lbl = if asi_installed {
                    "Update Mod & Routes"
                } else {
                    "Install Mod & Routes"
                };
                if !asi_installed {
                    if primary_button(
                        ui,
                        p,
                        install_lbl,
                        Some(Icon::Check),
                        can_install && self.cached_source_asi_exists,
                        false,
                        34.0,
                    ) {
                        do_install = true;
                    }
                } else if secondary_button(
                    ui,
                    p,
                    install_lbl,
                    Some(Icon::Refresh),
                    can_install && self.cached_source_asi_exists,
                    34.0,
                ) {
                    do_install = true;
                }

                if danger_button(
                    ui,
                    p,
                    "Uninstall",
                    Some(Icon::Trash),
                    can_install && asi_installed,
                    false,
                    34.0,
                ) {
                    do_uninstall = true;
                }

                if !self.cached_source_asi_exists {
                    ui.label(
                        RichText::new(
                            "Place VIrage.asi next to VIrage-App.exe or configure its path in Advanced -> Profiles.",
                        )
                        .font(font_regular(11.8))
                        .color(p.text_dim),
                    );
                } else if let Some(last_line) = self.install_log.last() {
                    let col = if last_line.contains("ERROR") {
                        p.rose
                    } else {
                        p.text_dim
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(last_line).font(font_mono(11.5)).color(col),
                        )
                        .truncate(),
                    )
                    .on_hover_text(last_line);
                }
            });
        });

        ui.add_space(12.0);

        // STEP 3 · Run Benchmark
        let mut do_run = false;
        let mut do_cancel = false;

        card_frame(p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                step_badge(ui, p, 3, setup_ready && asi_installed && !is_running);
                ui.label(
                    RichText::new("Run Benchmark")
                        .font(font_semibold(14.5))
                        .color(p.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Ok(steps) = &self.cached_plan_steps {
                        pill_badge(
                            ui,
                            p,
                            &format!(
                                "{} step{}",
                                steps.len(),
                                if steps.len() == 1 { "" } else { "s" }
                            ),
                            Tone::Neutral,
                            false,
                        );
                    }
                });
            });
            ui.add_space(10.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(14.0, 8.0);

                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    field_label(ui, p, "Route");
                    egui::ComboBox::from_id_salt("simple_route_select")
                        .selected_text(&self.config.settings.route)
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for meta in &self.route_meta {
                                let desc = format!(
                                    "{}  ({}, {:.0}s)",
                                    meta.file, meta.mode, meta.duration_s
                                );
                                if ui
                                    .selectable_value(
                                        &mut self.config.settings.route,
                                        meta.rel_path.clone(),
                                        desc,
                                    )
                                    .changed()
                                {
                                    settings_changed = true;
                                }
                            }
                        });
                });

                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        field_label(ui, p, "Settings Preset");
                        help_tip(
                            ui,
                            p,
                            "Settings Seal Preset",
                            "VIrage never modifies your in-game graphics settings. Selecting a preset only tells the verifier which reference settings to check for the comparability seal.",
                        );
                    });
                    egui::ComboBox::from_id_salt("simple_preset_select")
                        .selected_text(self.config.settings.preset.key())
                        .width(165.0)
                        .show_ui(ui, |ui| {
                            for pr in Preset::ALL {
                                if ui
                                    .selectable_value(
                                        &mut self.config.settings.preset,
                                        pr,
                                        pr.key(),
                                    )
                                    .changed()
                                {
                                    settings_changed = true;
                                }
                            }
                        });
                });

                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    field_label(ui, p, "Measured Runs");
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        settings_changed |= ui
                            .add(
                                egui::DragValue::new(&mut self.config.settings.measured_runs)
                                    .range(1..=100),
                            )
                            .changed();
                        settings_changed |= ui
                            .checkbox(&mut self.config.settings.prewarm_first, "Prewarm first")
                            .changed();
                        help_tip(
                            ui,
                            p,
                            "Why Prewarm First?",
                            "Flies the route once before timing starts so shaders and streaming caches warm up. Prewarm is stored separately and never enters your measured FPS averages.",
                        );
                    });
                });
            });

            if let Some(meta) = self
                .route_meta
                .iter()
                .find(|m| m.rel_path == self.config.settings.route)
            {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    pill_badge(ui, p, &meta.mode, Tone::Accent, false);
                    if meta.duration_s > 0.0 {
                        pill_badge(
                            ui,
                            p,
                            &format!("{:.0}s", meta.duration_s),
                            Tone::Neutral,
                            false,
                        );
                    }
                    if meta.speed_kmh > 0.0 {
                        pill_badge(
                            ui,
                            p,
                            &format!("{:.0} km/h", meta.speed_kmh),
                            Tone::Neutral,
                            false,
                        );
                    }
                    if let Some(w) = &meta.weather {
                        pill_badge(ui, p, w, Tone::Purple, false);
                    }
                    if let Some((hh, mm)) = meta.time_of_day {
                        pill_badge(
                            ui,
                            p,
                            &format!("{hh:02}:{mm:02}"),
                            Tone::Neutral,
                            false,
                        );
                    }
                });
            }

            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                if primary_button(
                    ui,
                    p,
                    "Run Benchmark",
                    Some(Icon::Play),
                    !is_running && !queue_busy && plan_ready,
                    false,
                    40.0,
                ) {
                    do_run = true;
                }
                if (is_running || queue_busy)
                    && danger_button(ui, p, "Stop", Some(Icon::Stop), true, true, 40.0)
                {
                    do_cancel = true;
                }
                if let Err(why) = &self.cached_plan_steps {
                    ui.label(
                        RichText::new(why)
                            .font(font_regular(12.0))
                            .color(p.amber),
                    );
                }
            });

            // Live run progress inline while executing or right after finishing
            if let Some(r) = &self.runner {
                let snap = r.snapshot();
                ui.add_space(10.0);
                let (state_lbl, state_tone, bar_col) = if snap.running {
                    ("RUNNING", Tone::Accent, p.accent)
                } else if snap.cancelled {
                    ("CANCELLED", Tone::Warning, p.amber)
                } else if snap.finished_ok == Some(true) {
                    ("FINISHED OK", Tone::Success, p.emerald)
                } else {
                    ("ERROR", Tone::Danger, p.rose)
                };
                ui.horizontal(|ui| {
                    pill_badge(ui, p, state_lbl, state_tone, snap.running);
                    ui.label(
                        RichText::new(format!(
                            "Step {} of {}",
                            snap.current_step, snap.total_steps
                        ))
                        .font(font_semibold(12.2))
                        .color(p.text_primary),
                    );
                    if let Some(last) = snap.log.last() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(last)
                                    .font(font_mono(11.5))
                                    .color(p.text_dim),
                            )
                            .truncate(),
                        )
                        .on_hover_text(last);
                    }
                });
                ui.add_space(5.0);
                let frac = if snap.total_steps > 0 {
                    (snap.current_step as f32) / (snap.total_steps as f32)
                } else {
                    0.0
                };
                progress_bar(ui, p, frac, bar_col);
            }
        });

        ui.add_space(12.0);

        // STEP 4 · Latest Result
        let latest_row = self.results.first().cloned();
        let report_busy = self.pending_report.is_some();
        let scan_busy = self.pending_scan.is_some();
        let mut do_open_report: Option<PathBuf> = None;
        let mut do_open_folder: Option<PathBuf> = None;
        let mut do_scan = false;

        card_frame(p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                step_badge(ui, p, 4, has_result);
                ui.label(
                    RichText::new("Latest Result")
                        .font(font_semibold(14.5))
                        .color(p.text_primary),
                );
                help_tip(
                    ui,
                    p,
                    "Understanding Your Numbers",
                    "Avg FPS measures overall speed. 1% Low is the average of the slowest 1% of frames (stutter indicator). P99 Frame Time is the 99th-percentile frame duration in milliseconds (lower is smoother).",
                );
                if let Some(row) = &latest_row {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (verdict_txt, verdict_tone) = if row.all_passed {
                            (
                                format!("PASS {}/{}", row.verified_runs, row.total_runs),
                                Tone::Success,
                            )
                        } else {
                            (
                                format!("FAIL {}/{}", row.verified_runs, row.total_runs),
                                Tone::Danger,
                            )
                        };
                        pill_badge(ui, p, &verdict_txt, verdict_tone, false);
                        if !row.route.is_empty() {
                            pill_badge(ui, p, &row.route, Tone::Neutral, false);
                        }
                    });
                }
            });
            ui.add_space(10.0);

            if let Some(row) = &latest_row {
                ui.label(
                    RichText::new(&row.name)
                        .font(font_mono(12.0))
                        .color(p.text_secondary),
                );
                ui.add_space(8.0);

                let avg_str = row
                    .avg_fps
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1} FPS"));
                let low1_str = row
                    .low_1pct_fps
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1} FPS"));
                let p99_str = row
                    .p99_ms
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.2} ms"));
                let seal_str = if row.seal.is_empty() {
                    "—".to_owned()
                } else {
                    row.seal.clone()
                };
                let runs_sub = format!("{} valid / {} measured", row.valid_runs, row.measured_runs);

                let avail_w = ui.available_width();
                let gap = 10.0;
                let render_tile = |ui: &mut Ui, idx: usize, w: f32| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(w, 0.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| match idx {
                            0 => kpi_tile(ui, p, "Avg FPS", &avg_str, &runs_sub, p.accent, None),
                            1 => kpi_tile(
                                ui,
                                p,
                                "1% Low",
                                &low1_str,
                                "Slowest 1% frames",
                                p.emerald,
                                None,
                            ),
                            2 => kpi_tile(
                                ui,
                                p,
                                "P99 Frame Time",
                                &p99_str,
                                "Lower is smoother",
                                p.amber,
                                None,
                            ),
                            _ => {
                                let ups_sub = format!("Upscaler DLLs: {}", row.upscalers);
                                kpi_tile(
                                    ui,
                                    p,
                                    "Settings Seal",
                                    &seal_str,
                                    &ups_sub,
                                    p.purple,
                                    None,
                                );
                            }
                        },
                    );
                };

                if avail_w >= 680.0 {
                    let col_w = ((avail_w - gap * 3.0) * 0.25).max(140.0);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for idx in 0..4 {
                            render_tile(ui, idx, col_w);
                        }
                    });
                } else {
                    let col_w = ((avail_w - gap) * 0.5).max(150.0);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        render_tile(ui, 0, col_w);
                        render_tile(ui, 1, col_w);
                    });
                    ui.add_space(gap);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        render_tile(ui, 2, col_w);
                        render_tile(ui, 3, col_w);
                    });
                }

                ui.add_space(12.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                    if primary_button(
                        ui,
                        p,
                        if report_busy {
                            "Building report.html..."
                        } else {
                            "Open report.html"
                        },
                        Some(Icon::Report),
                        !report_busy,
                        false,
                        34.0,
                    ) {
                        do_open_report = Some(row.dir.clone());
                    }
                    if secondary_button(ui, p, "Open Folder", Some(Icon::Folder), true, 34.0) {
                        do_open_folder = Some(row.dir.clone());
                    }
                    if secondary_button(
                        ui,
                        p,
                        if scan_busy { "Scanning..." } else { "Refresh" },
                        Some(Icon::Refresh),
                        !scan_busy,
                        34.0,
                    ) {
                        do_scan = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if secondary_button(
                            ui,
                            p,
                            "Compare A/B, Queue & CSV ->",
                            Some(Icon::Chart),
                            true,
                            34.0,
                        ) {
                            switch_to_advanced_tab = Some(Tab::Results);
                        }
                    });
                });
            } else {
                empty_state(
                    ui,
                    p,
                    Icon::Chart,
                    "No benchmark results yet",
                    "Complete Steps 1–3 above, or click Scan Results to inspect existing folders.",
                );
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                    if secondary_button(
                        ui,
                        p,
                        if scan_busy {
                            "Scanning..."
                        } else {
                            "Scan Results"
                        },
                        Some(Icon::Refresh),
                        !scan_busy,
                        32.0,
                    ) {
                        do_scan = true;
                    }
                    if secondary_button(
                        ui,
                        p,
                        "Open Advanced Workspace ->",
                        Some(Icon::Sliders),
                        true,
                        32.0,
                    ) {
                        switch_to_advanced_tab = Some(Tab::Benchmark);
                    }
                });
            }
        });

        // Apply deferred actions cleanly outside layout closures.
        if profile_changed {
            self.dirty = true;
            self.cached_target_dirty = true;
            self.cached_plan_key = None;
        }
        if settings_changed {
            self.dirty = true;
            self.cached_plan_key = None;
        }
        if do_install {
            self.install_active_profile(&mods_path, game_opt.as_deref());
        }
        if do_uninstall {
            self.uninstall_active_profile(&mods_path, game_opt.as_deref());
        }
        if do_run {
            self.start_single_benchmark_series(host_is_busy, idle_waiting);
        }
        if do_cancel {
            self.cancel_active_run_or_queue(is_running);
        }
        if let Some(dir) = do_open_report {
            self.start_report_for_dirs(vec![dir]);
        }
        if let Some(dir) = do_open_folder
            && let Err(e) = open_in_explorer(&dir)
        {
            self.set_err(e);
        }
        if do_scan {
            self.set_ok("Scanning results folder in background...");
            self.start_results_scan();
        }
        if let Some(target_tab) = switch_to_advanced_tab {
            self.config.advanced_mode = true;
            self.tab = target_tab;
            self.dirty = true;
        }
    }

    fn ui_profiles_tab(&mut self, ui: &mut Ui, p: &Palette) {
        two_col_responsive(
            ui,
            self,
            0.36,
            880.0,
            |this, ui| this.ui_profiles_left(ui, p),
            |this, ui| this.ui_profiles_right(ui, p),
        );
    }

    fn ui_profiles_left(&mut self, ui: &mut Ui, p: &Palette) {
        let mut changed = false;
        // Card 1: Port Profiles List
        card_frame(p).show(ui, |ui| {
            section_header(
                ui,
                p,
                "Port Profiles",
                Some("Manage executables & isolated mods folders"),
                |ui| {
                    pill_badge(
                        ui,
                        p,
                        &format!("{}", self.config.profiles.len()),
                        Tone::Neutral,
                        false,
                    );
                },
            );

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if primary_button(ui, p, "New Profile", Some(Icon::Plus), true, false, 30.0) {
                    let n = self.config.profiles.len() + 1;
                    self.config.profiles.push(PortProfile {
                        name: format!("Port {n}"),
                        ..PortProfile::default()
                    });
                    self.config.selected_profile = self.config.profiles.len() - 1;
                    changed = true;
                }
                if secondary_button(ui, p, "Duplicate", None, true, 30.0)
                    && let Some(cur) = self.config.active_profile().cloned()
                {
                    let mut copy = cur;
                    copy.name = format!("{} (copy)", copy.name);
                    self.config.profiles.push(copy);
                    self.config.selected_profile = self.config.profiles.len() - 1;
                    changed = true;
                }
                let can_del = self.config.profiles.len() > 1;
                if danger_button(ui, p, "Delete", Some(Icon::Trash), can_del, false, 30.0) {
                    self.config.profiles.remove(self.config.selected_profile);
                    if self.config.selected_profile >= self.config.profiles.len() {
                        self.config.selected_profile = self.config.profiles.len().saturating_sub(1);
                    }
                    changed = true;
                }
            });

            ui.add_space(8.0);

            let viewport_h = (ui.ctx().content_rect().height() - 120.0).max(320.0);
            let list_h = (viewport_h * 0.40).clamp(180.0, 360.0);
            egui::ScrollArea::vertical()
                .id_salt("profiles_list")
                .max_height(list_h)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    for idx in 0..self.config.profiles.len() {
                        let selected = idx == self.config.selected_profile;
                        let prof = &self.config.profiles[idx];
                        let ready =
                            !prof.port_exe.trim().is_empty() && !prof.mods_dir.trim().is_empty();
                        let exe_hint = Path::new(prof.port_exe.trim())
                            .file_name()
                            .and_then(|s| s.to_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("No executable set");

                        let bg = if selected {
                            p.accent_soft
                        } else {
                            p.bg_surface_alt
                        };
                        let border = if selected {
                            p.accent_border
                        } else {
                            p.border_subtle
                        };

                        let resp = Frame::new()
                            .fill(bg)
                            .stroke(Stroke::new(1.0_f32, border))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(Margin::symmetric(12, 9))
                            .show(ui, |ui| {
                                let card_w = ui.available_width();
                                ui.set_min_width(card_w);
                                let text_max_w = (card_w - 86.0).max(80.0);
                                ui.horizontal(|ui| {
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(text_max_w, 0.0),
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.y = 2.0;
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&prof.name)
                                                        .font(font_semibold(13.5))
                                                        .color(p.text_primary),
                                                )
                                                .truncate(),
                                            );
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(exe_hint)
                                                        .font(font_mono(11.5))
                                                        .color(p.text_secondary),
                                                )
                                                .truncate(),
                                            );
                                        },
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            pill_badge(
                                                ui,
                                                p,
                                                if ready { "Ready" } else { "Setup" },
                                                if ready { Tone::Success } else { Tone::Warning },
                                                true,
                                            );
                                        },
                                    );
                                });
                            })
                            .response;

                        if selected {
                            let r = resp.rect;
                            let bar = Rect::from_min_max(
                                Pos2::new(r.left() + 1.0, r.top() + 8.0),
                                Pos2::new(r.left() + 4.0, r.bottom() - 8.0),
                            );
                            ui.painter()
                                .rect_filled(bar, CornerRadius::same(2), p.accent);
                        }

                        let click = ui.interact(
                            resp.rect,
                            ui.make_persistent_id(("profile_card", idx)),
                            Sense::click(),
                        );
                        if click.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if click.clicked() {
                            self.config.selected_profile = idx;
                            changed = true;
                        }
                    }
                });
        });

        ui.add_space(12.0);

        // Card 2: Mod Source Binary
        card_frame(p).show(ui, |ui| {
            section_header(
                ui,
                p,
                "Packaged Mod Source",
                Some("Auto-detected VIrage.asi beside this runner"),
                |ui| {
                    pill_badge(
                        ui,
                        p,
                        if self.cached_source_asi_exists {
                            "Detected"
                        } else {
                            "Missing"
                        },
                        if self.cached_source_asi_exists {
                            Tone::Success
                        } else {
                            Tone::Warning
                        },
                        true,
                    );
                },
            );
            if ui
                .add(
                    egui::TextEdit::singleline(&mut self.source_asi_path)
                        .hint_text(r"Path to packaged VIrage.asi")
                        .desired_width(f32::INFINITY),
                )
                .changed()
            {
                let trimmed = self.source_asi_path.trim();
                self.cached_source_asi_exists = !trimmed.is_empty() && Path::new(trimmed).is_file();
            }
        });
        if changed {
            self.dirty = true;
        }
    }

    fn ui_profiles_right(&mut self, ui: &mut Ui, p: &Palette) {
        let mut changed = false;
        // Right Column Card 1: Selected Profile Form
        let (mods_dir_snapshot, game_dir_snapshot) = card_frame(p)
                    .show(ui, |ui| {
                        section_header(
                            ui,
                            p,
                            "Selected Profile Configuration",
                            Some("Portable per-port paths; zero modifications to game folders"),
                            |_| {},
                        );

                        let prof = self.config.active_profile_mut();
                        let field_w = ui.available_width();

                        let form_field = |ui: &mut Ui,
                                          label: &str,
                                          hint: &str,
                                          val: &mut String,
                                          mono: bool|
                         -> bool {
                            field_label(ui, p, label);
                            let mut te = egui::TextEdit::singleline(val)
                                .hint_text(hint)
                                .desired_width(f32::INFINITY);
                            if mono {
                                te = te.font(font_mono(12.5));
                            }
                            let c = ui.add_sized([field_w, 30.0], te).changed();
                            ui.add_space(6.0);
                            c
                        };

                        changed |= form_field(ui, "Profile Name", "e.g. Victory Build #42", &mut prof.name, false);
                        changed |= form_field(
                            ui,
                            "Port Executable",
                            r"D:\Ports\Victory\Victory.exe",
                            &mut prof.port_exe,
                            true,
                        );
                        changed |= form_field(
                            ui,
                            "Port Mods Folder",
                            r"D:\Ports\Victory\mods",
                            &mut prof.mods_dir,
                            true,
                        );
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            field_label(ui, p, "Read-Only Game Folder (Safety Guard)");
                            help_tip(
                                ui,
                                p,
                                "Read-Only Game Folder Guard",
                                "Optional safety guardrail: set your actual game directory here so VIrage strictly refuses to ever write or delete any file inside it. All mod files stay isolated inside the port's mods folder.",
                            );
                        });
                        if ui
                            .add_sized(
                                [field_w, 30.0],
                                egui::TextEdit::singleline(&mut prof.game_dir)
                                    .hint_text(r"Optional: protected game install directory (never written to)")
                                    .font(font_mono(12.5)),
                            )
                            .changed()
                        {
                            changed = true;
                        }
                        ui.add_space(6.0);

                        // Put Extra Launch Args + Default Label side-by-side when wide enough
                        if field_w >= 520.0 {
                            let half = ((field_w - 12.0) * 0.5).max(160.0);
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;
                                ui.allocate_ui_with_layout(
                                    Vec2::new(half, 0.0),
                                    egui::Layout::top_down(egui::Align::LEFT),
                                    |ui| {
                                        field_label(ui, p, "Extra Launch Arguments");
                                        if ui
                                            .add_sized(
                                                [half, 30.0],
                                                egui::TextEdit::singleline(&mut prof.extra_args)
                                                    .hint_text("Optional flags (quotes supported)")
                                                    .font(font_mono(12.5)),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    Vec2::new(half, 0.0),
                                    egui::Layout::top_down(egui::Align::LEFT),
                                    |ui| {
                                        field_label(ui, p, "Default Run Label");
                                        if ui
                                            .add_sized(
                                                [half, 30.0],
                                                egui::TextEdit::singleline(&mut prof.label)
                                                    .hint_text("e.g. victory-dx12")
                                                    .font(font_mono(12.5)),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    },
                                );
                            });
                        } else {
                            changed |= form_field(
                                ui,
                                "Extra Launch Arguments",
                                "Optional flags (quotes supported)",
                                &mut prof.extra_args,
                                true,
                            );
                            changed |= form_field(
                                ui,
                                "Default Run Label",
                                "e.g. victory-dx12",
                                &mut prof.label,
                                true,
                            );
                        }

                        (prof.mods_dir.clone(), prof.game_dir.clone())
                    })
                    .inner;

        ui.add_space(12.0);

        // Right Column Card 2: Non-Destructive Mod Deployment
        self.refresh_target_cache_if_needed(&mods_dir_snapshot, &game_dir_snapshot);
        let mods_path = PathBuf::from(mods_dir_snapshot.trim());
        let game_opt =
            (!game_dir_snapshot.trim().is_empty()).then(|| PathBuf::from(game_dir_snapshot.trim()));
        let backup_count = self.cached_backups.len();

        card_frame(p).show(ui, |ui| {
                    section_header(
                        ui,
                        p,
                        "Non-Destructive Mod Deployment",
                        Some("Atomic writes with automatic original VIrage.ini backup"),
                        |ui| {
                            help_tip(
                                ui,
                                p,
                                "Safe Install & Uninstall",
                                "Installing copies VIrage.asi, all shipped routes, and VIrage.ini into the mods folder while backing up any pre-existing INI first. Older BenchFlight.asi / BenchFlight.ini installs are moved over automatically. Uninstall cleanly restores your backup and always preserves benchmark results.",
                            );
                            pill_badge(
                                ui,
                                p,
                                &format!(
                                    "{backup_count} INI backup{}",
                                    if backup_count == 1 { "" } else { "s" }
                                ),
                                if backup_count > 0 {
                                    Tone::Accent
                                } else {
                                    Tone::Neutral
                                },
                                false,
                            );
                        },
                    );

                    // Safety Guard Banner
                    let (safety_tone, safety_icon, safety_text) = match &self.cached_target_safety {
                        Ok(()) => (
                            Tone::Success,
                            Icon::ShieldCheck,
                            "Target safety check passed — outside read-only game directory".to_owned(),
                        ),
                        Err(why) => (
                            Tone::Danger,
                            Icon::Alert,
                            format!("Target safety check blocked: {why}"),
                        ),
                    };
                    let (sfg, _, _) = safety_tone.colors(p);
                    callout_frame(p, safety_tone).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                            paint_icon(ui.painter(), ir, safety_icon, sfg);
                            ui.label(
                                RichText::new(safety_text)
                                    .font(font_semibold(12.5))
                                    .color(sfg),
                            );
                        });
                    });

                    ui.add_space(10.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                        let can_install = self.cached_target_safety.is_ok();
                        if primary_button(
                            ui,
                            p,
                            "Install / Update Mod + Routes + INI",
                            Some(Icon::Check),
                            can_install,
                            false,
                            34.0,
                        ) {
                            self.install_active_profile(&mods_path, game_opt.as_deref());
                        }

                        if secondary_button(
                            ui,
                            p,
                            "Restore INI Backup",
                            Some(Icon::Refresh),
                            backup_count > 0,
                            34.0,
                        ) {
                            match restore_latest_ini_backup(&mods_path, game_opt.as_deref()) {
                                Ok(restored) => {
                                    let msg =
                                        format!("Restored VIrage.ini from {}", restored.display());
                                    self.install_log.push(msg.clone());
                                    self.set_ok(msg);
                                }
                                Err(e) => {
                                    self.install_log.push(format!("RESTORE ERROR: {e}"));
                                    self.set_err(e);
                                }
                            }
                            self.cached_target_dirty = true;
                        }

                        if danger_button(
                            ui,
                            p,
                            "Uninstall Mod",
                            Some(Icon::Trash),
                            can_install,
                            false,
                            34.0,
                        ) {
                            self.uninstall_active_profile(&mods_path, game_opt.as_deref());
                        }
                    });

                    if !self.install_log.is_empty() {
                        ui.add_space(10.0);
                        eyebrow_label(ui, p, "Deployment Activity Log");
                        ui.add_space(3.0);
                        console_frame(p).show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("install_log")
                                .max_height(140.0)
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    for line in &self.install_log {
                                        let col = if line.contains("ERROR") {
                                            p.rose
                                        } else {
                                            p.text_secondary
                                        };
                                        ui.label(RichText::new(line).font(font_mono(11.5)).color(col));
                                    }
                                });
                        });
                    }
                });
        if changed {
            self.dirty = true;
        }
    }

    fn ui_benchmark_tab(&mut self, ui: &mut Ui, p: &Palette) {
        let is_running = self.runner.as_ref().is_some_and(SeriesRunner::is_running);
        two_col_responsive(
            ui,
            self,
            0.53,
            900.0,
            |this, ui| this.ui_benchmark_left(ui, p),
            |this, ui| this.ui_benchmark_right(ui, p, is_running),
        );
    }

    fn ui_benchmark_left(&mut self, ui: &mut Ui, p: &Palette) {
        let mut changed = false;
        let mut jump_to_profiles = false;
        // LEFT CARD 1: Series Configuration
        card_frame(p).show(ui, |ui| {
                    section_header(
                        ui,
                        p,
                        "Series Configuration",
                        Some("Target profile, benchmark route, and repeatability controls"),
                        |ui| {
                            if secondary_button(ui, p, "Edit Profile", Some(Icon::Sliders), true, 26.0)
                            {
                                jump_to_profiles = true;
                            }
                        },
                    );

                    let active_name = self
                        .config
                        .active_profile()
                        .map_or_else(|| "(none)".to_owned(), |pr| pr.name.clone());
                    let inner_w = ui.available_width();
                    let combo_w = (inner_w - 165.0).clamp(180.0, 440.0);

                    egui::Grid::new("bench_settings_grid")
                        .num_columns(2)
                        .spacing([14.0, 10.0])
                        .min_col_width(135.0)
                        .show(ui, |ui| {
                            field_label(ui, p, "Active Profile");
                            egui::ComboBox::from_id_salt("bench_profile_select")
                                .selected_text(&active_name)
                                .width(combo_w)
                                .show_ui(ui, |ui| {
                                    for idx in 0..self.config.profiles.len() {
                                        let label = self.config.profiles[idx].name.clone();
                                        if ui
                                            .selectable_value(
                                                &mut self.config.selected_profile,
                                                idx,
                                                label,
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    }
                                });
                            ui.end_row();

                            field_label(ui, p, "Benchmark Route");
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 5.0;
                                egui::ComboBox::from_id_salt("route_select")
                                    .selected_text(&self.config.settings.route)
                                    .width(combo_w)
                                    .show_ui(ui, |ui| {
                                        for meta in &self.route_meta {
                                            let desc = format!(
                                                "{}  ({}, {:.0}s)",
                                                meta.file, meta.mode, meta.duration_s
                                            );
                                            if ui
                                                .selectable_value(
                                                    &mut self.config.settings.route,
                                                    meta.rel_path.clone(),
                                                    desc,
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                        }
                                    });

                                // Crisp route metadata chips
                                if let Some(meta) = self
                                    .route_meta
                                    .iter()
                                    .find(|m| m.rel_path == self.config.settings.route)
                                {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        pill_badge(ui, p, &meta.mode, Tone::Accent, false);
                                        if meta.duration_s > 0.0 {
                                            pill_badge(
                                                ui,
                                                p,
                                                &format!("{:.0}s", meta.duration_s),
                                                Tone::Neutral,
                                                false,
                                            );
                                        }
                                        if meta.speed_kmh > 0.0 {
                                            pill_badge(
                                                ui,
                                                p,
                                                &format!("{:.0} km/h", meta.speed_kmh),
                                                Tone::Neutral,
                                                false,
                                            );
                                        }
                                        if let Some(w) = &meta.weather {
                                            pill_badge(ui, p, w, Tone::Purple, false);
                                        }
                                        if let Some((hh, mm)) = meta.time_of_day {
                                            pill_badge(
                                                ui,
                                                p,
                                                &format!("{hh:02}:{mm:02}"),
                                                Tone::Neutral,
                                                false,
                                            );
                                        }
                                    });
                                }
                            });
                            ui.end_row();

                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                field_label(ui, p, "Settings Seal Preset");
                                help_tip(
                                    ui,
                                    p,
                                    "Settings Seal Preset",
                                    "VIrage never changes your in-game graphics settings. Selecting a preset only tells the verifier which reference settings to check against when stamping the comparability seal.",
                                );
                            });
                            egui::ComboBox::from_id_salt("preset_select")
                                .selected_text(self.config.settings.preset.key())
                                .width(combo_w.min(240.0))
                                .show_ui(ui, |ui| {
                                    for pr in Preset::ALL {
                                        if ui
                                            .selectable_value(
                                                &mut self.config.settings.preset,
                                                pr,
                                                pr.key(),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    }
                                });
                            ui.end_row();

                            field_label(ui, p, "Measured Runs");
                            ui.horizontal_wrapped(|ui| {
                                changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut self.config.settings.measured_runs)
                                            .range(1..=100),
                                    )
                                    .changed();
                                ui.add_space(6.0);
                                changed |= ui
                                    .checkbox(
                                        &mut self.config.settings.prewarm_first,
                                        "Prewarm run first (unmeasured)",
                                    )
                                    .changed();
                                help_tip(
                                    ui,
                                    p,
                                    "Why Prewarm First?",
                                    "Runs the route once before timing starts so shaders and world assets warm up. Prewarm is recorded separately and never affects your measured FPS averages or 1% lows.",
                                );
                            });
                            ui.end_row();

                            field_label(ui, p, "Cooldown Pause (s)");
                            ui.horizontal_wrapped(|ui| {
                                changed |= ui
                                    .add(
                                        egui::DragValue::new(
                                            &mut self.config.settings.between_runs_pause_s,
                                        )
                                        .range(0.0..=600.0)
                                        .speed(0.5)
                                        .suffix(" s"),
                                    )
                                    .changed();
                                ui.add_space(8.0);
                                field_label(ui, p, "Overlay");
                                egui::ComboBox::from_id_salt("overlay_select")
                                    .selected_text(self.config.settings.overlay.key())
                                    .width(135.0)
                                    .show_ui(ui, |ui| {
                                        for m in [
                                            OverlayMode::On,
                                            OverlayMode::BetweenRuns,
                                            OverlayMode::Off,
                                        ] {
                                            if ui
                                                .selectable_value(
                                                    &mut self.config.settings.overlay,
                                                    m,
                                                    m.key(),
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                        }
                                    });
                            });
                            ui.end_row();

                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                field_label(ui, p, "Verification");
                                help_tip(
                                    ui,
                                    p,
                                    "Post-Run Verification Snapshots",
                                    "After timing finishes (never during measurement), captures fixed-angle proof screenshots via Windows DWM so anyone inspecting report.html can confirm both runs rendered the exact same scene.",
                                );
                            });
                            changed |= ui
                                .checkbox(
                                    &mut self.config.settings.proof_screenshots,
                                    "Post-run verification snapshots (non-invasive, no DXGI hook)",
                                )
                                .changed();
                            ui.end_row();

                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                field_label(ui, p, "Streaming Pause");
                                help_tip(
                                    ui,
                                    p,
                                    "Streaming Pause Policy",
                                    "When the game briefly pauses to stream world assets, normal mode holds the flight clock cleanly up to Max ms. Enable Strict to mark any run with a streaming pause as invalid.",
                                );
                            });
                            ui.horizontal(|ui| {
                                changed |= ui
                                    .checkbox(&mut self.config.settings.strict_sys_pause, "Strict")
                                    .changed();
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("Max:")
                                        .font(font_regular(12.5))
                                        .color(p.text_secondary),
                                );
                                changed |= ui
                                    .add(
                                        egui::DragValue::new(
                                            &mut self.config.settings.max_streaming_pause_ms,
                                        )
                                        .range(0.0..=60_000.0)
                                        .speed(50.0)
                                        .suffix(" ms"),
                                    )
                                    .changed();
                            });
                            ui.end_row();

                            field_label(ui, p, "Run Label Tag");
                            changed |= ui
                                .add_sized(
                                    [combo_w, 28.0],
                                    egui::TextEdit::singleline(&mut self.config.settings.label)
                                        .hint_text("Optional tag (e.g. driver-572.16)")
                                        .font(font_mono(12.5)),
                                )
                                .changed();
                            ui.end_row();
                        });

                    ui.add_space(10.0);
                    callout_frame(p, Tone::Neutral).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            RichText::new(
                                "Read-only settings seal: VIrage never mutates in-game graphics settings; presets only verify comparability.",
                            )
                            .font(font_regular(11.8))
                            .color(p.text_secondary),
                        );
                    });
                });

        ui.add_space(12.0);

        // LEFT CARD 2: Process Orchestration Mode (Selectable Option Cards)
        card_frame(p).show(ui, |ui| {
                    section_header(
                        ui,
                        p,
                        "Process Orchestration Mode",
                        Some("Choose how the runner manages game process boundaries"),
                        |ui| {
                            help_tip(
                                ui,
                                p,
                                "Choosing an Orchestration Mode",
                                "Same Session is fastest (one launch). Restart After Prewarm warms shaders then starts a clean process for measured runs. Fresh Process Per Run restarts the port before every run for maximum A/B isolation.",
                            );
                        },
                    );

                    ui.spacing_mut().item_spacing.y = 7.0;
                    for mode in RunMode::ALL {
                        let active = self.config.settings.run_mode == mode;
                        let (title, desc) = match mode {
                            RunMode::SameSession => (
                                "Same Session",
                                "One game process executes the optional prewarm and all measured runs.",
                            ),
                            RunMode::RestartAfterPrewarm => (
                                "Restart After Prewarm",
                                "Warms shader & asset caches first, then launches a fresh process for measured runs.",
                            ),
                            RunMode::FreshProcessPerRun => (
                                "Fresh Process Per Run",
                                "Spawns an isolated game process for every individual measured run.",
                            ),
                        };

                        let bg = if active { p.accent_soft } else { p.bg_surface_alt };
                        let border = if active { p.accent_border } else { p.border_subtle };

                        let resp = Frame::new()
                            .fill(bg)
                            .stroke(Stroke::new(1.0_f32, border))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(Margin::symmetric(12, 9))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (dot_r, _) =
                                        ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                                    let c = dot_r.center();
                                    ui.painter().circle_stroke(
                                        c,
                                        6.5,
                                        Stroke::new(
                                            1.5_f32,
                                            if active { p.accent } else { p.border_strong },
                                        ),
                                    );
                                    if active {
                                        ui.painter().circle_filled(c, 3.3, p.accent);
                                    }

                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 1.5;
                                        ui.label(
                                            RichText::new(title)
                                                .font(font_semibold(13.0))
                                                .color(p.text_primary),
                                        );
                                        ui.label(
                                            RichText::new(desc)
                                                .font(font_regular(11.8))
                                                .color(p.text_secondary),
                                        );
                                    });
                                });
                            })
                            .response;

                        let click = ui.interact(
                            resp.rect,
                            ui.make_persistent_id(("run_mode_card", mode.key())),
                            Sense::click(),
                        );
                        if click.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if click.clicked() {
                            self.config.settings.run_mode = mode;
                            changed = true;
                        }
                    }
                });
        if jump_to_profiles {
            self.tab = Tab::Profiles;
        }
        if changed {
            self.dirty = true;
        }
    }

    fn ui_benchmark_right(&mut self, ui: &mut Ui, p: &Palette, is_running: bool) {
        let mut changed = false;
        let mut jump_to_profiles = false;
        // RIGHT CARD 1: Live Host Telemetry & Idle Gate
        let idle_args = self.idle_args();
        let mut host_is_busy = false;
        let mut idle_waiting = false;

        card_frame(p).show(ui, |ui| {
                    let latest = if is_running {
                        None
                    } else {
                        self.idle_monitor.latest()
                    };

                    let (pill_text, pill_tone) = if is_running {
                        ("PAUSED · BENCHMARKING", Tone::Accent)
                    } else {
                        match &latest {
                            None => {
                                host_is_busy = true;
                                idle_waiting = true;
                                ("SAMPLING...", Tone::Neutral)
                            }
                            Some(Err(_)) => {
                                host_is_busy = true;
                                ("COUNTER ERROR", Tone::Warning)
                            }
                            Some(Ok(sample)) => {
                                let (idle, _) = evaluate_idle(sample, &idle_args);
                                host_is_busy = !idle;
                                if idle {
                                    ("IDLE · READY", Tone::Success)
                                } else {
                                    ("HOST BUSY", Tone::Danger)
                                }
                            }
                        }
                    };

                    section_header(
                        ui,
                        p,
                        "Host Telemetry",
                        Some("Numbers-only PDH check · zero process names read"),
                        |ui| {
                            help_tip(
                                ui,
                                p,
                                "Background Load & Privacy",
                                "Heavy background apps distort 1% low FPS. This gauge checks numeric Windows CPU/GPU/RAM counters only (no app names are ever read) and pauses completely while a benchmark runs.",
                            );
                            pill_badge(ui, p, pill_text, pill_tone, true);
                        },
                    );

                    if is_running {
                        callout_frame(p, Tone::Accent).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new(
                                    "Host counter sampling is paused while the benchmark runs to guarantee zero measurement overhead.",
                                )
                                .font(font_regular(12.2))
                                .color(p.text_secondary),
                            );
                        });
                    } else {
                        match latest {
                            None => {
                                meter_bar(ui, p, "Background CPU", "sampling...", None, None, p.accent);
                                ui.add_space(6.0);
                                meter_bar(ui, p, "Background GPU", "sampling...", None, None, p.accent);
                                ui.add_space(6.0);
                                meter_bar(ui, p, "Available Memory", "sampling...", None, None, p.accent);
                            }
                            Some(Err(e)) => {
                                callout_frame(p, Tone::Warning).show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.label(
                                        RichText::new(format!("Counter error: {e}"))
                                            .font(font_mono(12.0))
                                            .color(p.amber),
                                    );
                                });
                            }
                            Some(Ok(sample)) => {
                                let (idle, reasons) = evaluate_idle(&sample, &idle_args);
                                if !idle && !reasons.is_empty() {
                                    callout_frame(p, Tone::Danger).show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        ui.label(
                                            RichText::new(format!("Threshold exceeded: {}", reasons.join(", ")))
                                                .font(font_semibold(12.0))
                                                .color(p.rose),
                                        );
                                    });
                                    ui.add_space(8.0);
                                }

                                let cpu_col = if sample.background_cpu_pct > idle_args.max_cpu_pct {
                                    p.rose
                                } else if sample.background_cpu_pct > idle_args.max_cpu_pct * 0.75 {
                                    p.amber
                                } else {
                                    p.emerald
                                };
                                meter_bar(
                                    ui,
                                    p,
                                    "Background CPU",
                                    &format!(
                                        "{:.1}%  (limit {:.1}%)",
                                        sample.background_cpu_pct, idle_args.max_cpu_pct
                                    ),
                                    Some((sample.background_cpu_pct / 100.0) as f32),
                                    Some((idle_args.max_cpu_pct / 100.0) as f32),
                                    cpu_col,
                                );

                                ui.add_space(7.0);

                                let (gpu_txt, gpu_frac, gpu_col) = match sample.background_gpu_pct {
                                    Some(v) => {
                                        let col = if v > idle_args.max_gpu_pct {
                                            p.rose
                                        } else if v > idle_args.max_gpu_pct * 0.75 {
                                            p.amber
                                        } else {
                                            p.emerald
                                        };
                                        (
                                            format!("{v:.1}%  (limit {:.1}%)", idle_args.max_gpu_pct),
                                            Some((v / 100.0) as f32),
                                            col,
                                        )
                                    }
                                    None => (sample.gpu_status.clone(), None, p.text_dim),
                                };
                                meter_bar(
                                    ui,
                                    p,
                                    "Background GPU",
                                    &gpu_txt,
                                    gpu_frac,
                                    Some((idle_args.max_gpu_pct / 100.0) as f32),
                                    gpu_col,
                                );

                                ui.add_space(7.0);

                                let used_frac = if sample.ram_total_mib > 0.0 {
                                    Some(
                                        ((sample.ram_total_mib - sample.ram_available_mib)
                                            / sample.ram_total_mib)
                                            as f32,
                                    )
                                } else {
                                    None
                                };
                                let ram_col = if sample.ram_available_mib < idle_args.min_ram_mib {
                                    p.rose
                                } else {
                                    p.accent
                                };
                                meter_bar(
                                    ui,
                                    p,
                                    "Memory Usage",
                                    &format!(
                                        "{:.1} GiB free / {:.1} GiB total",
                                        sample.ram_available_mib / 1024.0,
                                        sample.ram_total_mib / 1024.0
                                    ),
                                    used_frac,
                                    None,
                                    ram_col,
                                );

                                ui.add_space(8.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let vram_txt = sample.vram_other_mib.map_or_else(
                                        || format!("BG VRAM: {}", sample.vram_status),
                                        |v| format!("BG VRAM: {v:.0} MiB"),
                                    );
                                    pill_badge(ui, p, &vram_txt, Tone::Neutral, false);
                                    pill_badge(
                                        ui,
                                        p,
                                        &format!("{} processes", sample.process_count),
                                        Tone::Neutral,
                                        false,
                                    );
                                });
                            }
                        }
                    }

                    hairline(ui, p);

                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                        ui.label(
                            RichText::new("Max CPU:")
                                .font(font_semibold(12.0))
                                .color(p.text_secondary),
                        );
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut self.config.idle_limits.max_cpu_pct)
                                    .range(0.0..=100.0)
                                    .speed(0.5)
                                    .suffix("%"),
                            )
                            .changed();
                        ui.label(
                            RichText::new("Max GPU:")
                                .font(font_semibold(12.0))
                                .color(p.text_secondary),
                        );
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut self.config.idle_limits.max_gpu_pct)
                                    .range(0.0..=100.0)
                                    .speed(0.5)
                                    .suffix("%"),
                            )
                            .changed();
                        changed |= ui
                            .checkbox(
                                &mut self.config.idle_limits.block_launch_when_busy,
                                "Block if busy",
                            )
                            .changed();
                    });
                });

        ui.add_space(12.0);

        // RIGHT CARD 2: Launch Plan & Hero Controls (cached; zero per-frame disk I/O)
        self.refresh_plan_cache_if_needed();
        let plan_ready = self.cached_plan_steps.is_ok();
        let queue_busy = self.queue_running || self.queue_waiting_idle;
        card_frame(p).show(ui, |ui| {
            section_header(
                ui,
                p,
                "Launch Plan & Controls",
                Some("Exact process sequence executed on start"),
                |ui| {
                    if let Ok(steps) = &self.cached_plan_steps {
                        pill_badge(
                            ui,
                            p,
                            &format!(
                                "{} step{}",
                                steps.len(),
                                if steps.len() == 1 { "" } else { "s" }
                            ),
                            Tone::Neutral,
                            false,
                        );
                    }
                },
            );

            match &self.cached_plan_steps {
                Ok(steps) => {
                    well_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .id_salt("launch_plan_scroll")
                            .max_height(180.0)
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 6.0;
                                for (i, label) in steps.iter().enumerate() {
                                    ui.horizontal(|ui| {
                                        step_badge(ui, p, i + 1, false);
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(label)
                                                    .font(font_mono(12.0))
                                                    .color(p.text_primary),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(label);
                                    });
                                }
                            });
                    });
                }
                Err(e) => {
                    callout_frame(p, Tone::Warning).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                            paint_icon(ui.painter(), ir, Icon::Alert, p.amber);
                            ui.label(RichText::new(e).font(font_semibold(12.2)).color(p.amber));
                            if secondary_button(ui, p, "Configure Profile ->", None, true, 26.0) {
                                jump_to_profiles = true;
                            }
                        });
                    });
                }
            }

            ui.add_space(10.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                if primary_button(
                    ui,
                    p,
                    "Start Benchmark Series",
                    Some(Icon::Play),
                    !is_running && !queue_busy && plan_ready,
                    false,
                    38.0,
                ) {
                    self.start_single_benchmark_series(host_is_busy, idle_waiting);
                }

                if secondary_button(ui, p, "Add to Queue", Some(Icon::Plus), plan_ready, 38.0) {
                    self.enqueue_current();
                }

                if danger_button(
                    ui,
                    p,
                    "Cancel",
                    Some(Icon::Stop),
                    is_running || queue_busy,
                    true,
                    38.0,
                ) {
                    self.cancel_active_run_or_queue(is_running);
                }
            });
        });

        ui.add_space(12.0);

        // RIGHT CARD 3: Unattended Benchmark Queue (compact & uncluttered)
        let pending_count = self
            .queue
            .iter()
            .filter(|j| j.status == QueueStatus::Pending)
            .count();
        let queue_busy_now = self.queue_running || self.queue_waiting_idle;
        card_frame(p).show(ui, |ui| {
                    section_header(
                        ui,
                        p,
                        "Benchmark Queue",
                        Some("Stack routes, presets, or ports for unattended runs"),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            help_tip(
                                ui,
                                p,
                                "Unattended Batch Queue",
                                "Configure a profile, route, and run count on the left, then click 'Add to Queue'. Repeat for other routes or ports and hit 'Run Queue' to run them all sequentially while you step away.",
                            );
                            if !self.queue.is_empty()
                                && secondary_button(
                                    ui,
                                    p,
                                    "Clear",
                                    None,
                                    !is_running && !queue_busy_now,
                                    26.0,
                                )
                            {
                                self.queue.clear();
                                self.set_ok("Cleared benchmark queue");
                            }
                            if primary_button(
                                ui,
                                p,
                                &format!("Run Queue ({pending_count})"),
                                Some(Icon::Play),
                                !is_running && !queue_busy_now && pending_count > 0,
                                false,
                                26.0,
                            ) {
                                if self.config.idle_limits.block_launch_when_busy && host_is_busy {
                                    if idle_waiting {
                                        self.set_err(
                                            "Queue blocked: waiting for initial host idle counter sample",
                                        );
                                    } else {
                                        self.set_err(
                                            "Queue blocked: host background load exceeds idle thresholds",
                                        );
                                    }
                                } else {
                                    self.queue_running = true;
                                    self.start_next_queued_job();
                                }
                            }
                        },
                    );

                    if self.queue_waiting_idle {
                        callout_frame(p, Tone::Accent).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new(
                                    "Queue paused between jobs: waiting for host CPU/GPU to drop below idle limits...",
                                )
                                .font(font_semibold(12.0))
                                .color(p.accent),
                            );
                        });
                        ui.add_space(6.0);
                    }

                    if self.queue.is_empty() {
                        well_frame(p).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (ir, _) =
                                    ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                                paint_icon(ui.painter(), ir, Icon::Queue, p.text_dim);
                                ui.label(
                                    RichText::new(
                                        "Queue is empty — click 'Add to Queue' to batch multiple routes or port profiles.",
                                    )
                                    .font(font_regular(12.0))
                                    .color(p.text_dim),
                                );
                            });
                        });
                    } else {
                        let mut move_up: Option<usize> = None;
                        let mut move_down: Option<usize> = None;
                        let mut remove_idx: Option<usize> = None;
                        let q_len = self.queue.len();

                        egui::ScrollArea::vertical()
                            .id_salt("bench_queue_scroll")
                            .max_height(190.0)
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 6.0;
                                for (idx, job) in self.queue.iter().enumerate() {
                                    let is_active_row = job.status == QueueStatus::Running;
                                    let is_pending = job.status == QueueStatus::Pending;
                                    let can_up = is_pending
                                        && idx > 0
                                        && self.queue[idx - 1].status == QueueStatus::Pending;
                                    let can_down = is_pending
                                        && idx + 1 < q_len
                                        && self.queue[idx + 1].status == QueueStatus::Pending;
                                    let bg = if is_active_row {
                                        p.accent_soft
                                    } else {
                                        p.bg_surface_alt
                                    };
                                    let border = if is_active_row {
                                        p.accent_border
                                    } else {
                                        p.border_subtle
                                    };
                                    Frame::new()
                                        .fill(bg)
                                        .stroke(Stroke::new(1.0_f32, border))
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(Margin::symmetric(10, 7))
                                        .show(ui, |ui| {
                                            let row_w = ui.available_width();
                                            ui.set_min_width(row_w);
                                            let right_reserve = 178.0;
                                            let text_w = (row_w - 32.0 - right_reserve).max(90.0);
                                            let title_str = format!(
                                                "{}  ·  {}",
                                                job.profile.name,
                                                job.route_stem()
                                            );
                                            let detail = if job.note.is_empty() {
                                                format!(
                                                    "{}x · {} · {}",
                                                    job.settings.measured_runs,
                                                    job.settings.preset.key(),
                                                    job.settings.run_mode.short_label()
                                                )
                                            } else {
                                                job.note.clone()
                                            };
                                            let full_tip = format!(
                                                "{title_str}\n{}x runs · preset {} · {}",
                                                job.settings.measured_runs,
                                                job.settings.preset.key(),
                                                job.settings.run_mode.label()
                                            );
                                            ui.horizontal(|ui| {
                                                step_badge(ui, p, idx + 1, is_active_row);
                                                ui.allocate_ui_with_layout(
                                                    Vec2::new(text_w, 0.0),
                                                    egui::Layout::top_down(egui::Align::LEFT),
                                                    |ui| {
                                                        ui.spacing_mut().item_spacing.y = 1.0;
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(&title_str)
                                                                    .font(font_semibold(12.5))
                                                                    .color(p.text_primary),
                                                            )
                                                            .truncate(),
                                                        )
                                                        .on_hover_text(&full_tip);
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(&detail)
                                                                    .font(font_mono(11.0))
                                                                    .color(p.text_secondary),
                                                            )
                                                            .truncate(),
                                                        )
                                                        .on_hover_text(&full_tip);
                                                    },
                                                );

                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        ui.spacing_mut().item_spacing.x = 4.0;
                                                        let removable = !is_active_row;
                                                        if mini_icon_button(
                                                            ui,
                                                            p,
                                                            Icon::Trash,
                                                            removable,
                                                            true,
                                                            "Remove from queue",
                                                        ) {
                                                            remove_idx = Some(idx);
                                                        }
                                                        if mini_icon_button(
                                                            ui,
                                                            p,
                                                            Icon::ArrowDown,
                                                            can_down,
                                                            false,
                                                            "Move down",
                                                        ) {
                                                            move_down = Some(idx);
                                                        }
                                                        if mini_icon_button(
                                                            ui,
                                                            p,
                                                            Icon::ArrowUp,
                                                            can_up,
                                                            false,
                                                            "Move up",
                                                        ) {
                                                            move_up = Some(idx);
                                                        }
                                                        pill_badge(
                                                            ui,
                                                            p,
                                                            job.status.label(),
                                                            job.status.tone(),
                                                            is_active_row,
                                                        );
                                                    },
                                                );
                                            });
                                        });
                                }
                            });

                        if let Some(i) = move_up
                            && i > 0
                        {
                            self.queue.swap(i, i - 1);
                        } else if let Some(i) = move_down
                            && i + 1 < self.queue.len()
                        {
                            self.queue.swap(i, i + 1);
                        } else if let Some(i) = remove_idx {
                            self.queue.remove(i);
                        }
                    }
                });

        // RIGHT CARD 4: Live Execution Progress & Console (shown once a run has started)
        if let Some(r) = &self.runner {
            ui.add_space(12.0);
            let snap = r.snapshot();
            let (state_lbl, state_tone, bar_col) = if snap.running {
                ("RUNNING", Tone::Accent, p.accent)
            } else if snap.cancelled {
                ("CANCELLED", Tone::Warning, p.amber)
            } else if snap.finished_ok == Some(true) {
                ("FINISHED OK", Tone::Success, p.emerald)
            } else {
                ("ERROR", Tone::Danger, p.rose)
            };

            card_frame(p).show(ui, |ui| {
                section_header(
                    ui,
                    p,
                    "Execution Progress",
                    Some(&format!(
                        "Step {} of {}",
                        snap.current_step, snap.total_steps
                    )),
                    |ui| {
                        pill_badge(ui, p, state_lbl, state_tone, snap.running);
                    },
                );

                let frac = if snap.total_steps > 0 {
                    (snap.current_step as f32) / (snap.total_steps as f32)
                } else {
                    0.0
                };
                progress_bar(ui, p, frac, bar_col);
                ui.add_space(8.0);

                console_frame(p).show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("run_exec_log")
                        .max_height(170.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            for line in &snap.log {
                                ui.label(
                                    RichText::new(line)
                                        .font(font_mono(11.5))
                                        .color(p.text_secondary),
                                );
                            }
                        });
                });
            });
        }

        if jump_to_profiles {
            self.tab = Tab::Profiles;
        }
        if changed {
            self.dirty = true;
        }
    }

    fn ui_results_tab(&mut self, ui: &mut Ui, p: &Palette) {
        let avail_w = ui.available_width();
        let viewport_h = (ui.ctx().content_rect().height() - 120.0).max(320.0);

        // Card 1: Folder & Scan Bar
        card_frame(p).show(ui, |ui| {
            let input_w = (avail_w * 0.42).clamp(200.0, 480.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                field_label(ui, p, "Results Root");
                let hint = self
                    .config
                    .effective_results_root()
                    .to_string_lossy()
                    .into_owned();
                if ui
                    .add_sized(
                        [input_w, 28.0],
                        egui::TextEdit::singleline(&mut self.config.results_root)
                            .hint_text(hint)
                            .font(font_mono(12.0)),
                    )
                    .changed()
                {
                    self.dirty = true;
                }
                let scan_busy = self.pending_scan.is_some();
                if secondary_button(
                    ui,
                    p,
                    if scan_busy {
                        "Scanning..."
                    } else {
                        "Scan Results"
                    },
                    Some(Icon::Refresh),
                    !scan_busy,
                    30.0,
                ) {
                    self.set_ok("Scanning results folder in background...");
                    self.start_results_scan();
                }
                if secondary_button(ui, p, "Open Folder", Some(Icon::Folder), true, 30.0) {
                    let root = self.config.effective_results_root();
                    if let Err(e) = open_in_explorer(&root) {
                        self.set_err(e);
                    }
                }
            });

            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                field_label(ui, p, "External Series");
                ui.add_sized(
                    [input_w, 28.0],
                    egui::TextEdit::singleline(&mut self.external_folder_input)
                        .hint_text(r"Paste any series folder path to compare A/B")
                        .font(font_mono(12.0)),
                );
                let add_busy = self.pending_add.is_some();
                if secondary_button(
                    ui,
                    p,
                    if add_busy {
                        "Inspecting..."
                    } else {
                        "Add to Table"
                    },
                    Some(Icon::Plus),
                    !add_busy && !self.external_folder_input.trim().is_empty(),
                    30.0,
                ) {
                    let path = PathBuf::from(self.external_folder_input.trim());
                    let slot: PendingResult<AddFolderOutcome> = Arc::new(Mutex::new(None));
                    let slot_bg = Arc::clone(&slot);
                    let path_bg = path.clone();
                    thread::spawn(move || {
                        let row = inspect_series_folder(&path_bg);
                        if let Ok(mut guard) = slot_bg.lock() {
                            *guard = Some((path_bg, row));
                        }
                    });
                    self.pending_add = Some(slot);
                    self.set_ok(format!("Inspecting {} in background...", path.display()));
                }
            });
        });

        // Live KPI Highlight Strip for 1 or 2 selected series
        let selected_rows: Vec<&SeriesRow> = self.results.iter().filter(|r| r.selected).collect();
        if !selected_rows.is_empty() {
            ui.add_space(12.0);
            self.ui_results_kpi_strip(ui, p, &selected_rows);
        }

        ui.add_space(12.0);

        // Card 2: Action Toolbar + Results Table
        let selected_dirs: Vec<PathBuf> = self
            .results
            .iter()
            .filter(|r| r.selected)
            .map(|r| r.dir.clone())
            .collect();
        let report_busy = self.pending_report.is_some();
        let verify_busy = self.pending_verify.is_some();

        card_frame(p).show(ui, |ui| {
            section_header(
                ui,
                p,
                "Benchmark Series",
                Some("Select 1 series to inspect or 2+ series to build a verified A/B report.html"),
                |ui| {
                    help_tip(
                        ui,
                        p,
                        "Understanding Benchmark Metrics",
                        "Avg FPS = overall throughput. 1% Low = average of the slowest 1% of frames (stutter indicator). P99 ms = 99th-percentile frame time (lower is smoother). Verify PASS confirms raw CSV & JSON match SHA-256 hashes.",
                    );
                    pill_badge(
                        ui,
                        p,
                        &format!("{} selected", selected_dirs.len()),
                        if selected_dirs.is_empty() {
                            Tone::Neutral
                        } else {
                            Tone::Accent
                        },
                        false,
                    );
                },
            );

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                let report_label = if report_busy {
                    "Building report.html...".to_owned()
                } else {
                    format!("Build & Open report.html ({})", selected_dirs.len())
                };
                if primary_button(
                    ui,
                    p,
                    &report_label,
                    Some(Icon::Report),
                    !selected_dirs.is_empty() && !report_busy,
                    false,
                    34.0,
                ) {
                    self.start_report_for_dirs(selected_dirs.clone());
                }

                if secondary_button(
                    ui,
                    p,
                    if verify_busy {
                        "Verifying..."
                    } else {
                        "Verify First Selected"
                    },
                    Some(Icon::ShieldCheck),
                    !selected_dirs.is_empty() && !verify_busy,
                    34.0,
                ) {
                    let dir = selected_dirs[0].clone();
                    let title = dir.display().to_string();
                    let slot: PendingResult<VerifyOutcome> = Arc::new(Mutex::new(None));
                    let slot_bg = Arc::clone(&slot);
                    thread::spawn(move || {
                        let res = verify_folder_detail(&dir);
                        if let Ok(mut guard) = slot_bg.lock() {
                            *guard = Some((title, res));
                        }
                    });
                    self.pending_verify = Some(slot);
                    self.set_ok("Verifying selected series in background...");
                }

                if let Some(last) = self.last_report_path.clone()
                    && secondary_button(ui, p, "Open Last Report", Some(Icon::ExternalLink), true, 34.0)
                    && let Err(e) = open_file_default(&last)
                {
                    self.set_err(e);
                }

                if !selected_dirs.is_empty()
                    && secondary_button(ui, p, "Clear Selection", None, true, 34.0)
                {
                    for r in &mut self.results {
                        r.selected = false;
                    }
                    self.comparison_dirty = true;
                }

                let matrix_label = if self.show_csv_matrix {
                    "Hide CSV Matrix"
                } else {
                    "Show CSV Matrix"
                };
                if secondary_button(ui, p, matrix_label, Some(Icon::Chart), !self.results.is_empty(), 34.0) {
                    self.show_csv_matrix = !self.show_csv_matrix;
                }
            });

            ui.add_space(10.0);

            if self.results.is_empty() {
                empty_state(
                    ui,
                    p,
                    Icon::Chart,
                    "No benchmark series discovered yet",
                    "Run a series in Benchmark & Run, change Results Root, or add any existing folder above.",
                );
            } else {
                let table_h = (viewport_h * 0.44).clamp(220.0, 500.0);
                well_frame(p).show(ui, |ui| {
                    egui::ScrollArea::both()
                        .id_salt("results_table_scroll")
                        .max_height(table_h)
                        .show(ui, |ui| {
                            egui::Grid::new("results_table_grid")
                                .striped(true)
                                .spacing([14.0, 8.0])
                                .show(ui, |ui| {
                                    for h in [
                                        "Sel",
                                        "Series Folder",
                                        "Route",
                                        "Valid",
                                        "Avg FPS",
                                        "1% Low",
                                        "P99 ms",
                                        "Settings Seal",
                                        "Upscaler DLLs",
                                        "Story Intro",
                                        "Verify",
                                    ] {
                                        eyebrow_label(ui, p, h);
                                    }
                                    ui.end_row();

                                    for row in &mut self.results {
                                        if ui.checkbox(&mut row.selected, "").changed() {
                                            self.comparison_dirty = true;
                                        }
                                        ui.label(
                                            RichText::new(&row.name)
                                                .font(font_semibold(12.5))
                                                .color(p.text_primary),
                                        );
                                        ui.label(
                                            RichText::new(&row.route)
                                                .font(font_regular(12.5))
                                                .color(p.text_secondary),
                                        );
                                        let pre = if row.has_prewarm { "+P" } else { "" };
                                        ui.label(
                                            RichText::new(format!(
                                                "{}/{}{pre}",
                                                row.valid_runs, row.measured_runs
                                            ))
                                            .font(font_mono(12.0)),
                                        );
                                        ui.label(
                                            RichText::new(
                                                row.avg_fps.map_or_else(
                                                    || "—".to_owned(),
                                                    |v| format!("{v:.1}"),
                                                ),
                                            )
                                            .font(font_mono(12.5))
                                            .color(p.text_primary),
                                        );
                                        ui.label(
                                            RichText::new(
                                                row.low_1pct_fps.map_or_else(
                                                    || "—".to_owned(),
                                                    |v| format!("{v:.1}"),
                                                ),
                                            )
                                            .font(font_mono(12.5)),
                                        );
                                        ui.label(
                                            RichText::new(
                                                row.p99_ms.map_or_else(
                                                    || "—".to_owned(),
                                                    |v| format!("{v:.2}"),
                                                ),
                                            )
                                            .font(font_mono(12.5)),
                                        );
                                        pill_badge(ui, p, &row.seal, Tone::Neutral, false);
                                        ui.label(
                                            RichText::new(&row.upscalers)
                                                .font(font_mono(11.8))
                                                .color(p.text_secondary),
                                        );
                                        if row.story_intro_running {
                                            pill_badge(ui, p, &row.story_intro, Tone::Danger, false);
                                        } else {
                                            ui.label(
                                                RichText::new(&row.story_intro)
                                                    .font(font_regular(12.0))
                                                    .color(p.text_secondary),
                                            );
                                        }
                                        if row.all_passed {
                                            pill_badge(
                                                ui,
                                                p,
                                                &format!(
                                                    "PASS {}/{}",
                                                    row.verified_runs, row.total_runs
                                                ),
                                                Tone::Success,
                                                false,
                                            );
                                        } else {
                                            pill_badge(
                                                ui,
                                                p,
                                                &format!(
                                                    "FAIL {}/{} ({})",
                                                    row.verified_runs,
                                                    row.total_runs,
                                                    row.series_problems.len()
                                                ),
                                                Tone::Danger,
                                                false,
                                            );
                                        }
                                        ui.end_row();
                                    }
                                });
                        });
                });
            }
        });

        // Refresh cached A/B settings diff & Excel/CSV comparison matrix only on change.
        if self.comparison_dirty {
            self.cached_comparison = compare_selected_settings(&self.results);
            self.cached_csv_matrix = build_csv_matrix(&self.results);
            self.comparison_dirty = false;
        }

        // Additional Excel / CSV-Style Side-by-Side Comparison Matrix
        if self.show_csv_matrix && !self.results.is_empty() {
            ui.add_space(12.0);
            self.ui_results_csv_matrix(ui, p);
        }

        // Live A/B Settings Diff Card
        if let Some(cmp) = &self.cached_comparison {
            ui.add_space(12.0);
            let verdict_tone = if cmp.verdict == settings::FAIR_MATCH {
                Tone::Success
            } else if cmp.verdict == settings::MISMATCH {
                Tone::Danger
            } else {
                Tone::Warning
            };

            card_frame(p).show(ui, |ui| {
                section_header(
                    ui,
                    p,
                    "Live A/B Settings Comparability",
                    Some(&cmp.sides.join("  vs  ")),
                    |ui| {
                        help_tip(
                            ui,
                            p,
                            "Fair A/B Comparison Verdict",
                            "Compares every detected in-game graphics setting and upscaler across your selected series. FAIR MATCH means both sides used identical graphics settings; MISMATCH lists every differing option below.",
                        );
                        pill_badge(ui, p, &cmp.verdict, verdict_tone, true);
                    },
                );

                for w in &cmp.warnings {
                    callout_frame(p, Tone::Warning).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.label(
                            RichText::new(format!("Warning: {w}"))
                                .font(font_semibold(12.0))
                                .color(p.amber),
                        );
                    });
                    ui.add_space(6.0);
                }

                if !cmp.differences.is_empty() {
                    well_frame(p).show(ui, |ui| {
                        egui::ScrollArea::both()
                            .id_salt("settings_diff_scroll")
                            .max_height(160.0)
                            .show(ui, |ui| {
                                egui::Grid::new("settings_diff_grid")
                                    .striped(true)
                                    .spacing([14.0, 5.0])
                                    .show(ui, |ui| {
                                        eyebrow_label(ui, p, "Setting");
                                        for side in &cmp.sides {
                                            eyebrow_label(ui, p, side);
                                        }
                                        ui.end_row();
                                        for diff in &cmp.differences {
                                            ui.label(
                                                RichText::new(&diff.setting)
                                                    .font(font_mono(12.0))
                                                    .color(p.text_primary),
                                            );
                                            for val in &diff.values {
                                                ui.label(
                                                    RichText::new(val)
                                                        .font(font_mono(12.0))
                                                        .color(p.text_secondary),
                                                );
                                            }
                                            ui.end_row();
                                        }
                                    });
                            });
                    });
                }

                for u in &cmp.unknown {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("Settings note: {u}"))
                            .font(font_regular(11.5))
                            .color(p.text_dim),
                    );
                }
            });
        }

        // Verification Detail Console Card
        if !self.verify_detail_text.is_empty() {
            ui.add_space(12.0);
            let (badge, tone) = match self.verify_detail_ok {
                Some(true) => ("PASS", Tone::Success),
                Some(false) => ("FAIL", Tone::Danger),
                None => ("INFO", Tone::Neutral),
            };
            card_frame(p).show(ui, |ui| {
                section_header(
                    ui,
                    p,
                    "Verification Detail",
                    Some(&self.verify_detail_title),
                    |ui| {
                        pill_badge(ui, p, badge, tone, true);
                    },
                );
                console_frame(p).show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("verify_detail_scroll")
                        .max_height(180.0)
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(
                                RichText::new(&self.verify_detail_text)
                                    .font(font_mono(11.8))
                                    .color(p.text_secondary),
                            );
                        });
                });
            });
        }
    }

    fn ui_results_csv_matrix(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(cached) = self.cached_csv_matrix.as_ref() else {
            return;
        };
        let has_ab = cached.has_ab;
        let headers = &cached.headers;
        let matrix = &cached.rows;
        let mut copy_clicked = false;

        card_frame(p).show(ui, |ui| {
            let sub = if headers.len() == 1 {
                "Spreadsheet view of the active series (select 2+ rows above for live A/B deltas)".to_owned()
            } else {
                format!(
                    "Excel / CSV side-by-side matrix ({} series · B compared against baseline A)",
                    headers.len()
                )
            };
            section_header(ui, p, "Spreadsheet / CSV Comparison Matrix", Some(&sub), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                help_tip(
                    ui,
                    p,
                    "Excel / CSV Side-by-Side Comparison",
                    "Shows every key frame-time, FPS, stutter, and memory metric in a spreadsheet grid so you can compare runs directly inside the GUI. Click 'Copy CSV' to paste straight into Excel, Google Sheets, or Discord.",
                );
                if secondary_button(ui, p, "Copy CSV", Some(Icon::Report), true, 28.0) {
                    copy_clicked = true;
                }
            });

            // Uniform aligned Excel-style cell widths so headers and data cells stay flush.
            let metric_w = 152.0_f32;
            let val_w = 156.0_f32;
            let delta_w = 148.0_f32;
            let cell_frame = |fill: Color32| {
                Frame::new()
                    .fill(fill)
                    .stroke(Stroke::new(1.0_f32, p.border_subtle))
                    .inner_margin(Margin::symmetric(10, 6))
            };
            let cell_box = |ui: &mut Ui, fill: Color32, width: f32, text: &str, font: egui::FontId, color: Color32| {
                cell_frame(fill).show(ui, |ui| {
                    ui.set_min_width(width);
                    ui.set_max_width(width);
                    let resp = ui.add(
                        egui::Label::new(RichText::new(text).font(font).color(color)).truncate(),
                    );
                    if text.len() > 18 {
                        resp.on_hover_text(text);
                    }
                });
            };

            egui::ScrollArea::horizontal()
                .id_salt("csv_matrix_scroll")
                .show(ui, |ui| {
                    egui::Grid::new("csv_matrix_grid")
                        .spacing([0.0, 0.0])
                        .show(ui, |ui| {
                            cell_box(ui, p.bg_elevated, metric_w, "Metric", font_bold(12.0), p.text_primary);
                            for h in headers {
                                cell_box(ui, p.bg_elevated, val_w, h, font_bold(12.0), p.text_primary);
                            }
                            if has_ab {
                                cell_box(
                                    ui,
                                    p.bg_elevated,
                                    delta_w,
                                    "Delta (B vs A)",
                                    font_bold(12.0),
                                    p.accent,
                                );
                            }
                            ui.end_row();

                            for (row_idx, m) in matrix.iter().enumerate() {
                                let row_bg = if row_idx % 2 == 0 {
                                    p.bg_surface
                                } else {
                                    p.bg_surface_alt
                                };
                                cell_box(ui, row_bg, metric_w, m.label, font_semibold(12.0), p.text_secondary);
                                for cell in &m.cells {
                                    cell_box(ui, row_bg, val_w, cell, font_mono(12.0), p.text_primary);
                                }
                                if has_ab {
                                    let (dfg, _, _) = m.delta_tone.colors(p);
                                    cell_box(ui, row_bg, delta_w, &m.delta_text, font_mono(12.0), dfg);
                                }
                                ui.end_row();
                            }
                        });
                });
        });

        if copy_clicked {
            let mut csv_lines = Vec::with_capacity(matrix.len() + 1);
            let mut hdr_fields = vec![csv_escape("Metric")];
            for h in headers {
                hdr_fields.push(csv_escape(h));
            }
            if has_ab {
                hdr_fields.push(csv_escape("Delta (B vs A)"));
            }
            csv_lines.push(hdr_fields.join(","));
            for m in matrix {
                let mut cols = Vec::with_capacity(m.cells.len() + 2);
                cols.push(csv_escape(m.label));
                for c in &m.cells {
                    cols.push(csv_escape(c));
                }
                if has_ab {
                    cols.push(csv_escape(&m.delta_text));
                }
                csv_lines.push(cols.join(","));
            }
            ui.ctx().copy_text(csv_lines.join("\n"));
            let row_count = matrix.len();
            let col_count = headers.len();
            self.set_ok(format!(
                "Copied {row_count}x{col_count} comparison matrix as CSV to clipboard"
            ));
        }
    }

    fn ui_results_kpi_strip(&self, ui: &mut Ui, p: &Palette, selected: &[&SeriesRow]) {
        let avail_w = ui.available_width();
        let cols = if avail_w >= 920.0 { 4 } else { 2 };
        let gap = 12.0;
        let tile_w = ((avail_w - gap * ((cols - 1) as f32)) / (cols as f32)).max(150.0);

        let a = selected[0];
        let b_opt = selected.get(1).copied();

        let delta_fmt = |base: Option<f64>,
                         cmp: Option<f64>,
                         higher_is_better: bool|
         -> Option<(String, Tone)> {
            let (bv, cv) = (base?, cmp?);
            if bv.abs() <= f64::EPSILON {
                return None;
            }
            let pct = ((cv - bv) / bv) * 100.0;
            let tone = if pct.abs() < 0.25 {
                Tone::Neutral
            } else if (pct > 0.0) == higher_is_better {
                Tone::Success
            } else {
                Tone::Danger
            };
            Some((format!("{pct:+.1}%"), tone))
        };

        let (fps_val, fps_sub, fps_delta) = if let Some(b) = b_opt {
            (
                b.avg_fps
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1} FPS")),
                format!(
                    "vs {} ({})",
                    a.name,
                    a.avg_fps
                        .map_or_else(|| "—".to_owned(), |v| format!("{v:.1}"))
                ),
                delta_fmt(a.avg_fps, b.avg_fps, true),
            )
        } else {
            (
                a.avg_fps
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1} FPS")),
                format!("{} · {}/{} valid", a.name, a.valid_runs, a.measured_runs),
                None,
            )
        };

        let (low_val, low_sub, low_delta) = if let Some(b) = b_opt {
            (
                b.low_1pct_fps
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1} FPS")),
                format!(
                    "Baseline: {}",
                    a.low_1pct_fps
                        .map_or_else(|| "—".to_owned(), |v| format!("{v:.1}"))
                ),
                delta_fmt(a.low_1pct_fps, b.low_1pct_fps, true),
            )
        } else {
            (
                a.low_1pct_fps
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1} FPS")),
                "1% low average".to_owned(),
                None,
            )
        };

        let (p99_val, p99_sub, p99_delta) = if let Some(b) = b_opt {
            (
                b.p99_ms
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.2} ms")),
                format!(
                    "Baseline: {}",
                    a.p99_ms
                        .map_or_else(|| "—".to_owned(), |v| format!("{v:.2} ms"))
                ),
                delta_fmt(a.p99_ms, b.p99_ms, false),
            )
        } else {
            (
                a.p99_ms
                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.2} ms")),
                "99th percentile frame time".to_owned(),
                None,
            )
        };

        let (ver_val, ver_sub, ver_accent, ver_badge) = if let Some(b) = b_opt {
            let both_ok = a.all_passed && b.all_passed;
            (
                if both_ok { "VERIFIED" } else { "CHECK FAIL" }.to_owned(),
                format!(
                    "A: {}/{} · B: {}/{}",
                    a.verified_runs, a.total_runs, b.verified_runs, b.total_runs
                ),
                if both_ok { p.emerald } else { p.rose },
                Some((
                    if both_ok { "A/B OK" } else { "ISSUES" }.to_owned(),
                    if both_ok { Tone::Success } else { Tone::Danger },
                )),
            )
        } else {
            (
                if a.all_passed { "VERIFIED" } else { "FAILED" }.to_owned(),
                format!("{}/{} runs passed SHA-256", a.verified_runs, a.total_runs),
                if a.all_passed { p.emerald } else { p.rose },
                None,
            )
        };

        let render_tile = |ui: &mut Ui, idx: usize| {
            ui.allocate_ui_with_layout(
                Vec2::new(tile_w, 0.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| match idx {
                    0 => kpi_tile(
                        ui,
                        p,
                        if b_opt.is_some() {
                            "Avg FPS (B vs A)"
                        } else {
                            "Average FPS"
                        },
                        &fps_val,
                        &fps_sub,
                        p.accent,
                        fps_delta.as_ref().map(|(s, t)| (s.as_str(), *t)),
                    ),
                    1 => kpi_tile(
                        ui,
                        p,
                        "1% Low FPS",
                        &low_val,
                        &low_sub,
                        p.purple,
                        low_delta.as_ref().map(|(s, t)| (s.as_str(), *t)),
                    ),
                    2 => kpi_tile(
                        ui,
                        p,
                        "P99 Frame Time",
                        &p99_val,
                        &p99_sub,
                        p.amber,
                        p99_delta.as_ref().map(|(s, t)| (s.as_str(), *t)),
                    ),
                    _ => kpi_tile(
                        ui,
                        p,
                        "Integrity Seal",
                        &ver_val,
                        &ver_sub,
                        ver_accent,
                        ver_badge.as_ref().map(|(s, t)| (s.as_str(), *t)),
                    ),
                },
            );
        };

        if cols == 4 {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for i in 0..4 {
                    render_tile(ui, i);
                }
            });
        } else {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                render_tile(ui, 0);
                render_tile(ui, 1);
            });
            ui.add_space(10.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                render_tile(ui, 2);
                render_tile(ui, 3);
            });
        }
    }

    fn ui_about_tab(&mut self, ui: &mut Ui, p: &Palette) {
        let mut clicked_url: Option<&'static str> = None;

        // Card 1: Project Hero & Quick Support/Repo Links
        card_frame(p).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(16.0, 10.0);
                paint_brand_emblem(ui, 54.0, p);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 5.0;
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            ui.label(RichText::new("VI").font(font_bold(22.0)).color(p.accent));
                            ui.label(
                                RichText::new("rage")
                                    .font(font_bold(22.0))
                                    .color(p.text_primary),
                            );
                        });
                        ui.label(
                            RichText::new("× BenchFlight")
                                .font(font_semibold(16.0))
                                .color(p.text_secondary),
                        );
                        pill_badge(
                            ui,
                            p,
                            concat!("v", env!("CARGO_PKG_VERSION")),
                            Tone::Accent,
                            false,
                        );
                        pill_badge(ui, p, "GPL-3.0-or-later", Tone::Success, false);
                        pill_badge(ui, p, "Privacy-by-Construction", Tone::Purple, false);
                    });
                    ui.label(
                        RichText::new(
                            "Unified, deterministic, cryptographically verified benchmarking standard for GTA VI ports — combining BenchFlight's per-frame measurement engine, verifier & offline report.html with VIrage's direct-boot orchestration, tracks & collector contract.",
                        )
                        .font(font_regular(13.0))
                        .color(p.text_secondary),
                    );
                });
            });

            hairline(ui, p);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                if link_pill(
                    ui,
                    p,
                    "Support & Community · Fluxer",
                    Icon::Community,
                    Tone::Purple,
                    "Open FiXaFAiL's Fluxer community & support hub in your browser",
                ) {
                    clicked_url = Some(URL_FLUXER);
                }
                if link_pill(
                    ui,
                    p,
                    "GitHub · VIrage Repository",
                    Icon::Repo,
                    Tone::Accent,
                    "Open the unified VIrage × BenchFlight repository on GitHub",
                ) {
                    clicked_url = Some(URL_VIRAGE_REPO);
                }
                if link_pill(
                    ui,
                    p,
                    "GitHub · BenchFlight Origin",
                    Icon::Repo,
                    Tone::Neutral,
                    "Open the original BenchFlight repository on GitHub",
                ) {
                    clicked_url = Some(URL_BENCHFLIGHT_REPO);
                }
                if link_pill(
                    ui,
                    p,
                    "Issue Tracker",
                    Icon::Alert,
                    Tone::Neutral,
                    "Report bugs or request features on GitHub",
                ) {
                    clicked_url = Some(URL_VIRAGE_ISSUES);
                }
            });
        });

        ui.add_space(12.0);

        // Row 2: Co-Authors & Maintainers (2 equal responsive cards)
        two_col_responsive(
            ui,
            &mut clicked_url,
            0.5,
            760.0,
            |clicked, ui| {
                card_frame(p).show(ui, |ui| {
                    section_header(
                        ui,
                        p,
                        "FiXaFAiL",
                        Some("Co-Author & Maintainer · BenchFlight Core"),
                        |ui| {
                            pill_badge(ui, p, "Co-Owner", Tone::Success, true);
                        },
                    );
                    ui.label(
                        RichText::new(
                            "In-game per-frame measurement engine, W^X & SEH hook runtime, ETW frame-generation verification, RAGE-9 settings reader, SHA-256 verifier, native companion GUI & offline report.html.",
                        )
                        .font(font_regular(12.5))
                        .color(p.text_secondary),
                    );
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                        if link_pill(
                            ui,
                            p,
                            "Fluxer · Support",
                            Icon::Community,
                            Tone::Purple,
                            "Join FiXaFAiL on Fluxer for community & support",
                        ) {
                            *clicked = Some(URL_FLUXER);
                        }
                        if link_pill(
                            ui,
                            p,
                            "GitHub · @fixafail",
                            Icon::Repo,
                            Tone::Accent,
                            "Open @fixafail profile on GitHub",
                        ) {
                            *clicked = Some(URL_FIXAFAIL);
                        }
                    });
                });
            },
            |clicked, ui| {
                card_frame(p).show(ui, |ui| {
                    section_header(
                        ui,
                        p,
                        "enzofrnt",
                        Some("Co-Author & Maintainer · VIrage"),
                        |ui| {
                            pill_badge(ui, p, "Co-Owner", Tone::Accent, true);
                        },
                    );
                    ui.label(
                        RichText::new(
                            "Python CLI & PyPI orchestrator, direct-boot runtime patches, TOML waypoint & 6-DOF recorded tracks, multi-port launchers, collector integration & CI/CD releases.",
                        )
                        .font(font_regular(12.5))
                        .color(p.text_secondary),
                    );
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                        if link_pill(
                            ui,
                            p,
                            "GitHub · @enzofrnt",
                            Icon::Repo,
                            Tone::Accent,
                            "Open @enzofrnt profile on GitHub",
                        ) {
                            *clicked = Some(URL_ENZO);
                        }
                        if link_pill(
                            ui,
                            p,
                            "GitHub · Discussions",
                            Icon::Community,
                            Tone::Neutral,
                            "Join project architecture discussions on GitHub",
                        ) {
                            *clicked = Some(URL_VIRAGE_DISCUSSIONS);
                        }
                    });
                });
            },
        );

        ui.add_space(12.0);

        // Row 3: Credits & Privacy/License
        let mut row3_state = (&mut *self, &mut clicked_url);
        two_col_responsive(
            ui,
            &mut row3_state,
            0.62,
            860.0,
            |(_, clicked), ui| {
                card_frame(p).show(ui, |ui| {
                    section_header(
                        ui,
                        p,
                        "Credits & Acknowledgements",
                        Some("Projects and contributors that VIrage × BenchFlight builds upon"),
                        |_| {},
                    );

                    well_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        egui::Grid::new("credits_grid")
                            .striped(true)
                            .num_columns(2)
                            .spacing([14.0, 8.0])
                            .show(ui, |ui| {
                                eyebrow_label(ui, p, "Project / Contributor");
                                eyebrow_label(ui, p, "Contribution");
                                ui.end_row();

                                let rows: &[(&str, &str, Option<&'static str>)] = &[
                                    (
                                        "BenchFlight (fixafail)",
                                        "Unified per-frame Rust engine, W^X/SEH hooks, ETW check, settings reader, PDH sampler, verifier, overlay, GUI & report.html.",
                                        Some(URL_BENCHFLIGHT_REPO),
                                    ),
                                    (
                                        "ScriptHook VI & NativeDB",
                                        "Script native addresses & tick/story-mode gate conventions (CC BY 4.0); rewritten natively in Rust.",
                                        Some(URL_SCRIPTHOOK_VI),
                                    ),
                                    (
                                        "GTAVI-Bench (Kiloutre)",
                                        "Camera-only benchmark flight concept (ideas only; clean-room implementation).",
                                        Some(URL_GTAVI_BENCH),
                                    ),
                                    (
                                        "Victory & Kelvaroq",
                                        "Target ports and clean LOAD_DLLS host loading support.",
                                        None,
                                    ),
                                    (
                                        "Androtim (PR #22)",
                                        "MiniXS port detection, LARP_* settings & log integration.",
                                        None,
                                    ),
                                    (
                                        "Rust Ecosystem",
                                        "windows-sys (MIT), egui / eframe (MIT / Apache-2.0), serde_json, sha2, toml.",
                                        None,
                                    ),
                                ];

                                for (name, desc, url_opt) in rows {
                                    if let Some(url) = url_opt {
                                        let resp = ui.add(
                                            egui::Label::new(
                                                RichText::new(*name)
                                                    .font(font_semibold(12.5))
                                                    .color(p.accent),
                                            )
                                            .sense(Sense::click()),
                                        );
                                        if resp.hovered() {
                                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                        }
                                        if resp
                                            .on_hover_text("Open project website in your browser")
                                            .clicked()
                                        {
                                            **clicked = Some(*url);
                                        }
                                    } else {
                                        ui.label(
                                            RichText::new(*name)
                                                .font(font_semibold(12.5))
                                                .color(p.text_primary),
                                        );
                                    }
                                    ui.label(
                                        RichText::new(*desc)
                                            .font(font_regular(12.0))
                                            .color(p.text_secondary),
                                    );
                                    ui.end_row();
                                }
                            });
                    });
                });
            },
            |(this, _), ui| {
                card_frame(p).show(ui, |ui| {
                    section_header(
                        ui,
                        p,
                        "Privacy & Open Source License",
                        Some("Verified guarantees enforced at compile & test time"),
                        |_| {},
                    );

                    ui.spacing_mut().item_spacing.y = 8.0;
                    for (title, sub) in [
                        (
                            "Zero Foreign Process or Window Names",
                            "Host telemetry reads numeric PDH counters & PIDs only.",
                        ),
                        (
                            "Zero Account or Path Leakage",
                            "Shared run files & report.html strip user profile paths.",
                        ),
                        (
                            "100% Offline Core · Native Fonts Only",
                            "Zero background network calls; uses Windows system fonts.",
                        ),
                    ] {
                        callout_frame(p, Tone::Success).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (ir, _) =
                                    ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                                paint_icon(ui.painter(), ir, Icon::ShieldCheck, p.emerald);
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    ui.label(
                                        RichText::new(title)
                                            .font(font_semibold(12.3))
                                            .color(p.text_primary),
                                    );
                                    ui.label(
                                        RichText::new(sub)
                                            .font(font_regular(11.5))
                                            .color(p.text_secondary),
                                    );
                                });
                            });
                        });
                    }

                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Licensed under the GNU General Public License v3.0 or later (GPL-3.0-or-later).",
                        )
                        .font(font_regular(12.0))
                        .color(p.text_secondary),
                    );

                    if let Some(lic_path) = this.licenses_path.clone()
                        && secondary_button(
                            ui,
                            p,
                            "Open Third-Party Licenses",
                            Some(Icon::Report),
                            true,
                            30.0,
                        )
                        && let Err(e) = open_file_default(&lic_path)
                    {
                        this.set_err(e);
                    }
                });
            },
        );

        if let Some(url) = clicked_url {
            self.open_link(url);
        }
    }
}

impl eframe::App for CompanionApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Ensure chosen Dark/Light palette stays locked even if OS theme changes.
        if self.applied_dark_mode != Some(self.config.dark_mode) {
            apply_theme(ctx, self.config.dark_mode);
            self.applied_dark_mode = Some(self.config.dark_mode);
        }

        // Adapt initial window size dynamically to the active monitor's native
        // logical resolution once `eframe` reports `monitor_size` (only `InnerSize`,
        // never overriding `OuterPosition` so multi-monitor setups stay on the
        // launch display instead of jumping to Monitor 0).
        if !self.window_fitted_to_screen
            && let Some(mon) = ctx.input(|i| i.viewport().monitor_size)
            && mon.x > 0.0
            && mon.y > 0.0
        {
            let size = compute_adaptive_window_size(mon);
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            self.window_fitted_to_screen = true;
        }

        self.poll_background_tasks();

        let mut is_running = self.runner.as_ref().is_some_and(SeriesRunner::is_running);

        // Handle run completion & unattended queue progression.
        if self.runner_was_active && !is_running {
            self.runner_was_active = false;
            self.handle_runner_completion();
            is_running = self.runner.as_ref().is_some_and(SeriesRunner::is_running);
            if !is_running && !self.queue_running && !self.queue_waiting_idle {
                self.confirm_close_modal = false;
            }
        }

        // If waiting between queued jobs for host idle, check the latest fresh counter reading.
        if self.queue_waiting_idle && !is_running {
            let idle_args = self.idle_args();
            if let Some(Ok(sample)) = self.idle_monitor.latest() {
                let (idle, _) = evaluate_idle(&sample, &idle_args);
                if idle {
                    self.queue_waiting_idle = false;
                    self.start_next_queued_job();
                    is_running = self.runner.as_ref().is_some_and(SeriesRunner::is_running);
                }
            }
        }

        // Pause PDH sampling while a benchmark series is running so we add zero
        // background counter noise to the game's measurement.
        self.idle_monitor.set_paused(is_running);

        // Ask for confirmation before terminating an active benchmark series or queue on `[X]`.
        let any_active = is_running || self.queue_running || self.queue_waiting_idle;
        if ctx.input(|i| i.viewport().close_requested())
            && any_active
            && !self.allow_close_while_running
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_close_modal = true;
        }

        // Fast poll while background UI tasks finish; slow 0.5 Hz cadence while
        // the game is actively benchmarking to keep OpenGL submissions minimal.
        let bg_task_active = self.pending_scan.is_some()
            || self.pending_add.is_some()
            || self.pending_report.is_some()
            || self.pending_verify.is_some();
        let repaint_interval = if bg_task_active {
            Duration::from_millis(100)
        } else if is_running {
            Duration::from_millis(2000)
        } else {
            Duration::from_millis(500)
        };
        ctx.request_repaint_after(repaint_interval);

        let p = Palette::for_mode(self.config.dark_mode);

        // Top App Bar
        egui::TopBottomPanel::top("bf_header")
            .frame(
                Frame::new()
                    .fill(p.bg_header)
                    .stroke(Stroke::new(1.0_f32, p.border_subtle))
                    .inner_margin(Margin::symmetric(16, 10)),
            )
            .show(ctx, |ui| {
                self.ui_header(ctx, ui, &p);
            });

        // Bottom Status Bar (truncates long paths cleanly so right telemetry never overlaps)
        egui::TopBottomPanel::bottom("bf_status")
            .frame(
                Frame::new()
                    .fill(p.bg_header)
                    .stroke(Stroke::new(1.0_f32, p.border_subtle))
                    .inner_margin(Margin::symmetric(16, 7)),
            )
            .show(ctx, |ui| {
                let pending_q = self
                    .queue
                    .iter()
                    .filter(|j| j.status == QueueStatus::Pending)
                    .count();
                let show_q_pill = pending_q > 0 || self.queue_running || self.queue_waiting_idle;
                let right_reserve = if is_running {
                    if show_q_pill { 300.0 } else { 170.0 }
                } else if show_q_pill {
                    355.0
                } else {
                    230.0
                };
                let left_max = (ui.available_width() - right_reserve - 26.0).max(120.0);

                ui.horizontal(|ui| {
                    let dot_color = if self.status_is_error {
                        p.rose
                    } else {
                        p.emerald
                    };
                    status_dot(ui, dot_color, true);
                    ui.allocate_ui_with_layout(
                        Vec2::new(left_max, 0.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&self.status_line)
                                        .font(font_regular(12.0))
                                        .color(if self.status_is_error {
                                            p.rose
                                        } else {
                                            p.text_secondary
                                        }),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&self.status_line);
                        },
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if show_q_pill {
                            let q_txt = if self.queue_waiting_idle {
                                format!("Queue: waiting idle ({pending_q})")
                            } else {
                                format!("Queue: {pending_q} pending")
                            };
                            pill_badge(
                                ui,
                                &p,
                                &q_txt,
                                if self.queue_running || self.queue_waiting_idle {
                                    Tone::Accent
                                } else {
                                    Tone::Neutral
                                },
                                self.queue_running || self.queue_waiting_idle,
                            );
                        }
                        if is_running {
                            pill_badge(ui, &p, "BENCHMARK ACTIVE", Tone::Accent, true);
                        } else if let Some(Ok(sample)) = self.idle_monitor.latest() {
                            let gpu = sample
                                .background_gpu_pct
                                .map_or_else(|| "n/a".to_owned(), |v| format!("{v:.0}%"));
                            ui.label(
                                RichText::new(format!(
                                    "Host BG · CPU {:.1}% · GPU {gpu}",
                                    sample.background_cpu_pct
                                ))
                                .font(font_mono(11.5))
                                .color(p.text_dim),
                            );
                        }
                    });
                });
            });

        // Main Responsive Scrollable Workspace
        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg_canvas).inner_margin(Margin::same(0)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("main_scroll", self.config.advanced_mode, self.tab as u8))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if !self.config.advanced_mode {
                            centered_workspace(ui, 880.0, |ui| self.ui_simple_view(ui, &p));
                        } else {
                            centered_workspace(ui, 1620.0, |ui| match self.tab {
                                Tab::Profiles => self.ui_profiles_tab(ui, &p),
                                Tab::Benchmark => self.ui_benchmark_tab(ui, &p),
                                Tab::Results => self.ui_results_tab(ui, &p),
                                Tab::About => self.ui_about_tab(ui, &p),
                            });
                        }
                    });
            });

        // Re-sync PDH pause immediately if a UI click launched a benchmark on this frame.
        let running_after_ui = self.runner.as_ref().is_some_and(SeriesRunner::is_running);
        self.idle_monitor.set_paused(running_after_ui);

        // Styled Close Confirmation Modal with Backdrop Scrim
        if self.confirm_close_modal {
            let screen_rect = ctx.content_rect();
            egui::Area::new(egui::Id::new("close_modal_backdrop"))
                .order(egui::Order::Middle)
                .fixed_pos(screen_rect.min)
                .show(ctx, |ui| {
                    let (_, _) = ui.allocate_exact_size(screen_rect.size(), Sense::click());
                    ui.painter().rect_filled(
                        screen_rect,
                        CornerRadius::ZERO,
                        Color32::from_black_alpha(150),
                    );
                });

            egui::Window::new("Benchmark Active — Confirm Exit")
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .title_bar(false)
                .frame(
                    Frame::new()
                        .fill(p.bg_surface)
                        .stroke(Stroke::new(1.2_f32, p.border_strong))
                        .corner_radius(CornerRadius::same(14))
                        .inner_margin(Margin::same(20)),
                )
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .max_width(420.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                        paint_icon(ui.painter(), ir, Icon::Alert, p.rose);
                        ui.label(
                            RichText::new("Benchmark Active — Confirm Exit")
                                .font(font_bold(15.5))
                                .color(p.text_primary),
                        );
                    });
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "A benchmark series or queue is currently running. Closing now will terminate the active game process and abort any remaining queued jobs.",
                        )
                        .font(font_regular(13.0))
                        .color(p.text_secondary),
                    );
                    ui.add_space(16.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if danger_button(
                            ui,
                            &p,
                            "Abort Run & Exit",
                            Some(Icon::Stop),
                            true,
                            true,
                            34.0,
                        ) {
                            self.queue_running = false;
                            self.queue_waiting_idle = false;
                            if let Some(r) = &self.runner {
                                r.request_cancel();
                            }
                            self.allow_close_while_running = true;
                            self.confirm_close_modal = false;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        if secondary_button(ui, &p, "Keep Running", None, true, 34.0) {
                            self.confirm_close_modal = false;
                        }
                    });
                });
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.dirty {
            let _ = self.config.save(&self.config_path);
        }
    }
}

/// Centers content cleanly on ultrawide monitors while using 100% of available
/// width (with comfortable padding) on standard & compact screens.
fn centered_workspace(ui: &mut Ui, max_w: f32, body: impl FnOnce(&mut Ui)) {
    let total_w = ui.available_width();
    let pad_x = if total_w >= 1100.0 { 20.0 } else { 12.0 };
    let usable_w = (total_w - pad_x * 2.0).max(320.0);
    let content_w = usable_w.min(max_w);
    let side_margin = ((total_w - content_w) * 0.5).max(pad_x);

    Frame::new()
        .inner_margin(Margin {
            left: side_margin.round().clamp(8.0, 127.0) as i8,
            right: side_margin.round().clamp(8.0, 127.0) as i8,
            top: 16,
            bottom: 18,
        })
        .show(ui, |ui| {
            // For ultrawide viewports where `side_margin` exceeded i8::MAX, center precisely.
            if side_margin > 127.0 {
                let extra = ((total_w - content_w) * 0.5 - 127.0).max(0.0);
                ui.horizontal_top(|ui| {
                    ui.add_space(extra);
                    ui.allocate_ui_with_layout(
                        Vec2::new(content_w, 0.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        body,
                    );
                });
            } else {
                ui.set_min_width(ui.available_width());
                body(ui);
            }
        });
}

/// Responsive two-column layout: renders side-by-side with exact `left_ratio`
/// above `min_two_col_w`, and automatically stacks into a single clean column
/// on smaller windows or high-DPI viewports.
fn two_col_responsive<S>(
    ui: &mut Ui,
    state: &mut S,
    left_ratio: f32,
    min_two_col_w: f32,
    left: impl FnOnce(&mut S, &mut Ui),
    right: impl FnOnce(&mut S, &mut Ui),
) {
    let avail_w = ui.available_width();
    if avail_w >= min_two_col_w {
        let gap = 16.0;
        let left_w = ((avail_w - gap) * left_ratio).floor().max(260.0);
        let right_w = (avail_w - gap - left_w).max(260.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, 0.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_min_width(left_w);
                    left(state, ui);
                },
            );
            ui.allocate_ui_with_layout(
                Vec2::new(right_w, 0.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_min_width(right_w);
                    right(state, ui);
                },
            );
        });
    } else {
        left(state, ui);
        ui.add_space(12.0);
        right(state, ui);
    }
}

/// Computes the Excel/CSV comparison matrix from discovered series rows (cached
/// in `CompanionApp` and recomputed only when results or selection change).
fn build_csv_matrix(results: &[SeriesRow]) -> Option<CachedCsvMatrix> {
    let picked_indices: Vec<usize> = {
        let sel: Vec<usize> = results
            .iter()
            .enumerate()
            .filter(|(_, r)| r.selected)
            .map(|(i, _)| i)
            .take(8)
            .collect();
        if sel.is_empty() {
            (0..results.len().min(8)).collect()
        } else {
            sel
        }
    };
    if picked_indices.is_empty() {
        return None;
    }

    let rows: Vec<&SeriesRow> = picked_indices.iter().map(|&i| &results[i]).collect();
    let has_ab = rows.len() >= 2;
    let letters = ['A', 'B', 'C', 'D', 'E', 'F', 'G', 'H'];

    let mean_doc_metric = |row: &SeriesRow, key: &str| -> Option<f64> {
        let mut sum = 0.0;
        let mut n = 0usize;
        for (_, doc) in &row.valid_docs {
            if let Some(v) = doc.get(key).and_then(serde_json::Value::as_f64)
                && v.is_finite()
            {
                sum += v;
                n += 1;
            }
        }
        (n > 0).then(|| sum / (n as f64))
    };

    let fmt_opt = |v: Option<f64>, decimals: usize, unit: &str| -> String {
        match v {
            Some(x) => {
                if unit.is_empty() {
                    format!("{x:.decimals$}")
                } else {
                    format!("{x:.decimals$} {unit}")
                }
            }
            None => "—".to_owned(),
        }
    };

    let make_num_row = |label: &'static str,
                        vals: Vec<Option<f64>>,
                        decimals: usize,
                        unit: &str,
                        higher_is_better: bool|
     -> MatrixRow {
        let cells = vals.iter().map(|&v| fmt_opt(v, decimals, unit)).collect();
        let (delta_text, delta_tone) = if has_ab {
            format_metric_delta(vals[0], vals[1], decimals, higher_is_better)
        } else {
            (String::new(), Tone::Neutral)
        };
        MatrixRow {
            label,
            cells,
            delta_text,
            delta_tone,
        }
    };

    let make_text_row = |label: &'static str, cells: Vec<String>| -> MatrixRow {
        let (delta_text, delta_tone) = if has_ab {
            if cells[0] == cells[1] {
                ("same".to_owned(), Tone::Success)
            } else {
                ("differs".to_owned(), Tone::Warning)
            }
        } else {
            (String::new(), Tone::Neutral)
        };
        MatrixRow {
            label,
            cells,
            delta_text,
            delta_tone,
        }
    };

    let matrix = vec![
        make_text_row("Route", rows.iter().map(|r| r.route.clone()).collect()),
        make_text_row(
            "Valid / Measured",
            rows.iter()
                .map(|r| {
                    let pre = if r.has_prewarm { " + prewarm" } else { "" };
                    format!("{}/{}{pre}", r.valid_runs, r.measured_runs)
                })
                .collect(),
        ),
        make_num_row(
            "Average FPS",
            rows.iter().map(|r| r.avg_fps).collect(),
            1,
            "FPS",
            true,
        ),
        make_num_row(
            "1% Low FPS",
            rows.iter().map(|r| r.low_1pct_fps).collect(),
            1,
            "FPS",
            true,
        ),
        make_num_row(
            "0.1% Low FPS",
            rows.iter()
                .map(|r| mean_doc_metric(r, "low_0_1pct_avg_fps"))
                .collect(),
            1,
            "FPS",
            true,
        ),
        make_num_row(
            "P50 Frame Time",
            rows.iter().map(|r| mean_doc_metric(r, "p50_ms")).collect(),
            2,
            "ms",
            false,
        ),
        make_num_row(
            "P95 Frame Time",
            rows.iter().map(|r| mean_doc_metric(r, "p95_ms")).collect(),
            2,
            "ms",
            false,
        ),
        make_num_row(
            "P99 Frame Time",
            rows.iter().map(|r| r.p99_ms).collect(),
            2,
            "ms",
            false,
        ),
        make_num_row(
            "Worst Frame",
            rows.iter()
                .map(|r| mean_doc_metric(r, "worst_ms"))
                .collect(),
            2,
            "ms",
            false,
        ),
        make_num_row(
            "Stutter Share",
            rows.iter()
                .map(|r| mean_doc_metric(r, "stutter_pct"))
                .collect(),
            2,
            "%",
            false,
        ),
        make_num_row(
            "Hitches (>50 ms)",
            rows.iter()
                .map(|r| mean_doc_metric(r, "hitches_50ms"))
                .collect(),
            1,
            "",
            false,
        ),
        make_num_row(
            "VRAM Peak",
            rows.iter()
                .map(|r| mean_doc_metric(r, "vram_peak_mb"))
                .collect(),
            0,
            "MB",
            false,
        ),
        make_num_row(
            "Process RAM Peak",
            rows.iter()
                .map(|r| mean_doc_metric(r, "process_ram_peak_mb"))
                .collect(),
            0,
            "MB",
            false,
        ),
        make_text_row(
            "Settings Seal",
            rows.iter().map(|r| r.seal.clone()).collect(),
        ),
        make_text_row(
            "Upscaler DLLs",
            rows.iter().map(|r| r.upscalers.clone()).collect(),
        ),
        make_text_row(
            "Story Intro",
            rows.iter().map(|r| r.story_intro.clone()).collect(),
        ),
        make_text_row(
            "Verification",
            rows.iter()
                .map(|r| {
                    if r.all_passed {
                        format!("PASS {}/{}", r.verified_runs, r.total_runs)
                    } else {
                        format!("FAIL {}/{}", r.verified_runs, r.total_runs)
                    }
                })
                .collect(),
        ),
    ];

    let headers: Vec<String> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| format!("{}: {}", letters.get(i).copied().unwrap_or('?'), r.name))
        .collect();

    Some(CachedCsvMatrix {
        headers,
        has_ab,
        rows: matrix,
    })
}

/// Formats the delta between baseline `a` and comparison `b`, explicitly
/// handling `a == 0.0` (e.g. `0` hitches / `0%` stutter) so regressions from a
/// clean zero baseline are highlighted clearly instead of hidden as `"—"`.
pub(crate) fn format_metric_delta(
    a_opt: Option<f64>,
    b_opt: Option<f64>,
    decimals: usize,
    higher_is_better: bool,
) -> (String, Tone) {
    let (Some(a), Some(b)) = (a_opt, b_opt) else {
        return ("—".to_owned(), Tone::Neutral);
    };
    if !a.is_finite() || !b.is_finite() {
        return ("—".to_owned(), Tone::Neutral);
    }
    let diff = b - a;
    if a.abs() <= f64::EPSILON {
        if diff.abs() <= f64::EPSILON {
            return ("0".to_owned(), Tone::Neutral);
        }
        let tone = if (diff > 0.0) == higher_is_better {
            Tone::Success
        } else {
            Tone::Danger
        };
        return (format!("{diff:+.decimals$}"), tone);
    }
    let pct = (diff / a) * 100.0;
    let tone = if pct.abs() < 0.25 {
        Tone::Neutral
    } else if (diff > 0.0) == higher_is_better {
        Tone::Success
    } else {
        Tone::Danger
    };
    (format!("{diff:+.decimals$} ({pct:+.1}%)"), tone)
}

/// Escapes a field according to RFC 4180 CSV rules and neutralizes OWASP
/// spreadsheet formula-injection prefixes (`=`, `+`, `-`, `@`, `\t`, `\r`)
/// unless the entire field is a plain finite numeric literal.
pub(crate) fn csv_escape(field: &str) -> String {
    let is_plain_number = field.parse::<f64>().is_ok_and(f64::is_finite);
    let needs_formula_guard =
        !is_plain_number && field.starts_with(['=', '+', '-', '@', '\t', '\r']);
    let safe = if needs_formula_guard {
        format!("'{field}")
    } else {
        field.to_owned()
    };
    if safe.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

/// Computes an initial logical window size tailored to the active monitor's
/// DPI-scaled resolution while respecting `with_min_inner_size([720, 520])`.
pub(crate) fn compute_adaptive_window_size(monitor: Vec2) -> Vec2 {
    let max_w = (monitor.x - 48.0).max(720.0);
    let max_h = (monitor.y - 84.0).max(520.0);
    let target_w = (monitor.x * 0.78).clamp(960.0, 1520.0).min(max_w);
    let target_h = (monitor.y * 0.80).clamp(640.0, 940.0).min(max_h);
    Vec2::new(target_w.round(), target_h.round())
}

fn system_root_dir() -> PathBuf {
    std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// Full path to `%SystemRoot%\explorer.exe` so the current directory is never
/// searched when opening a local report, folder, or allowlisted HTTPS link.
fn system_explorer_exe() -> PathBuf {
    system_root_dir().join("explorer.exe")
}

/// Validates that `url` is an explicitly allowlisted `https://` URL free of
/// control characters, whitespace, or shell metacharacters.
pub(crate) fn validate_external_https_url(url: &str) -> Result<&'static str, String> {
    if !url.starts_with("https://")
        || url.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '"' | '\'' | '&' | '|' | '<' | '>' | '`')
        })
    {
        return Err("refused malformed external URL".to_owned());
    }
    ALLOWED_EXTERNAL_URLS
        .iter()
        .copied()
        .find(|&allowed| allowed == url)
        .ok_or_else(|| "refused non-allowlisted external URL".to_owned())
}

/// Opens an explicitly allowlisted external `https://` URL in the user's
/// default browser via `%SystemRoot%\explorer.exe` (only when clicked by the user).
fn open_external_https(url: &str) -> Result<(), String> {
    let safe = validate_external_https_url(url)?;
    Command::new(system_explorer_exe())
        .arg(safe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot open browser link: {e}"))
}

/// Validates and resolves `path` to an absolute local drive path (refusing
/// UNC network paths, switches starting with `/`, and `..` traversal).
fn verified_local_path(path: &Path) -> Result<PathBuf, String> {
    let abs =
        std::path::absolute(path).map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
    let s = abs.to_string_lossy();
    local_absolute_dir(&s)
        .ok_or_else(|| format!("refused non-local or unsafe path: {}", abs.display()))
}

/// Opens a generated local `report.html` (or license file) in the system default
/// handler via `%SystemRoot%\explorer.exe` (no `cmd.exe`, no CWD search).
fn open_file_default(path: &Path) -> Result<(), String> {
    let abs = verified_local_path(path)?;
    if !abs.is_file() {
        return Err(format!("file not found: {}", abs.display()));
    }
    Command::new(system_explorer_exe())
        .arg(&abs)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot open {}: {e}", abs.display()))
}

fn open_in_explorer(dir: &Path) -> Result<(), String> {
    let abs = verified_local_path(dir)?;
    if !abs.exists() {
        std::fs::create_dir_all(&abs)
            .map_err(|e| format!("cannot create {}: {e}", abs.display()))?;
    }
    if !abs.is_dir() {
        return Err(format!("not a folder: {}", abs.display()));
    }
    Command::new(system_explorer_exe())
        .arg(&abs)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot open explorer for {}: {e}", abs.display()))
}

/// Launches the native Windows `egui` companion window (defaults to Dark theme
/// and adapts automatically to the monitor's native resolution).
pub fn run_gui() -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VIrage — Companion Runner")
            .with_inner_size([1240.0, 780.0])
            .with_min_inner_size([720.0, 520.0])
            .with_icon(Arc::new(build_app_icon())),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "VIrage — Companion Runner",
        options,
        Box::new(|cc| Ok(Box::new(CompanionApp::new(cc)?))),
    )
    .map_err(|e| format!("GUI error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_system_fonts_load_into_egui_context() {
        let ctx = egui::Context::default();
        install_system_fonts(&ctx, &system_root_dir())
            .expect("Windows system fonts must load cleanly");
        apply_theme(&ctx, true);
        apply_theme(&ctx, false);
    }

    #[test]
    fn procedural_app_icon_is_valid_rgba() {
        let icon = build_app_icon();
        assert_eq!(icon.width, 32);
        assert_eq!(icon.height, 32);
        assert_eq!(icon.rgba.len(), 32 * 32 * 4);
        assert!(icon.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 200));
    }

    #[test]
    fn adaptive_window_size_fits_every_common_resolution() {
        for (w, h) in [
            (1024.0, 576.0),
            (1280.0, 720.0),
            (1366.0, 768.0),
            (1920.0, 1080.0),
            (2560.0, 1440.0),
            (3840.0, 2160.0),
        ] {
            let size = compute_adaptive_window_size(Vec2::new(w, h));
            assert!(size.x >= 720.0 && size.y >= 520.0, "{w}x{h} -> {size:?}");
            assert!(size.x <= (w - 48.0).max(720.0), "{w}x{h} -> {size:?}");
            assert!(size.y <= (h - 84.0).max(520.0), "{w}x{h} -> {size:?}");
        }
    }

    #[test]
    fn external_url_allowlist_blocks_untrusted_or_malformed_links() {
        assert_eq!(validate_external_https_url(URL_FLUXER), Ok(URL_FLUXER));
        assert_eq!(
            validate_external_https_url(URL_VIRAGE_REPO),
            Ok(URL_VIRAGE_REPO)
        );
        assert_eq!(
            validate_external_https_url(URL_SCRIPTHOOK_VI),
            Ok("https://hexm.net/")
        );
        assert!(validate_external_https_url("http://fluxer.fixafail.dev/").is_err());
        assert!(validate_external_https_url("https://example.com/").is_err());
        assert!(validate_external_https_url("file:///C:/Windows/win.ini").is_err());
        assert!(validate_external_https_url("https://fluxer.fixafail.dev/ & calc").is_err());
    }

    #[test]
    fn csv_escape_handles_rfc4180_and_all_owasp_formula_prefixes() {
        assert_eq!(csv_escape("142.5 FPS"), "142.5 FPS");
        assert_eq!(csv_escape("-3.5"), "-3.5");
        assert_eq!(csv_escape("a, b"), "\"a, b\"");
        assert_eq!(csv_escape("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_escape("=CMD|' /C calc'!A0"), "'=CMD|' /C calc'!A0");
        assert_eq!(csv_escape("+12.4 (+10.3%)"), "'+12.4 (+10.3%)");
        assert_eq!(csv_escape("-3.2 (-2.1%)"), "'-3.2 (-2.1%)");
        assert_eq!(csv_escape("@SUM(A1:A2)"), "'@SUM(A1:A2)");
        assert_eq!(
            csv_escape("\t=HYPERLINK(\"x\")"),
            "\"'\t=HYPERLINK(\"\"x\"\")\""
        );
        assert!(csv_escape("\r=1+1").starts_with("\"'"));
    }

    #[test]
    fn metric_delta_flags_zero_baseline_regressions() {
        let (txt_reg, tone_reg) = format_metric_delta(Some(0.0), Some(12.0), 1, false);
        assert_eq!(txt_reg, "+12.0");
        assert!(matches!(tone_reg, Tone::Danger));

        let (txt_zero, tone_zero) = format_metric_delta(Some(0.0), Some(0.0), 1, false);
        assert_eq!(txt_zero, "0");
        assert!(matches!(tone_zero, Tone::Neutral));
    }

    #[test]
    fn results_root_per_profile_uses_queued_profile_not_active() {
        let cfg = GuiConfig {
            profiles: vec![
                PortProfile {
                    name: "Port A".to_owned(),
                    mods_dir: r"D:\Ports\A\mods".to_owned(),
                    ..PortProfile::default()
                },
                PortProfile {
                    name: "Port B".to_owned(),
                    mods_dir: r"D:\Ports\B\mods".to_owned(),
                    ..PortProfile::default()
                },
            ],
            selected_profile: 1,
            ..GuiConfig::default()
        };
        let root_a = cfg.effective_results_root_for(Some(&cfg.profiles[0]));
        assert_eq!(
            root_a,
            PathBuf::from(r"D:\Ports\A\mods\VIrage\results")
        );
    }
}
