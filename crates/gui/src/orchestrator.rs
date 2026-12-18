// SPDX-License-Identifier: GPL-3.0-or-later
//! Multi-process series orchestration: builds exact `BENCHFLIGHT_*` launch
//! plans for `SameSession`, `RestartAfterPrewarm`, and `FreshProcessPerRun`
//! (ROADMAP F2 / F2b / F3) and executes them on a cancellable background thread.

#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use benchflight_model::config::local_absolute_dir;

use crate::app_state::{PortProfile, RunMode, RunSettings, sanitize_label};

/// One port process invocation inside a benchmark series.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchStep {
    pub label: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub working_dir: Option<PathBuf>,
    pub env: Vec<(String, String)>,
}

/// Splits an extra-arguments string into argv tokens with simple double-quote
/// support (no shell interpolation).
pub fn split_args(cmdline: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut token_started = false;
    for ch in cmdline.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                token_started = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if token_started {
                    out.push(std::mem::take(&mut cur));
                    token_started = false;
                }
            }
            c => {
                cur.push(c);
                token_started = true;
            }
        }
    }
    if in_quotes {
        return Err("unclosed double quote in extra arguments".to_owned());
    }
    if token_started {
        out.push(cur);
    }
    Ok(out)
}

/// Builds the ordered list of port launches for `profile` + `settings`,
/// writing all runs into `series_dir`.
///
/// Every generated `env` list is guaranteed to match `Config::apply_env`
/// without warnings.
pub fn build_launch_plan(
    profile: &PortProfile,
    settings: &RunSettings,
    series_dir: &Path,
) -> Result<Vec<LaunchStep>, String> {
    if profile.port_exe.trim().is_empty() {
        return Err("port executable path is empty".to_owned());
    }
    if !(1..=100).contains(&settings.measured_runs) {
        return Err("measured_runs must be between 1 and 100".to_owned());
    }
    if series_dir.as_os_str().is_empty() || series_dir.to_string_lossy().trim().is_empty() {
        return Err("series output folder is empty".to_owned());
    }
    let route_trimmed = settings.route.trim();
    if route_trimmed.is_empty() || route_trimmed.contains(['\r', '\n']) {
        return Err("route path is empty or contains invalid line breaks".to_owned());
    }
    {
        let mut probe = benchflight_model::config::Config::default();
        if !probe.apply("route", route_trimmed) {
            return Err(format!(
                "invalid route path '{route_trimmed}': must be a relative path under mods/ without `..`"
            ));
        }
    }
    let series_str = series_dir.to_string_lossy();
    if local_absolute_dir(&series_str).is_none() {
        return Err(
            "series output folder must be a local drive absolute path (e.g. D:\\Results\\s1) without `..` or network paths"
                .to_owned(),
        );
    }
    let extra = split_args(&profile.extra_args)?;
    let program = PathBuf::from(profile.port_exe.trim());
    let working_dir = program
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf);

    let effective_label = match (sanitize_label(&profile.label), sanitize_label(&settings.label)) {
        (p, s) if p.is_empty() => s,
        (p, s) if s.is_empty() => p,
        (p, s) if p == s => p,
        (p, s) => sanitize_label(&format!("{p}-{s}")),
    };

    let pause_s = if settings.between_runs_pause_s.is_finite() {
        settings.between_runs_pause_s.clamp(0.0, 600.0)
    } else {
        5.0
    };
    let max_stream_ms = if settings.max_streaming_pause_ms.is_finite() {
        settings.max_streaming_pause_ms.clamp(0.0, 60_000.0)
    } else {
        2000.0
    };

    let base_env = |runs: u32, warmup: u32, first_index: u32| -> Vec<(String, String)> {
        let mut env = vec![
            ("BENCHFLIGHT_AUTO".to_owned(), "1".to_owned()),
            ("BENCHFLIGHT_EXIT".to_owned(), "1".to_owned()),
            ("BENCHFLIGHT_ROUTE".to_owned(), settings.route.trim().to_owned()),
            ("BENCHFLIGHT_PRESET".to_owned(), settings.preset.key().to_owned()),
            ("BENCHFLIGHT_OVERLAY".to_owned(), settings.overlay.key().to_owned()),
            (
                "BENCHFLIGHT_SNAPSHOTS".to_owned(),
                if settings.proof_screenshots { "true" } else { "false" }.to_owned(),
            ),
            (
                "BENCHFLIGHT_STRICT_SYS_PAUSE".to_owned(),
                if settings.strict_sys_pause { "true" } else { "false" }.to_owned(),
            ),
            (
                "BENCHFLIGHT_MAX_STREAMING_PAUSE_MS".to_owned(),
                format!("{max_stream_ms:.1}"),
            ),
            (
                "BENCHFLIGHT_BETWEEN_RUNS_PAUSE_S".to_owned(),
                format!("{pause_s:.1}"),
            ),
            (
                "BENCHFLIGHT_SERIES_DIR".to_owned(),
                series_dir.to_string_lossy().into_owned(),
            ),
            (
                "BENCHFLIGHT_SERIES_RUNS".to_owned(),
                settings.measured_runs.to_string(),
            ),
            ("BENCHFLIGHT_RUNS".to_owned(), runs.to_string()),
            ("BENCHFLIGHT_WARMUP_RUNS".to_owned(), warmup.to_string()),
            ("BENCHFLIGHT_RUN_INDEX".to_owned(), first_index.to_string()),
        ];
        if !effective_label.is_empty() {
            env.push(("BENCHFLIGHT_LABEL".to_owned(), effective_label.clone()));
        }
        env
    };

    let mk = |label: String, runs: u32, warmup: u32, first_index: u32| LaunchStep {
        label,
        program: program.clone(),
        args: extra.clone(),
        working_dir: working_dir.clone(),
        env: base_env(runs, warmup, first_index),
    };

    let n = settings.measured_runs;
    let mut steps = Vec::new();
    match settings.run_mode {
        RunMode::SameSession => {
            let w = u32::from(settings.prewarm_first);
            let title = if settings.prewarm_first {
                format!("Same session: prewarm + {n} measured run(s)")
            } else {
                format!("Same session: {n} measured run(s)")
            };
            steps.push(mk(title, n, w, 1));
        }
        RunMode::RestartAfterPrewarm => {
            if settings.prewarm_first {
                steps.push(mk("Prewarm process (not measured, warms cache)".to_owned(), 0, 1, 1));
            }
            steps.push(mk(
                format!("Measured session: {n} run(s) after restart"),
                n,
                0,
                1,
            ));
        }
        RunMode::FreshProcessPerRun => {
            if settings.prewarm_first {
                steps.push(mk("Prewarm process (not measured, warms cache)".to_owned(), 0, 1, 1));
            }
            for idx in 1..=n {
                steps.push(mk(format!("Fresh process: measured run {idx} / {n}"), 1, 0, idx));
            }
        }
    }
    Ok(steps)
}

