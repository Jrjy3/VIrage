// SPDX-License-Identifier: GPL-3.0-or-later
//! Native Windows `egui` / `eframe` companion runner UI (ROADMAP F3 / Issue #43).
//!
//! Compiled strictly on Windows (`#[cfg(windows)]`) so Linux CI builds stay
//! headless with zero windowing or display-server dependencies. Uses zero
//! `unsafe` code and reads no foreign process, window, or account names.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use benchflight_model::config::{OverlayMode, local_absolute_dir};
use benchflight_model::report::utc_iso8601;
use benchflight_model::route::{FlightRoute, SHIPPED_ROUTES};
use benchflight_model::settings::{self, Preset};
use benchflight_sys::background::HostSampler;
use eframe::egui;

use crate::app_state::{GuiConfig, PortProfile, RunMode};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Profiles,
    Benchmark,
    Results,
}

/// Loads native Windows system TrueType fonts from `%SystemRoot%\Fonts` so
/// `BenchFlightRunner.exe` embeds zero third-party font files (avoiding
/// `Ubuntu-font-1.0` / `OFL-1.1` licensing conflicts with GPL-3.0-or-later).
fn install_system_fonts(ctx: &egui::Context) -> Result<(), String> {
    let fonts_dir = system_root_dir().join("Fonts");
    let read_first = |names: &[&str]| -> Option<Vec<u8>> {
        for name in names {
            let path = fonts_dir.join(name);
            if let Ok(bytes) = std::fs::read(&path)
                && !bytes.is_empty()
            {
                return Some(bytes);
            }
        }
        None
    };

    let prop_bytes = read_first(&["segoeui.ttf", "arial.ttf", "tahoma.ttf"]).ok_or_else(|| {
        format!(
            "cannot load Windows system UI font (segoeui.ttf / arial.ttf / tahoma.ttf) from {}",
            fonts_dir.display()
        )
    })?;
    let mono_bytes = read_first(&["consola.ttf", "lucon.ttf", "cour.ttf"]);

    let mut defs = egui::FontDefinitions::empty();
    defs.font_data.insert(
        "win_proportional".to_owned(),
        Arc::new(egui::FontData::from_owned(prop_bytes)),
    );
    defs.families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .push("win_proportional".to_owned());

    let mono_name = if let Some(bytes) = mono_bytes {
        defs.font_data.insert(
            "win_monospace".to_owned(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        "win_monospace"
    } else {
        "win_proportional"
    };
    defs.families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push(mono_name.to_owned());

    ctx.set_fonts(defs);
    Ok(())
}

/// Live host background-load sampler running in a dedicated 1 Hz thread.
/// Automatically pauses PDH queries while a benchmark series is running so
/// `BenchFlightRunner.exe` never adds background sampler noise to measured runs.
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
            let mut sampler = HostSampler::new(Vec::new(), None);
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

struct CompanionApp {
    config_path: PathBuf,
    config: GuiConfig,
    tab: Tab,
    source_asi_path: String,
    status_line: String,
    status_is_error: bool,
    install_log: Vec<String>,
    runner: Option<SeriesRunner>,
    runner_was_active: bool,
    idle_monitor: LiveIdleMonitor,
    results: Vec<SeriesRow>,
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
    cached_target_dirty: bool,
    // Cached Tab 3 A/B comparison preview (invalidated on selection / scan change).
    cached_comparison: Option<ComparisonPreview>,
    comparison_dirty: bool,
    // Non-blocking background tasks so heavy I/O never stalls the UI thread.
    pending_scan: Option<PendingResult<(PathBuf, Vec<SeriesRow>)>>,
    pending_report: Option<PendingResult<Result<ReportOutcome, String>>>,
    pending_verify: Option<PendingResult<VerifyOutcome>>,
    // Close confirmation modal when a benchmark series is still running.
    confirm_close_modal: bool,
    allow_close_while_running: bool,
}

impl CompanionApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Result<Self, String> {
        install_system_fonts(&cc.egui_ctx)?;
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

        let (status_line, status_is_error) = match load_warn {
            Some(w) => (w, true),
            None => (
                format!(
                    "Loaded {} ({} profile(s)); scanning results in background...",
                    config_path.file_name().and_then(|n| n.to_str()).unwrap_or("benchflight_gui.json"),
                    config.profiles.len(),
                ),
                false,
            ),
        };

        let mut app = Self {
            config_path,
            config,
            tab: Tab::Benchmark,
            source_asi_path,
            status_line,
            status_is_error,
            install_log: Vec::new(),
            runner: None,
            runner_was_active: false,
            idle_monitor: LiveIdleMonitor::start(),
            results: Vec::new(),
            external_folder_input: String::new(),
            verify_detail_title: String::new(),
            verify_detail_text: String::new(),
            verify_detail_ok: None,
            last_report_path: None,
            dirty: false,
            cached_target_key: (String::new(), String::new()),
            cached_target_safety: Err("mods folder path is empty".to_owned()),
            cached_backups: Vec::new(),
            cached_target_dirty: true,
            cached_comparison: None,
            comparison_dirty: false,
            pending_scan: None,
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

    fn save_config(&mut self) {
        match self.config.save(&self.config_path) {
            Ok(()) => {
                self.dirty = false;
                self.set_ok(format!("Saved {}", self.config_path.display()));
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
            self.set_ok(format!("Scanned {}: {count} series folder(s)", root.display()));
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
                        "Wrote {} ({}/{} verified, {} series problem(s))",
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
        self.cached_target_key = key;
        self.cached_target_dirty = false;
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
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let trimmed = s.trim_matches('_');
        if trimmed.is_empty() {
            "run".to_owned()
        } else {
            trimmed.chars().take(32).collect()
        }
    }

    fn make_series_dir(&self) -> Result<PathBuf, String> {
        let root = self.config.effective_results_root();
        let abs_root = std::path::absolute(&root)
            .map_err(|e| format!("cannot resolve results folder {}: {e}", root.display()))?;
        let profile_slug = self
            .config
            .active_profile()
            .map_or_else(|| "port".to_owned(), |p| Self::sanitize_slug(&p.name));
        let route_stem = Path::new(self.config.settings.route.trim())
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

    fn ui_header(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("BenchFlight × VIrage");
            ui.label(format!("v{}", env!("CARGO_PKG_VERSION")));
            ui.separator();
            ui.selectable_value(&mut self.tab, Tab::Profiles, "1. Profiles & Install");
            ui.selectable_value(&mut self.tab, Tab::Benchmark, "2. Benchmark & Run");
            ui.selectable_value(&mut self.tab, Tab::Results, "3. Results & A/B Compare");

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let theme_label = if self.config.dark_mode { "Light" } else { "Dark" };
                if ui.button(theme_label).clicked() {
                    self.config.dark_mode = !self.config.dark_mode;
                    apply_theme(ctx, self.config.dark_mode);
                    self.dirty = true;
                }
                let save_label = if self.dirty { "Save Config *" } else { "Save Config" };
                if ui.button(save_label).clicked() {
                    self.save_config();
                }
            });
        });
    }

    fn ui_profiles_tab(&mut self, ui: &mut egui::Ui) {
        ui.columns(2, |cols| {
            // Left column: profile selector & list
            cols[0].heading("Port Profiles");
            cols[0].horizontal(|ui| {
                if ui.button("+ Add Profile").clicked() {
                    let n = self.config.profiles.len() + 1;
                    self.config.profiles.push(PortProfile {
                        name: format!("Port {n}"),
                        ..PortProfile::default()
                    });
                    self.config.selected_profile = self.config.profiles.len() - 1;
                    self.dirty = true;
                }
                if ui.button("Duplicate").clicked()
                    && let Some(cur) = self.config.active_profile().cloned()
                {
                    let mut copy = cur;
                    copy.name = format!("{} (copy)", copy.name);
                    self.config.profiles.push(copy);
                    self.config.selected_profile = self.config.profiles.len() - 1;
                    self.dirty = true;
                }
                let can_del = self.config.profiles.len() > 1;
                if cols_button_enabled(ui, "Delete", can_del) {
                    self.config.profiles.remove(self.config.selected_profile);
                    if self.config.selected_profile >= self.config.profiles.len() {
                        self.config.selected_profile = self.config.profiles.len().saturating_sub(1);
                    }
                    self.dirty = true;
                }
            });
            cols[0].separator();
            egui::ScrollArea::vertical()
                .id_salt("profiles_list")
                .max_height(260.0)
                .show(&mut cols[0], |ui| {
                    for idx in 0..self.config.profiles.len() {
                        let selected = idx == self.config.selected_profile;
                        let title = format!(
                            "{}  [{}]",
                            self.config.profiles[idx].name,
                            if self.config.profiles[idx].mods_dir.trim().is_empty() {
                                "no mods folder"
                            } else {
                                "configured"
                            }
                        );
                        if ui.selectable_label(selected, title).clicked() {
                            self.config.selected_profile = idx;
                            self.dirty = true;
                        }
                    }
                });

            cols[0].separator();
            cols[0].heading("Mod Source Binary");
            cols[0].label("Packaged BenchFlight.asi (auto-detected next to BenchFlightRunner.exe):");
            if cols[0]
                .add(egui::TextEdit::singleline(&mut self.source_asi_path).desired_width(f32::INFINITY))
                .changed()
            {
                // user override
            }
            if !self.install_log.is_empty() {
                cols[0].separator();
                cols[0].label("Install / Backup Log:");
                egui::ScrollArea::vertical()
                    .id_salt("install_log")
                    .max_height(160.0)
                    .show(&mut cols[0], |ui| {
                        for line in &self.install_log {
                            ui.monospace(line);
                        }
                    });
            }

            // Right column: active profile editor + non-destructive install controls
            cols[1].heading("Selected Profile");
            let mut changed = false;
            let (mods_dir_snapshot, game_dir_snapshot) = {
                let p = self.config.active_profile_mut();
                egui::Grid::new("profile_edit_grid")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .show(&mut cols[1], |ui| {
                        ui.label("Profile Name:");
                        changed |= ui
                            .add(egui::TextEdit::singleline(&mut p.name).desired_width(360.0))
                            .changed();
                        ui.end_row();

                        ui.label("Port Executable:");
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut p.port_exe)
                                    .hint_text(r"D:\Ports\Legend\Legend.exe")
                                    .desired_width(360.0),
                            )
                            .changed();
                        ui.end_row();

                        ui.label("Port Mods Folder:");
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut p.mods_dir)
                                    .hint_text(r"D:\Ports\Legend\mods")
                                    .desired_width(360.0),
                            )
                            .changed();
                        ui.end_row();

                        ui.label("Game Folder (read-only):");
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut p.game_dir)
                                    .hint_text(r"Optional: protected read-only game directory")
                                    .desired_width(360.0),
                            )
                            .changed();
                        ui.end_row();

                        ui.label("Extra Launch Args:");
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut p.extra_args)
                                    .hint_text("Optional port flags (quotes supported)")
                                    .desired_width(360.0),
                            )
                            .changed();
                        ui.end_row();

                        ui.label("Default Run Label:");
                        changed |= ui
                            .add(
                                egui::TextEdit::singleline(&mut p.label)
                                    .hint_text("e.g. legend-dlss-q")
                                    .desired_width(360.0),
                            )
                            .changed();
                        ui.end_row();
                    });
                (p.mods_dir.clone(), p.game_dir.clone())
            };
            if changed {
                self.dirty = true;
            }

            cols[1].add_space(8.0);
            self.refresh_target_cache_if_needed(&mods_dir_snapshot, &game_dir_snapshot);
            let mods_path = PathBuf::from(mods_dir_snapshot.trim());
            let game_opt = (!game_dir_snapshot.trim().is_empty())
                .then(|| PathBuf::from(game_dir_snapshot.trim()));
            match &self.cached_target_safety {
                Ok(()) => {
                    cols[1].colored_label(
                        egui::Color32::from_rgb(70, 200, 110),
                        "Target safety check: OK (outside read-only game folder)",
                    );
                }
                Err(why) => {
                    cols[1].colored_label(
                        egui::Color32::from_rgb(235, 90, 90),
                        format!("Target safety check: {why}"),
                    );
                }
            }

            let backup_count = self.cached_backups.len();
            cols[1].label(format!(
                "Existing BenchFlight.ini backups in mods folder: {backup_count}"
            ));

            cols[1].add_space(10.0);
            cols[1].horizontal_wrapped(|ui| {
                if ui
                    .button("Install / Update Mod + Routes + INI (with backup)")
                    .clicked()
                {
                    let src = PathBuf::from(self.source_asi_path.trim());
                    let ini_cfg = self.config.settings.to_config();
                    let tag = Self::timestamp_slug();
                    match install_mod(&src, &mods_path, game_opt.as_deref(), &ini_cfg, &tag) {
                        Ok(rep) => {
                            let bak_note = rep.backup_path.as_ref().map_or_else(
                                || "no new backup needed".to_owned(),
                                |b| format!("backed up prior INI to {}", b.display()),
                            );
                            let line = format!(
                                "Installed {} ({} routes, sha256 {}..., {bak_note})",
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

                if cols_button_enabled(ui, "Restore Original / Latest INI Backup", backup_count > 0) {
                    match restore_latest_ini_backup(&mods_path, game_opt.as_deref()) {
                        Ok(restored) => {
                            let msg = format!("Restored BenchFlight.ini from {}", restored.display());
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

                if ui.button("Uninstall Mod (keep results)").clicked() {
                    match uninstall_mod(&mods_path, game_opt.as_deref(), true) {
                        Ok(rep) => {
                            let msg = format!(
                                "Uninstalled: asi_removed={}, routes_removed={}, ini_restored={}, ini_removed={}",
                                rep.removed_asi,
                                rep.removed_routes,
                                rep.restored_backup.is_some(),
                                rep.removed_ini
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
            });
        });
    }

    fn ui_benchmark_tab(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let is_running = self.runner.as_ref().is_some_and(|r| r.snapshot().running);

        ui.columns(2, |cols| {
            // Left: benchmark configuration
            cols[0].heading("Series Configuration");

            let active_name = self
                .config
                .active_profile()
                .map_or_else(|| "(none)".to_owned(), |p| p.name.clone());
            cols[0].horizontal(|ui| {
                ui.label("Active Profile:");
                egui::ComboBox::from_id_salt("bench_profile_select")
                    .selected_text(&active_name)
                    .show_ui(ui, |ui| {
                        for idx in 0..self.config.profiles.len() {
                            let label = self.config.profiles[idx].name.clone();
                            if ui
                                .selectable_value(&mut self.config.selected_profile, idx, label)
                                .changed()
                            {
                                changed = true;
                            }
                        }
                    });
            });

            egui::Grid::new("bench_settings_grid")
                .num_columns(2)
                .spacing([10.0, 6.0])
                .show(&mut cols[0], |ui| {
                    ui.label("Route:");
                    egui::ComboBox::from_id_salt("route_select")
                        .selected_text(&self.config.settings.route)
                        .width(280.0)
                        .show_ui(ui, |ui| {
                            for (file, text) in SHIPPED_ROUTES {
                                let val = format!(r"routes\{file}");
                                let desc = FlightRoute::parse(text).map_or_else(
                                    |_| (*file).to_owned(),
                                    |r| format!("{file} ({}, {:.0}s)", r.mode_name(), r.duration_s),
                                );
                                if ui
                                    .selectable_value(&mut self.config.settings.route, val, desc)
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Settings Preset:");
                    egui::ComboBox::from_id_salt("preset_select")
                        .selected_text(self.config.settings.preset.key())
                        .show_ui(ui, |ui| {
                            for p in Preset::ALL {
                                if ui
                                    .selectable_value(&mut self.config.settings.preset, p, p.key())
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Measured Runs:");
                    changed |= ui
                        .add(egui::DragValue::new(&mut self.config.settings.measured_runs).range(1..=100))
                        .changed();
                    ui.end_row();

                    ui.label("Prewarm:");
                    changed |= ui
                        .checkbox(
                            &mut self.config.settings.prewarm_first,
                            "1 prewarm run first, not measured",
                        )
                        .changed();
                    ui.end_row();

                    ui.label("Pause Between Runs (s):");
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut self.config.settings.between_runs_pause_s)
                                .range(0.0..=600.0)
                                .speed(0.5),
                        )
                        .changed();
                    ui.end_row();

                    ui.label("Live Overlay:");
                    egui::ComboBox::from_id_salt("overlay_select")
                        .selected_text(self.config.settings.overlay.key())
                        .show_ui(ui, |ui| {
                            for m in [OverlayMode::On, OverlayMode::BetweenRuns, OverlayMode::Off] {
                                if ui
                                    .selectable_value(&mut self.config.settings.overlay, m, m.key())
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Verification Snapshots:");
                    changed |= ui
                        .checkbox(
                            &mut self.config.settings.proof_screenshots,
                            "Post-run verification snapshots (non-invasive, no DXGI hook)",
                        )
                        .changed();
                    ui.end_row();

                    ui.label("Streaming Pause Policy:");
                    ui.horizontal(|ui| {
                        changed |= ui
                            .checkbox(&mut self.config.settings.strict_sys_pause, "Strict")
                            .changed();
                        ui.label("Max ms:");
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut self.config.settings.max_streaming_pause_ms)
                                    .range(0.0..=60_000.0)
                                    .speed(50.0),
                            )
                            .changed();
                    });
                    ui.end_row();

                    ui.label("Run Label Override:");
                    changed |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.config.settings.label)
                                .hint_text("Optional tag (e.g. driver-572.16)")
                                .desired_width(240.0),
                        )
                        .changed();
                    ui.end_row();
                });

            cols[0].separator();
            cols[0].label("Process Orchestration Mode:");
            for mode in RunMode::ALL {
                if cols[0]
                    .radio_value(&mut self.config.settings.run_mode, mode, mode.label())
                    .changed()
                {
                    changed = true;
                }
            }

            cols[0].add_space(6.0);
            cols[0].small("Note: BenchFlight never mutates the title's graphics settings; preset only governs the comparability seal.");

            // Right: Live Host Idle Check + Plan Preview + Launch/Cancel
            cols[1].heading("Host Idle Check (Numbers Only)");
            let idle_args = self.idle_args();
            let mut host_is_busy = false;
            let mut idle_waiting = false;
            if is_running {
                cols[1].label("Host sampler paused while benchmark runs (zero PDH overhead).");
            } else {
                match self.idle_monitor.latest() {
                    None => {
                        cols[1].label("Sampling host CPU / GPU / RAM counters...");
                        // Fail closed when `block_launch_when_busy` is enabled until the first sample arrives.
                        host_is_busy = true;
                        idle_waiting = true;
                    }
                    Some(Err(e)) => {
                        cols[1].colored_label(
                            egui::Color32::from_rgb(235, 160, 60),
                            format!("Counter error: {e}"),
                        );
                        host_is_busy = true;
                    }
                    Some(Ok(sample)) => {
                        let (idle, reasons) = evaluate_idle(&sample, &idle_args);
                        host_is_busy = !idle;
                        if idle {
                            cols[1].colored_label(
                                egui::Color32::from_rgb(70, 200, 110),
                                "Host status: IDLE (clean background)",
                            );
                        } else {
                            cols[1].colored_label(
                                egui::Color32::from_rgb(235, 90, 90),
                                format!("Host status: BUSY ({})", reasons.join(", ")),
                            );
                        }
                        let gpu_txt = sample
                            .background_gpu_pct
                            .map_or_else(|| sample.gpu_status.clone(), |v| format!("{v:.1}%"));
                        let vram_txt = sample
                            .vram_other_mib
                            .map_or_else(|| sample.vram_status.clone(), |v| format!("{v:.0} MiB"));
                        cols[1].monospace(format!(
                            "BG CPU: {:.1}% | BG GPU: {} | BG VRAM: {}\nAvail RAM: {:.0} / {:.0} MiB | Processes: {}",
                            sample.background_cpu_pct,
                            gpu_txt,
                            vram_txt,
                            sample.ram_available_mib,
                            sample.ram_total_mib,
                            sample.process_count
                        ));
                    }
                }
            }
            cols[1].horizontal(|ui| {
                ui.label("Max CPU %:");
                changed |= ui
                    .add(egui::DragValue::new(&mut self.config.idle_limits.max_cpu_pct).range(0.0..=100.0).speed(0.5))
                    .changed();
                ui.label("Max GPU %:");
                changed |= ui
                    .add(egui::DragValue::new(&mut self.config.idle_limits.max_gpu_pct).range(0.0..=100.0).speed(0.5))
                    .changed();
                changed |= ui
                    .checkbox(
                        &mut self.config.idle_limits.block_launch_when_busy,
                        "Block launch if busy",
                    )
                    .changed();
            });

            cols[1].separator();
            cols[1].heading("Launch Plan Preview");
            if let Some(profile) = self.config.active_profile().cloned() {
                let preview_dir = self.make_series_dir().unwrap_or_else(|_| PathBuf::from(r"C:\series"));
                match build_launch_plan(&profile, &self.config.settings, &preview_dir) {
                    Ok(steps) => {
                        for (i, st) in steps.iter().enumerate() {
                            cols[1].monospace(format!("{}. {}", i + 1, st.label));
                        }
                    }
                    Err(e) => {
                        cols[1].colored_label(egui::Color32::from_rgb(235, 160, 60), e);
                    }
                }
            }

            cols[1].add_space(8.0);
            cols[1].horizontal(|ui| {
                if cols_button_enabled(ui, "Start Benchmark Series", !is_running) {
                    if self.config.idle_limits.block_launch_when_busy && host_is_busy {
                        if idle_waiting {
                            self.set_err("Launch blocked: waiting for initial host idle counter sample");
                        } else {
                            self.set_err("Launch blocked: host background load is above idle thresholds");
                        }
                    } else if let Some(profile) = self.config.active_profile().cloned() {
                        match self.make_series_dir().and_then(|dir| {
                            build_launch_plan(&profile, &self.config.settings, &dir)
                                .map(|steps| (dir, steps))
                        }) {
                            Ok((dir, steps)) => {
                                let count = steps.len();
                                let pause = self.config.settings.between_runs_pause_s;
                                self.runner = Some(SeriesRunner::start(steps, dir.clone(), pause));
                                self.runner_was_active = true;
                                self.set_ok(format!(
                                    "Started {count}-step series -> {}",
                                    dir.display()
                                ));
                            }
                            Err(e) => self.set_err(e),
                        }
                    }
                }
                if cols_button_enabled(ui, "Cancel Active Run", is_running)
                    && let Some(r) = &self.runner
                {
                    r.request_cancel();
                    self.set_err("Cancellation requested...");
                }
            });

            if let Some(r) = &self.runner {
                let snap = r.snapshot();
                cols[1].separator();
                cols[1].label(format!(
                    "Execution Progress: step {} / {} ({})",
                    snap.current_step,
                    snap.total_steps,
                    if snap.running {
                        "running"
                    } else if snap.cancelled {
                        "cancelled"
                    } else if snap.finished_ok == Some(true) {
                        "finished OK"
                    } else {
                        "finished with errors"
                    }
                ));
                egui::ScrollArea::vertical()
                    .id_salt("run_exec_log")
                    .max_height(180.0)
                    .stick_to_bottom(true)
                    .show(&mut cols[1], |ui| {
                        for line in &snap.log {
                            ui.monospace(line);
                        }
                    });
            }
        });

        if changed {
            self.dirty = true;
        }
    }

    fn ui_results_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Results Root:");
            let hint = self.config.effective_results_root().to_string_lossy().into_owned();
            if ui
                .add(
                    egui::TextEdit::singleline(&mut self.config.results_root)
                        .hint_text(hint)
                        .desired_width(360.0),
                )
                .changed()
            {
                self.dirty = true;
            }
            let scan_busy = self.pending_scan.is_some();
            if cols_button_enabled(ui, if scan_busy { "Scanning..." } else { "Scan Results" }, !scan_busy) {
                self.set_ok("Scanning results folder in background...");
                self.start_results_scan();
            }
            if ui.button("Open Folder").clicked() {
                let root = self.config.effective_results_root();
                if let Err(e) = open_in_explorer(&root) {
                    self.set_err(e);
                }
            }
        });

        ui.horizontal(|ui| {
            ui.label("Add External Series Folder:");
            ui.add(
                egui::TextEdit::singleline(&mut self.external_folder_input)
                    .hint_text(r"Paste any series folder path to compare A/B")
                    .desired_width(360.0),
            );
            if ui.button("+ Add to Table").clicked() {
                let p = PathBuf::from(self.external_folder_input.trim());
                if let Some(mut row) = inspect_series_folder(&p) {
                    row.selected = true;
                    if !self.results.iter().any(|r| r.dir == row.dir) {
                        self.results.insert(0, row);
                    }
                    self.comparison_dirty = true;
                    self.external_folder_input.clear();
                    self.set_ok(format!("Added {}", p.display()));
                } else {
                    self.set_err(format!("No run documents found in {}", p.display()));
                }
            }
        });

        ui.separator();

        // Action buttons over selected rows
        let selected_dirs: Vec<PathBuf> = self
            .results
            .iter()
            .filter(|r| r.selected)
            .map(|r| r.dir.clone())
            .collect();
        let report_busy = self.pending_report.is_some();
        let verify_busy = self.pending_verify.is_some();

        ui.horizontal(|ui| {
            if cols_button_enabled(
                ui,
                &if report_busy {
                    "Building report.html...".to_owned()
                } else {
                    format!("Build & Open report.html ({} selected)", selected_dirs.len())
                },
                !selected_dirs.is_empty() && !report_busy,
            ) {
                let out = if selected_dirs.len() == 1 {
                    selected_dirs[0].join("report.html")
                } else {
                    self.config
                        .effective_results_root()
                        .join(format!("ab_report_{}.html", Self::timestamp_slug()))
                };
                // Refuse UNC / non-local output paths BEFORE writing report.html.
                match verified_local_path(&out) {
                    Ok(safe_out) => {
                        let dirs_bg = selected_dirs.clone();
                        let slot: PendingResult<Result<ReportOutcome, String>> = Arc::new(Mutex::new(None));
                        let slot_bg = Arc::clone(&slot);
                        thread::spawn(move || {
                            let res = generate_report_for_folders(&dirs_bg, &safe_out);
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

            if cols_button_enabled(
                ui,
                if verify_busy { "Verifying..." } else { "Verify First Selected" },
                !selected_dirs.is_empty() && !verify_busy,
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
                && ui.button("Open Last Report").clicked()
                && let Err(e) = open_file_default(&last)
            {
                self.set_err(e);
            }

            if ui.button("Select None").clicked() {
                for r in &mut self.results {
                    r.selected = false;
                }
                self.comparison_dirty = true;
            }
        });

        ui.add_space(6.0);

        // Results table
        egui::ScrollArea::vertical()
            .id_salt("results_table_scroll")
            .max_height(260.0)
            .show(ui, |ui| {
                egui::Grid::new("results_table_grid")
                    .striped(true)
                    .spacing([12.0, 4.0])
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
                            "Upscalers",
                            "Story Intro",
                            "Verify",
                        ] {
                            ui.strong(h);
                        }
                        ui.end_row();

                        for row in &mut self.results {
                            if ui.checkbox(&mut row.selected, "").changed() {
                                self.comparison_dirty = true;
                            }
                            ui.label(&row.name);
                            ui.label(&row.route);
                            let pre = if row.has_prewarm { "+P" } else { "" };
                            ui.monospace(format!("{}/{}{pre}", row.valid_runs, row.measured_runs));
                            ui.monospace(
                                row.avg_fps
                                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1}")),
                            );
                            ui.monospace(
                                row.low_1pct_fps
                                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.1}")),
                            );
                            ui.monospace(
                                row.p99_ms
                                    .map_or_else(|| "—".to_owned(), |v| format!("{v:.2}")),
                            );
                            ui.label(&row.seal);
                            ui.label(&row.upscalers);
                            if row.story_intro_running {
                                ui.colored_label(
                                    egui::Color32::from_rgb(235, 90, 90),
                                    &row.story_intro,
                                );
                            } else {
                                ui.label(&row.story_intro);
                            }
                            if row.all_passed {
                                ui.colored_label(
                                    egui::Color32::from_rgb(70, 200, 110),
                                    format!("PASS ({}/{})", row.verified_runs, row.total_runs),
                                );
                            } else {
                                ui.colored_label(
                                    egui::Color32::from_rgb(235, 90, 90),
                                    format!(
                                        "FAIL ({}/{}, {} err)",
                                        row.verified_runs,
                                        row.total_runs,
                                        row.series_problems.len()
                                    ),
                                );
                            }
                            ui.end_row();
                        }
                    });
            });

        // Live A/B settings diff preview (cached; recomputed only on selection/scan change).
        if self.comparison_dirty {
            self.cached_comparison = compare_selected_settings(&self.results);
            self.comparison_dirty = false;
        }
        if let Some(cmp) = &self.cached_comparison {
            ui.separator();
            ui.heading(format!("Live A/B Settings Diff ({})", cmp.sides.join(" vs ")));
            let color = if cmp.verdict == settings::FAIR_MATCH {
                egui::Color32::from_rgb(70, 200, 110)
            } else if cmp.verdict == settings::MISMATCH {
                egui::Color32::from_rgb(235, 90, 90)
            } else {
                egui::Color32::from_rgb(235, 180, 60)
            };
            ui.colored_label(color, &cmp.verdict);
            for w in &cmp.warnings {
                ui.colored_label(egui::Color32::from_rgb(235, 160, 60), format!("Warning: {w}"));
            }
            if !cmp.differences.is_empty() {
                egui::ScrollArea::vertical()
                    .id_salt("settings_diff_scroll")
                    .max_height(130.0)
                    .show(ui, |ui| {
                        egui::Grid::new("settings_diff_grid")
                            .striped(true)
                            .spacing([12.0, 3.0])
                            .show(ui, |ui| {
                                ui.strong("Setting");
                                for side in &cmp.sides {
                                    ui.strong(side);
                                }
                                ui.end_row();
                                for diff in &cmp.differences {
                                    ui.monospace(&diff.setting);
                                    for val in &diff.values {
                                        ui.monospace(val);
                                    }
                                    ui.end_row();
                                }
                            });
                    });
            }
            for u in &cmp.unknown {
                ui.small(format!("Settings note: {u}"));
            }
        }

        if !self.verify_detail_text.is_empty() {
            ui.separator();
            let badge = match self.verify_detail_ok {
                Some(true) => "PASS",
                Some(false) => "FAIL",
                None => "",
            };
            ui.label(format!("Verification Detail ({badge}): {}", self.verify_detail_title));
            egui::ScrollArea::vertical()
                .id_salt("verify_detail_scroll")
                .max_height(140.0)
                .show(ui, |ui| {
                    ui.monospace(&self.verify_detail_text);
                });
        }
    }
}

impl eframe::App for CompanionApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background_tasks();

        let is_running = self.runner.as_ref().is_some_and(|r| r.snapshot().running);
        // Pause PDH sampling while a benchmark series is running so we add zero
        // background counter noise to the game's measurement.
        self.idle_monitor.set_paused(is_running);

        // Refresh results automatically in the background when a run completes.
        if self.runner_was_active && !is_running {
            self.runner_was_active = false;
            self.confirm_close_modal = false;
            self.start_results_scan();
        }

        // Ask for confirmation before terminating an active benchmark series on `[X]`.
        if ctx.input(|i| i.viewport().close_requested())
            && is_running
            && !self.allow_close_while_running
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_close_modal = true;
        }

        // Fast poll while background UI tasks finish; slow 0.5 Hz cadence while
        // the game is actively benchmarking to keep OpenGL submissions minimal.
        let bg_task_active =
            self.pending_scan.is_some() || self.pending_report.is_some() || self.pending_verify.is_some();
        let repaint_interval = if bg_task_active {
            Duration::from_millis(100)
        } else if is_running {
            Duration::from_millis(2000)
        } else {
            Duration::from_millis(500)
        };
        ctx.request_repaint_after(repaint_interval);

        egui::TopBottomPanel::top("bf_header").show(ctx, |ui| {
            self.ui_header(ctx, ui);
        });

        egui::TopBottomPanel::bottom("bf_status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let color = if self.status_is_error {
                    egui::Color32::from_rgb(235, 90, 90)
                } else {
                    egui::Color32::from_rgb(120, 210, 140)
                };
                ui.colored_label(color, &self.status_line);
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Profiles => self.ui_profiles_tab(ui),
            Tab::Benchmark => self.ui_benchmark_tab(ui),
            Tab::Results => self.ui_results_tab(ui),
        });

        if self.confirm_close_modal {
            egui::Window::new("Benchmark Running — Confirm Exit")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label("A benchmark series is currently running.");
                    ui.label("Closing now will terminate the active game process and abort the series.");
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Keep Running").clicked() {
                            self.confirm_close_modal = false;
                        }
                        if ui.button("Abort Run & Exit").clicked() {
                            if let Some(r) = &self.runner {
                                r.request_cancel();
                            }
                            self.allow_close_while_running = true;
                            self.confirm_close_modal = false;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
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

fn apply_theme(ctx: &egui::Context, dark: bool) {
    ctx.set_visuals(if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    });
}

fn cols_button_enabled(ui: &mut egui::Ui, label: &str, enabled: bool) -> bool {
    ui.add_enabled(enabled, egui::Button::new(label)).clicked()
}

fn system_root_dir() -> PathBuf {
    std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// Full path to `%SystemRoot%\explorer.exe` so the current directory is never
/// searched when opening a local report or results folder.
fn system_explorer_exe() -> PathBuf {
    system_root_dir().join("explorer.exe")
}

/// Validates and resolves `path` to an absolute local drive path (refusing
/// UNC network paths, switches starting with `/`, and `..` traversal).
fn verified_local_path(path: &Path) -> Result<PathBuf, String> {
    let abs = std::path::absolute(path)
        .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
    let s = abs.to_string_lossy();
    local_absolute_dir(&s)
        .ok_or_else(|| format!("refused non-local or unsafe path: {}", abs.display()))
}

/// Opens a generated local `report.html` in the system default browser via
/// `%SystemRoot%\explorer.exe` (no `cmd.exe`, no `rundll32.exe`, no CWD search).
fn open_file_default(path: &Path) -> Result<(), String> {
    let abs = verified_local_path(path)?;
    if !abs.is_file() {
        return Err(format!("report file not found: {}", abs.display()));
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

/// Launches the native Windows `egui` companion window.
pub fn run_gui() -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("BenchFlight × VIrage — Companion Runner")
            .with_inner_size([1140.0, 740.0])
            .with_min_inner_size([880.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "BenchFlight × VIrage — Companion Runner",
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
        install_system_fonts(&ctx).expect("Windows system fonts must load cleanly");
    }
}