/// Live snapshot of an executing or finished multi-step run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionSnapshot {
    pub running: bool,
    pub finished_ok: Option<bool>,
    pub cancelled: bool,
    pub current_step: usize,
    pub total_steps: usize,
    pub series_dir: PathBuf,
    pub log: Vec<String>,
}

/// Handle to an active background series runner.
pub struct SeriesRunner {
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<ExecutionSnapshot>>,
    join: Option<thread::JoinHandle<()>>,
}

impl SeriesRunner {
    /// Starts executing `steps` sequentially on a background thread.
    pub fn start(steps: Vec<LaunchStep>, series_dir: PathBuf, pause_between_s: f64) -> Self {
        let total = steps.len();
        let cancel = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(ExecutionSnapshot {
            running: true,
            finished_ok: None,
            cancelled: false,
            current_step: 0,
            total_steps: total,
            series_dir: series_dir.clone(),
            log: vec![format!(
                "Starting {total} step(s) into {}",
                series_dir.display()
            )],
        }));

        let cancel_bg = Arc::clone(&cancel);
        let state_bg = Arc::clone(&state);
        let safe_pause_s = if pause_between_s.is_finite() {
            pause_between_s.clamp(0.0, 600.0)
        } else {
            0.0
        };
        let pause = Duration::from_secs_f64(safe_pause_s);

        let join = thread::spawn(move || {
            let push_log = |msg: String| {
                if let Ok(mut s) = state_bg.lock() {
                    s.log.push(msg);
                }
            };

            if let Err(e) = std::fs::create_dir_all(&series_dir) {
                push_log(format!("ERROR: cannot create series folder: {e}"));
                if let Ok(mut s) = state_bg.lock() {
                    s.running = false;
                    s.finished_ok = Some(false);
                }
                return;
            }

            let mut all_ok = true;
            for (idx, step) in steps.iter().enumerate() {
                if cancel_bg.load(Ordering::Relaxed) {
                    push_log("Cancelled before next step.".to_owned());
                    all_ok = false;
                    break;
                }
                if let Ok(mut s) = state_bg.lock() {
                    s.current_step = idx + 1;
                    s.log.push(format!("[{}/{total}] {}", idx + 1, step.label));
                }

                let mut cmd = Command::new(&step.program);
                cmd.args(&step.args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                if let Some(wd) = &step.working_dir {
                    cmd.current_dir(wd);
                }
                // Strip any inherited `BENCHFLIGHT_*` overrides from the parent
                // shell so only this step's explicit launch plan applies.
                for inherited_key in [
                    "BENCHFLIGHT_AUTO",
                    "BENCHFLIGHT_AUTO_DELAY",
                    "BENCHFLIGHT_EXIT",
                    "BENCHFLIGHT_ROUTE",
                    "BENCHFLIGHT_OUTPUT",
                    "BENCHFLIGHT_LABEL",
                    "BENCHFLIGHT_TIME",
                    "BENCHFLIGHT_WEATHER",
                    "BENCHFLIGHT_DOF",
                    "BENCHFLIGHT_RUNS",
                    "BENCHFLIGHT_WARMUP_RUNS",
                    "BENCHFLIGHT_BETWEEN_RUNS_PAUSE_S",
                    "BENCHFLIGHT_PRESET",
                    "BENCHFLIGHT_OVERLAY",
                    "BENCHFLIGHT_SNAPSHOTS",
                    "BENCHFLIGHT_STRICT_SYS_PAUSE",
                    "BENCHFLIGHT_MAX_STREAMING_PAUSE_MS",
                    "BENCHFLIGHT_IMAGE_WAIT",
                    "BENCHFLIGHT_SERIES_DIR",
                    "BENCHFLIGHT_SERIES_RUNS",
                    "BENCHFLIGHT_RUN_INDEX",
                ] {
                    cmd.env_remove(inherited_key);
                }
                for (k, v) in &step.env {
                    cmd.env(k, v);
                }

                #[cfg(windows)]
                let mut job = benchflight_sys::ProcessJob::kill_on_close();
                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        push_log(format!(
                            "ERROR: failed to launch {}: {e}",
                            step.program.display()
                        ));
                        all_ok = false;
                        break;
                    }
                };
                #[cfg(windows)]
                if let Some(ref j) = job {
                    use std::os::windows::io::AsRawHandle as _;
                    let _ = j.assign_raw_process(child.as_raw_handle());
                }
                push_log(format!("  spawned PID {}", child.id()));

                let exit_status = loop {
                    if cancel_bg.load(Ordering::Relaxed) {
                        let _ = child.kill();
                        #[cfg(windows)]
                        let _ = job.take();
                        let _ = child.wait();
                        push_log("  process terminated by user cancel.".to_owned());
                        break None;
                    }
                    match child.try_wait() {
                        Ok(Some(status)) => break Some(status),
                        Ok(None) => thread::sleep(Duration::from_millis(100)),
                        Err(e) => {
                            push_log(format!("  wait error: {e}"));
                            break None;
                        }
                    }
                };

                match exit_status {
                    Some(st) if st.success() => {
                        push_log("  completed (exit code 0).".to_owned());
                    }
                    Some(st) => {
                        push_log(format!(
                            "  FAILED with exit code {:?}; stopping series.",
                            st.code()
                        ));
                        all_ok = false;
                        break;
                    }
                    None => {
                        all_ok = false;
                        break;
                    }
                }

                if idx + 1 < total && !pause.is_zero() {
                    push_log(format!("  settling {:.1}s before next process...", pause.as_secs_f64()));
                    let mut waited = Duration::ZERO;
                    while waited < pause && !cancel_bg.load(Ordering::Relaxed) {
                        let chunk = Duration::from_millis(100).min(pause - waited);
                        thread::sleep(chunk);
                        waited += chunk;
                    }
                }
            }

            let cancelled = cancel_bg.load(Ordering::Relaxed);
            if let Ok(mut s) = state_bg.lock() {
                s.running = false;
                s.cancelled = cancelled;
                s.finished_ok = Some(all_ok && !cancelled);
                s.log.push(if cancelled {
                    "Series cancelled.".to_owned()
                } else if all_ok {
                    "Series finished successfully.".to_owned()
                } else {
                    "Series stopped with errors.".to_owned()
                });
            }
        });

        Self {
            cancel,
            state,
            join: Some(join),
        }
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    #[cfg(any(windows, test))]
    pub fn is_running(&self) -> bool {
        self.state
            .lock()
            .map(|s| s.running)
            .unwrap_or_else(|e| e.into_inner().running)
    }

    pub fn snapshot(&self) -> ExecutionSnapshot {
        self.state
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    #[cfg(test)]
    pub fn join_for_test(mut self) -> ExecutionSnapshot {
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
        self.snapshot()
    }
}

impl Drop for SeriesRunner {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use benchflight_model::config::{Config, OverlayMode, RunKind};
    use benchflight_model::settings::Preset;
    use std::collections::HashMap;

    fn sample_profile() -> PortProfile {
        PortProfile {
            name: "Legend".into(),
            port_exe: r"D:\Ports\Legend\Legend.exe".into(),
            mods_dir: r"D:\Ports\Legend\mods".into(),
            game_dir: r"D:\Games\RO".into(),
            extra_args: r#"--mode "benchmark fast" --no-intro"#.into(),
            label: "legend".into(),
            ..PortProfile::default()
        }
    }

    fn apply_step_env(step: &LaunchStep) -> Config {
        let map: HashMap<String, String> = step.env.iter().cloned().collect();
        let mut cfg = Config::default();
        let mut warnings = Vec::new();
        cfg.apply_env(|k| map.get(k).cloned(), &mut warnings);
        assert!(warnings.is_empty(), "step `{}` produced warnings: {warnings:?}", step.label);
        cfg
    }

    #[test]
    fn split_args_handles_quotes_and_rejects_unclosed() {
        assert_eq!(
            split_args(r#"--a "two words" --b=3"#).unwrap(),
            vec!["--a", "two words", "--b=3"]
        );
        assert!(split_args(r#"--a "unclosed"#).is_err());
    }

    #[test]
    fn all_three_run_modes_match_benchflight_config_apply_env_contract() {
        let profile = sample_profile();
        let series_dir = Path::new(r"D:\BenchResults\series_01");

        // 1. SameSession: 1 process with Prewarm + 3 measured runs + combined sanitized label + pause/streaming controls
        let s_same = RunSettings {
            measured_runs: 3,
            prewarm_first: true,
            preset: Preset::Standard1080,
            overlay: OverlayMode::BetweenRuns,
            proof_screenshots: true,
            strict_sys_pause: true,
            max_streaming_pause_ms: 1250.0,
            between_runs_pause_s: 7.5,
            label: "driver 572.16".into(),
            run_mode: RunMode::SameSession,
            ..RunSettings::default()
        };
        let steps = build_launch_plan(&profile, &s_same, series_dir).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].args, vec!["--mode", "benchmark fast", "--no-intro"]);
        let c0 = apply_step_env(&steps[0]);
        assert!(c0.auto_start && c0.exit_after_run && c0.proof_screenshots && c0.strict_sys_pause);
        assert_eq!(c0.max_streaming_pause_ms, 1250.0);
        assert_eq!(c0.between_runs_pause_s, 7.5);
        assert_eq!(c0.label, "legend-driver-572.16");
        assert_eq!(c0.preset, Preset::Standard1080);
        assert_eq!(c0.overlay, OverlayMode::BetweenRuns);
        assert_eq!(c0.series_runs, Some(3));
        assert_eq!(
            c0.run_plan(),
            vec![
                RunKind::Prewarm,
                RunKind::Measured(1),
                RunKind::Measured(2),
                RunKind::Measured(3),
            ]
        );

        // UNC, device, relative, and drive-colon paths must be refused.
        for bad_dir in [
            Path::new(r"\\attacker\share\s1"),
            Path::new(r"\\?\UNC\attacker\share"),
            Path::new(r"D:\a:b\s1"),
            Path::new(r"D:\Bench\..\escape"),
            Path::new("relative/series"),
        ] {
            assert!(
                build_launch_plan(&profile, &s_same, bad_dir).is_err(),
                "must reject unsafe series_dir: {}",
                bad_dir.display()
            );
        }

        // 2. RestartAfterPrewarm: Step 1 prewarm-only, Step 2 measured 1..=3
        let s_restart = RunSettings {
            run_mode: RunMode::RestartAfterPrewarm,
            ..s_same.clone()
        };
        let steps = build_launch_plan(&profile, &s_restart, series_dir).unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(apply_step_env(&steps[0]).run_plan(), vec![RunKind::Prewarm]);
        assert_eq!(
            apply_step_env(&steps[1]).run_plan(),
            vec![RunKind::Measured(1), RunKind::Measured(2), RunKind::Measured(3)]
        );

        // 3. FreshProcessPerRun: Step 0 prewarm-only + 3 isolated single-run processes
        let s_fresh = RunSettings {
            run_mode: RunMode::FreshProcessPerRun,
            ..s_same
        };
        let steps = build_launch_plan(&profile, &s_fresh, series_dir).unwrap();
        assert_eq!(steps.len(), 4);
        assert_eq!(apply_step_env(&steps[0]).run_plan(), vec![RunKind::Prewarm]);
        for i in 1..=3u32 {
            let ci = apply_step_env(&steps[i as usize]);
            assert_eq!(ci.series_runs, Some(3));
            assert_eq!(ci.run_plan(), vec![RunKind::Measured(i)]);
        }
    }

    #[test]
    fn series_runner_executes_multi_step_plan_and_stops_on_failure() {
        let dir = std::env::temp_dir().join(format!("bf-gui-orch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        #[cfg(windows)]
        let (prog, ok_args, fail_args) = (
            PathBuf::from("cmd"),
            vec!["/C".to_owned(), "exit".to_owned(), "0".to_owned()],
            vec!["/C".to_owned(), "exit".to_owned(), "2".to_owned()],
        );
        #[cfg(not(windows))]
        let (prog, ok_args, fail_args) = (
            PathBuf::from("sh"),
            vec!["-c".to_owned(), "exit 0".to_owned()],
            vec!["-c".to_owned(), "exit 2".to_owned()],
        );

        let steps = vec![
            LaunchStep {
                label: "step 1".into(),
                program: prog.clone(),
                args: ok_args.clone(),
                working_dir: None,
                env: vec![],
            },
            LaunchStep {
                label: "step 2".into(),
                program: prog.clone(),
                args: ok_args,
                working_dir: None,
                env: vec![],
            },
        ];
        let snap = SeriesRunner::start(steps, dir.clone(), 0.0).join_for_test();
        assert_eq!(snap.finished_ok, Some(true), "{:?}", snap.log);
        assert_eq!(snap.current_step, 2);
        assert!(!snap.running && !snap.cancelled);

        // Non-zero exit halts the remaining steps cleanly.
        let fail_steps = vec![
            LaunchStep {
                label: "failing step".into(),
                program: prog.clone(),
                args: fail_args,
                working_dir: None,
                env: vec![],
            },
            LaunchStep {
                label: "never reached".into(),
                program: prog,
                args: vec![],
                working_dir: None,
                env: vec![],
            },
        ];
        let snap2 = SeriesRunner::start(fail_steps, dir.clone(), 0.0).join_for_test();
        assert_eq!(snap2.finished_ok, Some(false));
        assert_eq!(snap2.current_step, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_launch_plan_rejects_empty_absolute_and_escaping_routes() {
        let profile = sample_profile();
        let series = Path::new(r"D:\BenchResults\s1");
        for bad_route in ["", "   ", r"C:\abs\route.flight", r"\\srv\share\r.flight", r"..\escape.flight"] {
            let settings = RunSettings { route: bad_route.into(), ..RunSettings::default() };
            assert!(
                build_launch_plan(&profile, &settings, series).is_err(),
                "expected invalid route '{bad_route}' to be rejected"
            );
        }
    }
}
