// SPDX-License-Identifier: GPL-3.0-or-later
//! Live status overlay (ROADMAP stage C): a slim panel at the top right of
//! the game window that says what BenchFlight is doing: the phase, the run,
//! its progress, what comes next, warnings, the cancel key and the result.
//!
//! It is a window of its own, never a hook into the game's frames: DXGI
//! `Present` and the D3D12 queues stay untouched (they collide with frame
//! generation, upscalers, HDR and the swap-chain proxies of the ports). The
//! window is layered, topmost, click-through and never activated
//! (`WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE |
//! WS_EX_TOOLWINDOW`), so it takes neither the focus nor a click. Its own
//! below-normal thread updates it four times a second from two sources:
//! the board the worker writes ([`update`]: series, stage, warnings,
//! result) and the engine's status copy (phase and progress of the run in
//! flight).
//!
//! It is on screen only while a window of this process is the foreground
//! window, and that window is the only one it ever looks at: the game window
//! is the foreground window, so no other window of the desktop is listed or
//! named. Switching to another program hides it.
//!
//! `overlay = between_runs` hides it while a run measures and in the last
//! [`QUIET_BEFORE_S`] seconds of the warm-up before, so no window lies above
//! the game while frames are measured. Every run records the mode and
//! whether the overlay was on screen while it measured
//! ([`shown_while_measuring`]).

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use virage_model::config::{OverlayMode, RunKind};
use virage_model::report::OverlayRecord;

use crate::engine::{Phase, Status};

/// `between_runs`: hidden this long before a measurement starts, so the
/// composition change of hiding a window has settled when it begins.
pub const QUIET_BEFORE_S: f64 = 2.0;
/// Update interval of the window (4 a second).
pub const TICK_MS: u32 = 250;
/// How long a stage that waits for nobody stays on screen.
pub const READY_SHOWN: Duration = Duration::from_secs(20);
pub const FINISHED_SHOWN: Duration = Duration::from_secs(90);
pub const FAILED_SHOWN: Duration = Duration::from_secs(30);
pub const NOTICE_SHOWN: Duration = Duration::from_secs(6);
/// Estimated time between the runs of a series besides the pause: the
/// background baseline (1 s) and restoring the player (about 2 s).
const BETWEEN_RUNS_EXTRA_S: f64 = 3.0;

/// What the worker is doing; the engine's status copy adds the progress of
/// the run in flight.
#[derive(Clone, Debug, PartialEq)]
pub enum Stage {
    /// Setup has not finished (the game is still loading): not shown.
    Starting,
    /// Setup failed: BenchFlight does nothing in this session.
    Failed { reason: String, since: Instant },
    /// Harness mode: waiting for a live world (and the end of the story
    /// introduction) before the series starts by itself.
    Waiting { startup: bool },
    /// Interactive: waiting for the hotkey.
    Ready { since: Instant },
    /// Run `index` of the plan is being prepared (background baseline,
    /// settings).
    Preparing { index: usize },
    /// Run `index` is in the engine: warm-up, measurement, restore.
    Flying { index: usize },
    /// The files of run `index` are being written.
    Writing { index: usize },
    /// Settle time before run `next`.
    Pause { next: usize, until: Instant },
    /// The series ended.
    Finished(Outcome),
}

/// The end of a series as the overlay says it.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub tone: Tone,
    pub headline: String,
    pub detail: String,
    pub since: Instant,
}

/// Everything the overlay shows besides the engine's progress.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub route: String,
    pub hotkey: String,
    /// Harness mode: the series starts by itself.
    pub harness: bool,
    /// The runs of the series, in order.
    pub plan: Vec<RunKind>,
    /// Measured runs of the whole series (`run.of`).
    pub runs_total: u32,
    pub warmup_s: f64,
    pub duration_s: f64,
    pub pause_s: f64,
    pub stage: Stage,
    /// Warnings of the series so far (background load, preset, cold start).
    pub warnings: Vec<String>,
    /// A short message, e.g. why the hotkey was refused.
    pub notice: Option<(String, Instant)>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            route: String::new(),
            hotkey: "F6".to_owned(),
            harness: false,
            plan: Vec::new(),
            runs_total: 0,
            warmup_s: 0.0,
            duration_s: 0.0,
            pause_s: 0.0,
            stage: Stage::Starting,
            warnings: Vec::new(),
            notice: None,
        }
    }
}

static BOARD: Mutex<Option<View>> = Mutex::new(None);

/// Changes the board (the worker's side).
pub fn update(f: impl FnOnce(&mut View)) {
    let mut b = BOARD.lock().unwrap_or_else(PoisonError::into_inner);
    f(b.get_or_insert_with(View::default));
}

pub fn set_stage(stage: Stage) {
    update(|v| v.stage = stage);
}

/// Most warnings the panel lists (the newest ones).
pub const MAX_WARNINGS: usize = 3;

/// Adds a warning once; the panel keeps the newest [`MAX_WARNINGS`].
pub fn warn(text: impl Into<String>) {
    let t = text.into();
    update(|v| add_warning(v, t));
}

fn add_warning(v: &mut View, t: String) {
    if !v.warnings.contains(&t) {
        v.warnings.push(t);
        if v.warnings.len() > MAX_WARNINGS {
            v.warnings.remove(0);
        }
    }
}

pub fn notice(text: impl Into<String>) {
    let t = text.into();
    update(|v| v.notice = Some((t, Instant::now())));
}

fn view() -> View {
    BOARD.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default()
}

/// The mode in effect: 0 before [`start`], then 1 + the mode (`off` when
/// the window could not be made).
static MODE: AtomicU8 = AtomicU8::new(0);

fn set_mode(m: OverlayMode) {
    let v = match m {
        OverlayMode::On => 1,
        OverlayMode::BetweenRuns => 2,
        OverlayMode::Off => 3,
    };
    MODE.store(v, Ordering::Relaxed);
}

/// The mode in effect, `None` before [`start`] was called.
pub fn mode() -> Option<OverlayMode> {
    match MODE.load(Ordering::Relaxed) {
        1 => Some(OverlayMode::On),
        2 => Some(OverlayMode::BetweenRuns),
        3 => Some(OverlayMode::Off),
        _ => None,
    }
}

/// What run `run_id` records about the overlay (`None` before [`start`]).
pub fn record(run_id: u64) -> Option<OverlayRecord> {
    mode().map(|mode| OverlayRecord { mode, shown_while_measuring: mode != OverlayMode::Off && shown_while_measuring(run_id) })
}

/// `run_id + 1` of the last run the overlay was on screen in while it
/// measured (0 = none).
static SHOWN_RUN: AtomicU64 = AtomicU64::new(0);

/// The overlay was on screen at one of its updates while run `run_id`
/// measured.
pub fn shown_while_measuring(run_id: u64) -> bool {
    SHOWN_RUN.load(Ordering::Relaxed) == run_id.wrapping_add(1)
}

fn note_shown(st: &Status) {
    if st.phase == Phase::Measuring {
        SHOWN_RUN.store(st.run_id.wrapping_add(1), Ordering::Relaxed);
    }
}

/// How a line looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Title,
    Text,
    Dim,
    Good,
    Warn,
    Bad,
}

/// One line of the panel, optionally with a progress bar below it.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    pub tone: Tone,
    /// Progress from 0 to 1.
    pub bar: Option<f64>,
}

fn line(text: impl Into<String>, tone: Tone) -> Line {
    Line { text: text.into(), tone, bar: None }
}

fn with_bar(text: impl Into<String>, tone: Tone, done: f64, total: f64) -> Line {
    let f = if total > 0.0 { (done / total).clamp(0.0, 1.0) } else { 0.0 };
    Line { text: text.into(), tone, bar: Some(f) }
}

/// `Prewarm Run` / `Run 2 / 3`.
fn run_name(v: &View, index: usize) -> String {
    match v.plan.get(index) {
        Some(RunKind::Prewarm) => "Prewarm Run".to_owned(),
        Some(RunKind::Measured(i)) => format!("Run {i} / {}", v.runs_total),
        None => "Run".to_owned(),
    }
}

/// What follows run `index`.
fn next_text(v: &View, index: usize) -> String {
    match v.plan.get(index + 1) {
        Some(RunKind::Prewarm) => "Next: Prewarm Run".to_owned(),
        Some(RunKind::Measured(i)) => format!("Next: Measured Run {i} / {}", v.runs_total),
        None => "Next: restore player & finish".to_owned(),
    }
}

/// `3 runs`, `prewarm + 3 runs`, `1 run`.
fn plan_text(v: &View) -> String {
    let measured = v.plan.iter().filter(|k| **k != RunKind::Prewarm).count();
    let runs = format!("{measured} run{}", if measured == 1 { "" } else { "s" });
    if v.plan.contains(&RunKind::Prewarm) { format!("prewarm + {runs}") } else { runs }
}

/// Seconds the series still needs from run `index` on (an estimate: the
/// pause, the baseline and the restore between runs are not measured).
pub fn series_left_s(v: &View, index: usize, st: &Status) -> f64 {
    let this = match st.phase {
        Phase::Warmup => (st.warmup_s - st.warmup_t_s).max(0.0) + st.duration_s,
        Phase::Measuring => (st.duration_s - st.route_t_s).max(0.0),
        _ => 0.0,
    };
    let later = v.plan.len().saturating_sub(index + 1) as f64;
    this + later * (v.pause_s + BETWEEN_RUNS_EXTRA_S + v.warmup_s + v.duration_s)
}

fn mmss(s: f64) -> String {
    let s = s.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

/// The lines of the panel.
pub fn lines(v: &View, st: &Status, now: Instant) -> Vec<Line> {
    let mut out = vec![line(
        if v.route.is_empty() { format!("BenchFlight v{}", env!("CARGO_PKG_VERSION")) } else { format!("BenchFlight v{} · {}", env!("CARGO_PKG_VERSION"), v.route) },
        Tone::Title,
    )];
    let in_series = matches!(
        v.stage,
        Stage::Preparing { .. } | Stage::Flying { .. } | Stage::Writing { .. } | Stage::Pause { .. }
    );
    match &v.stage {
        Stage::Starting => out.push(line("Starting · checking the game build", Tone::Dim)),
        Stage::Failed { reason, .. } => {
            out.push(line("BenchFlight is off for this session", Tone::Bad));
            out.push(line(reason.clone(), Tone::Dim));
            out.push(line("Details: VIrage.log", Tone::Dim));
        }
        Stage::Waiting { startup } => {
            out.push(line(
                if *startup { "Waiting for the world and the end of the story introduction" } else { "Waiting for the world" },
                Tone::Text,
            ));
            out.push(line("Harness mode: the series starts by itself", Tone::Dim));
        }
        Stage::Ready { .. } => {
            out.push(line(format!("Ready · Press {} to start ({})", v.hotkey, plan_text(v)), Tone::Text));
        }
        Stage::Preparing { index } => {
            out.push(line(format!("{} · preparing", run_name(v, *index)), Tone::Text));
            out.push(line("Checking the background load and the game settings", Tone::Dim));
        }
        Stage::Flying { index } => flying(v, st, *index, &mut out),
        Stage::Writing { index } => {
            out.push(line(format!("{} · writing CSV / JSON…", run_name(v, *index)), Tone::Text));
        }
        Stage::Pause { next, until } => {
            let left = secs(until.saturating_duration_since(now));
            out.push(line(format!("Settling · Next: {} in {left:.1} s", run_name(v, *next)), Tone::Text));
        }
        Stage::Finished(o) => {
            out.push(line(o.headline.clone(), o.tone));
            if !o.detail.is_empty() {
                out.push(line(o.detail.clone(), Tone::Dim));
            }
            if !v.harness {
                out.push(line(format!("Press {} for a new series", v.hotkey), Tone::Dim));
            }
        }
    }
    if in_series || matches!(v.stage, Stage::Finished(_)) {
        out.extend(v.warnings.iter().map(|w| line(w.clone(), Tone::Warn)));
    }
    if let Some((text, at)) = &v.notice
        && now.saturating_duration_since(*at) < NOTICE_SHOWN
    {
        out.push(line(text.clone(), Tone::Warn));
    }
    if in_series {
        out.push(line(format!("{} = Cancel", v.hotkey), Tone::Dim));
    }
    out
}

/// The run in the engine: warm-up, measurement or restore.
fn flying(v: &View, st: &Status, index: usize, out: &mut Vec<Line>) {
    let name = run_name(v, index);
    let prewarm = v.plan.get(index) == Some(&RunKind::Prewarm);
    match st.phase {
        Phase::Warmup => {
            let t = format!("{:.1} / {:.1} s", st.warmup_t_s.min(st.warmup_s), st.warmup_s);
            if prewarm {
                out.push(with_bar(format!("Prewarm Run (not measured) · warm-up {t}"), Tone::Text, st.warmup_t_s, st.warmup_s));
                out.push(line("Next: the prewarm flight", Tone::Dim));
            } else {
                out.push(with_bar(format!("Warm-up · {t} (not measured)"), Tone::Text, st.warmup_t_s, st.warmup_s));
                out.push(line(format!("Next: Recording · {name}"), Tone::Dim));
            }
            out.push(line(format!("Series ≈ {} left", mmss(series_left_s(v, index, st))), Tone::Dim));
        }
        Phase::Measuring => {
            let t = format!("{:.1} / {:.1} s", st.route_t_s.min(st.duration_s), st.duration_s);
            if prewarm {
                out.push(with_bar(format!("Prewarm Run (not measured) · {t}"), Tone::Text, st.route_t_s, st.duration_s));
            } else {
                out.push(with_bar(format!("Recording · {name} · {t}"), Tone::Good, st.route_t_s, st.duration_s));
                if st.route_t_s >= 1.0 && st.measured_frames > 0 {
                    out.push(line(
                        format!("Live: {:.1} FPS average so far", st.measured_frames as f64 / st.route_t_s),
                        Tone::Dim,
                    ));
                }
            }
            out.push(line(next_text(v, index), Tone::Dim));
            out.push(line(format!("Series ≈ {} left", mmss(series_left_s(v, index, st))), Tone::Dim));
        }
        Phase::Snapshots => {
            let idx = st.snapshot_index.unwrap_or(0) + 1;
            let total = st.snapshot_total.max(1);
            out.push(line(
                format!("Verifying snapshots · pose {idx} / {total} (post-measurement)"),
                Tone::Text,
            ));
        }
        Phase::Restoring | Phase::Releasing => out.push(line("Restoring player & writing CSV / JSON…", Tone::Text)),
        Phase::Idle | Phase::Done => out.push(line(format!("{name} · starting"), Tone::Text)),
    }
}

/// A run measures, its measurement starts within [`QUIET_BEFORE_S`], or it is
/// capturing post-run verification snapshots (keep the overlay out of proof PNGs).
pub fn quiet(st: &Status) -> bool {
    st.phase == Phase::Measuring
        || st.phase == Phase::Snapshots
        || (st.phase == Phase::Warmup && st.warmup_s - st.warmup_t_s < QUIET_BEFORE_S)
}

/// Whether the overlay should be on screen (before the foreground check).
pub fn wanted(mode: OverlayMode, v: &View, st: &Status, now: Instant) -> bool {
    let fresh = |since: &Instant, keep: Duration| now.saturating_duration_since(*since) < keep;
    let notice = v.notice.as_ref().is_some_and(|(_, at)| fresh(at, NOTICE_SHOWN));
    let stage = match &v.stage {
        Stage::Starting => false,
        Stage::Failed { since, .. } => fresh(since, FAILED_SHOWN),
        Stage::Ready { since } => fresh(since, READY_SHOWN),
        Stage::Finished(o) => fresh(&o.since, FINISHED_SHOWN),
        _ => true,
    };
    match mode {
        OverlayMode::Off => false,
        OverlayMode::On => (stage || notice) && st.phase != Phase::Snapshots,
        OverlayMode::BetweenRuns => (stage || notice) && !quiet(st),
    }
}

/// A status with no run (before the runtime exists).
fn idle_status() -> Status {
    Status {
        phase: Phase::Idle,
        run_id: 0,
        kind: None,
        frames_seen: 0,
        measured_frames: 0,
        warmup_t_s: 0.0,
        warmup_s: 0.0,
        route_t_s: 0.0,
        duration_s: 0.0,
        measure_start_qpc: None,
        restore_pending: false,
        result_ready: false,
        snapshot_index: None,
        snapshot_total: 0,
        snapshot_t_s: 0.0,
        snapshot_ready: false,
    }
}

/// Starts the overlay thread and its window (hidden until there is
/// something to show). `Err` if the window could not be made; the mode in
/// effect is then `off` ([`mode`]).
pub fn start(mode: OverlayMode) -> Result<(), String> {
    set_mode(OverlayMode::Off);
    if mode == OverlayMode::Off {
        return Ok(());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("benchflight-overlay".into())
        .spawn(move || {
            crate::worker::below_normal_priority();
            let run = std::panic::AssertUnwindSafe(move || window::run(mode, &tx));
            if std::panic::catch_unwind(run).is_err() {
                crate::error!("internal error in the overlay (see the PANIC line): the overlay is off");
            }
        })
        .map_err(|e| format!("cannot start the overlay thread: {e}"))?;
    let up = rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| Err("the overlay window did not come up within 5 s".to_owned()));
    if up.is_ok() {
        set_mode(mode);
    }
    up
}

/// Wakes the overlay thread and waits briefly until the topmost overlay window
/// is confirmed hidden (used before capturing non-invasive verification
/// snapshots so the overlay can never bleed into a `BitBlt` fallback).
pub fn ensure_hidden() {
    window::ensure_hidden();
}

/// The window: a layered popup of this module, drawn with GDI.
mod window {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::Sender;
    use std::time::{Duration, Instant};

    use virage_model::config::OverlayMode;
    use windows_sys::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, ClientToScreen, CreateCompatibleBitmap,
        CreateCompatibleDC, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DeleteDC, DeleteObject,
        EndPaint, FF_SWISS, FW_NORMAL, FW_SEMIBOLD, FillRect, GetTextExtentPoint32W, HDC, HFONT, InvalidateRect,
        OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, TextOutW,
        ValidateRect,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GA_ROOT, GetAncestor, GetClientRect,
        GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HTTRANSPARENT, HWND_TOPMOST, IsIconic,
        KillTimer, LWA_ALPHA, MA_NOACTIVATE, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, SW_HIDE,
        SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetTimer, SetWindowPos,
        ShowWindow, WM_APP, WM_DESTROY, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT, WM_TIMER,
        WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const WM_SYNC_VISIBILITY: u32 = WM_APP + 1;
    static OVERLAY_HWND: AtomicUsize = AtomicUsize::new(0);
    static OVERLAY_VISIBLE: AtomicBool = AtomicBool::new(false);

    pub(super) fn ensure_hidden() {
        let raw = OVERLAY_HWND.load(Ordering::Acquire);
        if raw == 0 && !OVERLAY_VISIBLE.load(Ordering::Acquire) {
            return;
        }
        if raw != 0 {
            // SAFETY: posts a user message to our own overlay window thread.
            unsafe { PostMessageW(raw as HWND, WM_SYNC_VISIBILITY, 0, 0) };
        }
        let deadline = Instant::now() + Duration::from_millis(400);
        while OVERLAY_VISIBLE.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    use super::{Line, Tone};
    use crate::sysinfo::wide;

    /// The extended styles: on top, per-window alpha, click-through, never
    /// activated, no taskbar button.
    pub const EX_STYLE: u32 = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    const CLASS: &str = "BenchFlightOverlay";
    const TIMER: usize = 1;
    /// Opacity of the whole panel (0..255).
    const ALPHA: u8 = 232;

    /// `0x00BBGGRR`.
    const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
        (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
    }
    const BACKGROUND: COLORREF = rgb(22, 22, 26);
    const ACCENT: COLORREF = rgb(80, 150, 245);
    const TRACK: COLORREF = rgb(62, 62, 70);

    fn color(t: Tone) -> COLORREF {
        match t {
            Tone::Title => rgb(255, 255, 255),
            Tone::Text => rgb(236, 236, 236),
            Tone::Dim => rgb(168, 168, 176),
            Tone::Good => rgb(120, 210, 140),
            Tone::Warn => rgb(245, 190, 80),
            Tone::Bad => rgb(245, 110, 100),
        }
    }

    /// Sizes at 96 dpi.
    const PAD: i32 = 10;
    const STRIP: i32 = 3;
    const LINE_GAP: i32 = 3;
    const BAR_H: i32 = 5;
    const MARGIN: i32 = 16;
    const MIN_W: i32 = 300;
    const MAX_W: i32 = 560;

    fn scale(px: i32, dpi: u32) -> i32 {
        (px as i64 * i64::from(dpi.max(96)) / 96) as i32
    }

    /// The three fonts of one dpi.
    pub struct Fonts {
        pub dpi: u32,
        title: HFONT,
        text: HFONT,
        small: HFONT,
    }

    impl Fonts {
        pub fn new(dpi: u32) -> Self {
            let face = wide("Segoe UI");
            let make = |px: i32, weight: u32| {
                // SAFETY: plain GDI call with a NUL-terminated face name that
                // lives for the call.
                unsafe {
                    CreateFontW(
                        -scale(px, dpi),
                        0,
                        0,
                        0,
                        weight as i32,
                        0,
                        0,
                        0,
                        u32::from(DEFAULT_CHARSET),
                        u32::from(OUT_DEFAULT_PRECIS),
                        u32::from(CLIP_DEFAULT_PRECIS),
                        u32::from(CLEARTYPE_QUALITY),
                        u32::from(DEFAULT_PITCH | FF_SWISS),
                        face.as_ptr(),
                    )
                }
            };
            Self { dpi, title: make(15, FW_SEMIBOLD), text: make(14, FW_NORMAL), small: make(13, FW_NORMAL) }
        }

        fn of(&self, t: Tone) -> HFONT {
            match t {
                Tone::Title => self.title,
                Tone::Dim => self.small,
                _ => self.text,
            }
        }
    }

    impl Drop for Fonts {
        fn drop(&mut self) {
            for f in [self.title, self.text, self.small] {
                if !f.is_null() {
                    // SAFETY: fonts made by `new`, selected into no DC now.
                    unsafe { DeleteObject(f) };
                }
            }
        }
    }

    /// A line placed in the panel.
    #[derive(Clone, Debug)]
    pub struct Placed {
        text: Vec<u16>,
        tone: Tone,
        y: i32,
        /// `(y, fraction)` of the bar under the text.
        bar: Option<(i32, f64)>,
    }

    /// The panel: its lines placed, and its size.
    #[derive(Clone, Debug, Default)]
    pub struct Layout {
        pub lines: Vec<Placed>,
        pub w: i32,
        pub h: i32,
    }

    fn text_width(dc: HDC, s: &[u16]) -> i32 {
        let mut size = SIZE { cx: 0, cy: 0 };
        // SAFETY: valid DC with a font selected; `s` holds `len` UTF-16 units.
        unsafe { GetTextExtentPoint32W(dc, s.as_ptr(), s.len() as i32, &mut size) };
        size.cx
    }

    /// Places the lines with the fonts of `fonts`; a line wider than the
    /// panel's maximum width ends in an ellipsis, and the panel then takes
    /// its maximum width.
    pub fn layout(lines: &[Line], fonts: &Fonts) -> Layout {
        let dpi = fonts.dpi;
        let (pad, strip, gap, bar_h) = (scale(PAD, dpi), scale(STRIP, dpi), scale(LINE_GAP, dpi), scale(BAR_H, dpi));
        let max_text = scale(MAX_W, dpi) - 2 * pad - strip;
        // SAFETY: a memory DC on the screen, deleted below.
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        let mut out = Layout::default();
        let mut y = pad;
        let mut widest = 0;
        let mut cut = false;
        for l in lines {
            // SAFETY: valid DC and font.
            unsafe { SelectObject(dc, fonts.of(l.tone)) };
            let mut text: Vec<u16> = l.text.encode_utf16().collect();
            if text_width(dc, &text) > max_text {
                let dots = [0x2026u16];
                while !text.is_empty() && text_width(dc, &[text.as_slice(), &dots].concat()) > max_text {
                    text.pop();
                }
                text.push(0x2026);
                cut = true;
            }
            let mut size = SIZE { cx: 0, cy: 0 };
            // SAFETY: as in `text_width`; "Ag" gives the line height.
            unsafe { GetTextExtentPoint32W(dc, wide("Ag").as_ptr(), 2, &mut size) };
            widest = widest.max(text_width(dc, &text));
            let placed_y = y;
            y += size.cy;
            let bar = l.bar.map(|f| {
                let by = y + gap;
                y = by + bar_h;
                (by, f)
            });
            y += gap;
            out.lines.push(Placed { text, tone: l.tone, y: placed_y, bar });
        }
        // SAFETY: the DC made above.
        unsafe { DeleteDC(dc) };
        out.w = if cut { scale(MAX_W, dpi) } else { (widest + 2 * pad + strip).clamp(scale(MIN_W, dpi), scale(MAX_W, dpi)) };
        out.h = y - gap + pad;
        out
    }

    /// Draws the panel into `dc` (a double-buffered copy, then one blit).
    fn draw(dc: HDC, l: &Layout, dpi: u32, fonts: &Fonts) {
        let (pad, strip) = (scale(PAD, dpi), scale(STRIP, dpi));
        // SAFETY: GDI objects made here are selected out and deleted before
        // the function returns; `dc` is the paint DC of the window.
        unsafe {
            let mem = CreateCompatibleDC(dc);
            let bmp = CreateCompatibleBitmap(dc, l.w, l.h);
            let old = SelectObject(mem, bmp);
            let fill = |r: RECT, c: COLORREF| {
                let b = CreateSolidBrush(c);
                FillRect(mem, &r, b);
                DeleteObject(b);
            };
            fill(RECT { left: 0, top: 0, right: l.w, bottom: l.h }, BACKGROUND);
            fill(RECT { left: 0, top: 0, right: strip, bottom: l.h }, ACCENT);
            SetBkMode(mem, TRANSPARENT as i32);
            let x = strip + pad;
            let right = l.w - pad;
            let old_font = SelectObject(mem, fonts.text);
            for p in &l.lines {
                SelectObject(mem, fonts.of(p.tone));
                SetTextColor(mem, color(p.tone));
                TextOutW(mem, x, p.y, p.text.as_ptr(), p.text.len() as i32);
                if let Some((by, f)) = p.bar {
                    let bottom = by + scale(BAR_H, dpi);
                    fill(RECT { left: x, top: by, right, bottom }, TRACK);
                    let done = x + ((right - x) as f64 * f).round() as i32;
                    if done > x {
                        fill(RECT { left: x, top: by, right: done, bottom }, if p.tone == Tone::Good { color(Tone::Good) } else { ACCENT });
                    }
                }
            }
            SelectObject(mem, old_font);
            BitBlt(dc, 0, 0, l.w, l.h, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
        }
    }

    /// The overlay thread's state (only that thread touches it).
    struct State {
        mode: OverlayMode,
        fonts: Option<Fonts>,
        layout: Layout,
        visible: bool,
    }

    thread_local! {
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    /// The foreground window of this process (its root), unless it is the
    /// overlay itself or minimised. No other window is looked at.
    fn game_window(own: HWND) -> Option<HWND> {
        // SAFETY: plain user32 queries on handles that may be stale; they
        // fail cleanly then.
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, &mut pid);
            if pid != GetCurrentProcessId() {
                return None;
            }
            let root = GetAncestor(fg, GA_ROOT);
            let root = if root.is_null() { fg } else { root };
            (root != own && IsIconic(root) == 0).then_some(root)
        }
    }

    /// Top-left corner of the panel: the top right of the game's client
    /// area, `MARGIN` inside.
    fn place(game: HWND, w: i32, dpi: u32) -> Option<(i32, i32)> {
        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: valid out-pointer; a stale handle makes the call fail.
        if unsafe { GetClientRect(game, &mut rc) } == 0 {
            return None;
        }
        let mut corner = POINT { x: rc.right, y: rc.top };
        // SAFETY: as above.
        if unsafe { ClientToScreen(game, &mut corner) } == 0 {
            return None;
        }
        let m = scale(MARGIN, dpi);
        Some((corner.x - w - m, corner.y + m))
    }

    fn tick(hwnd: HWND) {
        if crate::worker::STOP.load(Ordering::Relaxed) {
            // SAFETY: our own window, destroyed on its own thread.
            unsafe { DestroyWindow(hwnd) };
            return;
        }
        let view = super::view();
        let st = crate::runtime::get().map_or_else(super::idle_status, |rt| rt.status());
        let now = Instant::now();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            let Some(state) = s.as_mut() else { return };
            if state.visible {
                // On screen since the last tick: if a run measures now, it
                // was on screen while it measured (even if it hides now).
                super::note_shown(&st);
            }
            let game = game_window(hwnd);
            let wanted = super::wanted(state.mode, &view, &st, now);
            let target = game.filter(|_| wanted).and_then(|g| {
                // SAFETY: a window handle (0 dpi on failure, scaled as 96).
                let dpi = unsafe { GetDpiForWindow(g) }.max(96);
                if state.fonts.as_ref().is_none_or(|f| f.dpi != dpi) {
                    state.fonts = Some(Fonts::new(dpi));
                }
                let fonts = state.fonts.as_ref()?;
                let layout = layout(&super::lines(&view, &st, now), fonts);
                place(g, layout.w, dpi).map(|xy| (layout, xy))
            });
            match target {
                Some((layout, (x, y))) => {
                    let (w, h) = (layout.w, layout.h);
                    state.layout = layout;
                    // SAFETY: our own window; no activation.
                    unsafe {
                        SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    state.visible = true;
                    OVERLAY_VISIBLE.store(true, Ordering::Release);
                }
                None if state.visible => {
                    // SAFETY: our own window.
                    unsafe { ShowWindow(hwnd, SW_HIDE) };
                    state.visible = false;
                    OVERLAY_VISIBLE.store(false, Ordering::Release);
                }
                None => {
                    OVERLAY_VISIBLE.store(false, Ordering::Release);
                }
            }
        });
    }

    fn paint(hwnd: HWND) {
        // SAFETY: the window's own paint cycle; EndPaint always follows.
        let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        let dc = unsafe { BeginPaint(hwnd, &mut ps) };
        STATE.with(|s| {
            if let Some(state) = s.borrow().as_ref()
                && let Some(fonts) = &state.fonts
                && state.layout.w > 0
            {
                draw(dc, &state.layout, fonts.dpi, fonts);
            }
        });
        // SAFETY: pairs the BeginPaint above.
        unsafe { EndPaint(hwnd, &ps) };
    }

    /// Runs `f`; after a panic the overlay hides and stops for the session
    /// (the game goes on, the runs record what was on screen until then).
    fn guarded(hwnd: HWND, f: impl FnOnce()) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
            crate::error!("internal error in the overlay (see the PANIC line): the overlay is off for this session");
            // SAFETY: our own window on its own thread.
            unsafe {
                KillTimer(hwnd, TIMER);
                ShowWindow(hwnd, SW_HIDE);
                ValidateRect(hwnd, std::ptr::null());
            }
            OVERLAY_VISIBLE.store(false, Ordering::Release);
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_NCHITTEST => HTTRANSPARENT as LRESULT,
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_ERASEBKGND => 1,
            WM_TIMER | WM_SYNC_VISIBILITY => {
                guarded(hwnd, || tick(hwnd));
                0
            }
            WM_PAINT => {
                guarded(hwnd, || paint(hwnd));
                0
            }
            WM_DESTROY => {
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
                0
            }
            // SAFETY: default handling of every other message.
            _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
    }

    fn this_module() -> Result<HMODULE, String> {
        let mut h: HMODULE = std::ptr::null_mut();
        // SAFETY: an address inside this module; no reference is taken.
        let ok = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                wndproc as *const u16,
                &mut h,
            )
        };
        if ok == 0 || h.is_null() { Err("cannot find the module of the overlay".into()) } else { Ok(h) }
    }

    /// Registers the class (once per process) and makes the hidden window.
    pub fn create() -> Result<HWND, String> {
        let module = this_module()?;
        let class = wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: module,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        // SAFETY: a filled class description whose strings live for the
        // call. A second registration fails with "class exists", which the
        // window creation below then uses.
        unsafe { RegisterClassExW(&wc) };
        let title = wide("BenchFlight");
        // SAFETY: registered class of this module; no parent, no menu.
        let hwnd = unsafe {
            CreateWindowExW(
                EX_STYLE,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                module,
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(format!("cannot create the overlay window (error {})", std::io::Error::last_os_error()));
        }
        // SAFETY: our own layered window.
        unsafe { SetLayeredWindowAttributes(hwnd, 0, ALPHA, LWA_ALPHA) };
        Ok(hwnd)
    }

    /// The overlay thread: the window, its timer and its message loop.
    pub fn run(mode: OverlayMode, ready: &Sender<Result<(), String>>) {
        let hwnd = match create() {
            Ok(h) => h,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        };
        STATE.with(|s| *s.borrow_mut() = Some(State { mode, fonts: None, layout: Layout::default(), visible: false }));
        // SAFETY: our own window; the timer posts WM_TIMER to it.
        if unsafe { SetTimer(hwnd, TIMER, super::TICK_MS, None) } == 0 {
            // SAFETY: our own window.
            unsafe { DestroyWindow(hwnd) };
            let _ = ready.send(Err("cannot start the overlay timer".into()));
            return;
        }
        OVERLAY_HWND.store(hwnd as usize, Ordering::Release);
        let _ = ready.send(Ok(()));
        // SAFETY: POD out-parameter of the message loop.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: this thread's message loop.
        while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
            // SAFETY: a message GetMessageW returned.
            unsafe { DispatchMessageW(&msg) };
        }
        OVERLAY_HWND.store(0, Ordering::Release);
        OVERLAY_VISIBLE.store(false, Ordering::Release);
        STATE.with(|s| *s.borrow_mut() = None);
    }

    /// Draws `lines` as the window would, into a bitmap of its own (no
    /// window, nothing on screen); `(width, height, 0x00RRGGBB pixels,
    /// top row first)`.
    #[cfg(test)]
    pub fn render(lines: &[Line], dpi: u32) -> (i32, i32, Vec<u32>) {
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits, ReleaseDC,
        };
        let fonts = Fonts::new(dpi);
        let l = layout(lines, &fonts);
        let mut px = vec![0u32; (l.w * l.h) as usize];
        // SAFETY: a screen-compatible memory DC and bitmap made, used and
        // deleted here; GetDIBits writes `w * h` 32-bit pixels into `px`.
        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            let dc = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, l.w, l.h);
            let old = SelectObject(dc, bmp);
            draw(dc, &l, dpi, &fonts);
            SelectObject(dc, old);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: l.w,
                biHeight: -l.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let rows = GetDIBits(dc, bmp, 0, l.h as u32, px.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
            assert_eq!(rows, l.h, "GetDIBits");
            DeleteObject(bmp);
            DeleteDC(dc);
            ReleaseDC(std::ptr::null_mut(), screen);
        }
        (l.w, l.h, px.into_iter().map(|p| p & 0x00FF_FFFF).collect())
    }

    #[cfg(test)]
    pub mod tests {
        use super::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, IsWindowVisible};

        /// `COLORREF` (0x00BBGGRR) as a DIB pixel (0x00RRGGBB).
        fn dib(c: COLORREF) -> u32 {
            ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
        }

        /// Writes the picture as a 24-bit BMP when
        /// `VIRAGE_OVERLAY_SNAPSHOT_DIR` (or legacy
        /// `BENCHFLIGHT_OVERLAY_SNAPSHOT_DIR`) names a folder (for a look by eye).
        fn snapshot(name: &str, w: i32, h: i32, px: &[u32]) {
            let Some(dir) = std::env::var_os("VIRAGE_OVERLAY_SNAPSHOT_DIR")
                .filter(|v| !v.is_empty())
                .or_else(|| std::env::var_os("BENCHFLIGHT_OVERLAY_SNAPSHOT_DIR").filter(|v| !v.is_empty()))
            else {
                return;
            };
            let row = ((w * 3 + 3) / 4 * 4) as usize;
            let size = 54 + row * h as usize;
            let mut b = Vec::with_capacity(size);
            b.extend_from_slice(b"BM");
            for v in [size as u32, 0, 54, 40, w as u32, h as u32] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            b.extend_from_slice(&1u16.to_le_bytes());
            b.extend_from_slice(&24u16.to_le_bytes());
            for v in [0u32, (row * h as usize) as u32, 2835, 2835, 0, 0] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            for y in (0..h).rev() {
                let start = b.len();
                for x in 0..w {
                    let p = px[(y * w + x) as usize];
                    b.extend_from_slice(&[(p & 0xFF) as u8, ((p >> 8) & 0xFF) as u8, ((p >> 16) & 0xFF) as u8]);
                }
                b.resize(start + row, 0);
            }
            std::fs::write(std::path::Path::new(&dir).join(format!("{name}.bmp")), b).unwrap();
        }

        #[test]
        fn the_panel_is_drawn_with_its_strip_text_and_progress_bar() {
            use super::super::{line, with_bar};
            let lines = vec![
                line("BenchFlight v0.1.0 · city_60s", Tone::Title),
                with_bar("Recording · Run 2 / 3 · 38.4 / 60.0 s", Tone::Good, 38.4, 60.0),
                line("Live: 31.4 FPS average so far", Tone::Dim),
                line("Next: Measured Run 3 / 3", Tone::Dim),
                line("Background load before a run: ELEVATED_BACKGROUND_LOAD", Tone::Warn),
                line("F6 = Cancel", Tone::Dim),
            ];
            for dpi in [96, 144] {
                let (w, h, px) = render(&lines, dpi);
                snapshot(&format!("recording_{dpi}dpi"), w, h, &px);
                let at = |x: i32, y: i32| px[(y * w + x) as usize];
                assert_eq!(at(w - 2, h - 2), dib(BACKGROUND), "background");
                assert_eq!(at(0, h / 2), dib(ACCENT), "accent strip on the left");
                // The bar: green up to 64 %, the track after it.
                let fonts = Fonts::new(dpi);
                let l = layout(&lines, &fonts);
                let (by, f) = l.lines[1].bar.unwrap();
                let (x0, x1) = (scale(STRIP, dpi) + scale(PAD, dpi), w - scale(PAD, dpi));
                let y = by + scale(BAR_H, dpi) / 2;
                let done = x0 + ((x1 - x0) as f64 * f).round() as i32;
                assert_eq!(at(x0 + 2, y), dib(color(Tone::Good)), "filled part");
                assert_eq!(at(done - 2, y), dib(color(Tone::Good)));
                assert_eq!(at(done + 2, y), dib(TRACK), "rest of the track");
                assert_eq!(at(x1 - 2, y), dib(TRACK));
                // Every line has text drawn in it (pixels that are not the background).
                for p in &l.lines {
                    let inked = (p.y..p.y + scale(12, dpi))
                        .flat_map(|y| (x0..w).map(move |x| (x, y)))
                        .filter(|&(x, y)| at(x, y) != dib(BACKGROUND) && at(x, y) != dib(TRACK))
                        .count();
                    assert!(inked > 20, "line at y {} has {inked} text pixels", p.y);
                }
            }
            // The other stages for a look by eye.
            let shots: [(&str, Vec<Line>); 3] = [
                ("ready", vec![line("BenchFlight v0.1.0 · city_60s", Tone::Title), line("Ready · Press F6 to start (prewarm + 3 runs)", Tone::Text)]),
                (
                    "done",
                    vec![
                        line("BenchFlight v0.1.0 · city_60s", Tone::Title),
                        line("Done! Avg 31.6 FPS · 1% Low 22.0", Tone::Good),
                        line("3 valid run(s) · saved to VIrage\\results\\20261214-101500Z_city_60s", Tone::Dim),
                        line("Press F6 for a new series", Tone::Dim),
                    ],
                ),
                (
                    "failed",
                    vec![
                        line("BenchFlight v0.1.0", Tone::Title),
                        line("BenchFlight is off for this session", Tone::Bad),
                        line("build check failed: identity: the image is not title build 1.0.2.1", Tone::Dim),
                        line("Details: VIrage.log", Tone::Dim),
                    ],
                ),
            ];
            for (name, l) in shots {
                let (w, h, px) = render(&l, 96);
                assert_eq!(px[(w * h - 1) as usize], dib(BACKGROUND));
                snapshot(name, w, h, &px);
            }
        }

        #[test]
        fn the_window_is_topmost_click_through_never_activated_and_starts_hidden() {
            let hwnd = create().unwrap();
            // SAFETY: the window made above, on this thread.
            let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
            for (bit, name) in [
                (WS_EX_TOPMOST, "topmost"),
                (WS_EX_LAYERED, "layered"),
                (WS_EX_TRANSPARENT, "click-through"),
                (WS_EX_NOACTIVATE, "never activated"),
                (WS_EX_TOOLWINDOW, "no taskbar button"),
            ] {
                assert_eq!(ex & bit, bit, "{name}");
            }
            // SAFETY: as above.
            assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0, "hidden until there is something to show");
            // A click on the panel goes to the window below it.
            // SAFETY: our own window procedure, called directly.
            let hit = unsafe { wndproc(hwnd, WM_NCHITTEST, 0, 0) };
            assert_eq!(hit, HTTRANSPARENT as LRESULT);
            // SAFETY: as above.
            assert_eq!(unsafe { wndproc(hwnd, WM_MOUSEACTIVATE, 0, 0) }, MA_NOACTIVATE as LRESULT);
            // SAFETY: as above.
            unsafe { DestroyWindow(hwnd) };
            // A second window of the same class can be made (class registered once).
            let again = create().unwrap();
            // SAFETY: as above.
            unsafe { DestroyWindow(again) };
        }

        #[test]
        fn the_panel_grows_with_its_text_and_scales_with_the_dpi() {
            let lines = vec![
                super::super::line("BenchFlight v0.1.0 · city_60s", Tone::Title),
                super::super::with_bar("Recording · Run 2 / 3 · 38.4 / 60.0 s", Tone::Good, 38.4, 60.0),
                super::super::line("Next: Measured Run 3 / 3", Tone::Dim),
            ];
            let f96 = Fonts::new(96);
            let a = layout(&lines, &f96);
            assert_eq!(a.lines.len(), 3);
            assert!(a.w >= MIN_W && a.w <= MAX_W, "{}", a.w);
            assert!(a.h > 3 * 14 && a.h < 140, "{}", a.h);
            assert!(a.lines[1].bar.is_some_and(|(y, f)| y > a.lines[1].y && (f - 0.64).abs() < 1e-9));
            assert!(a.lines.windows(2).all(|p| p[1].y > p[0].y), "lines go down");
            let b = layout(&lines, &Fonts::new(192));
            assert!(b.h > a.h * 17 / 10, "{} vs {}", b.h, a.h);
            // A line wider than the panel ends in an ellipsis.
            let long = vec![super::super::line("x".repeat(400), Tone::Text)];
            let c = layout(&long, &f96);
            assert_eq!(c.w, MAX_W);
            assert_eq!(c.lines[0].text.last(), Some(&0x2026));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(phase: Phase) -> Status {
        Status { phase, run_id: 7, warmup_s: 10.0, duration_s: 60.0, ..idle_status() }
    }

    fn series_view(stage: Stage) -> View {
        View {
            route: "city_60s".into(),
            plan: vec![RunKind::Prewarm, RunKind::Measured(1), RunKind::Measured(2), RunKind::Measured(3)],
            runs_total: 3,
            warmup_s: 10.0,
            duration_s: 60.0,
            pause_s: 5.0,
            stage,
            ..View::default()
        }
    }

    fn texts(v: &View, st: &Status) -> Vec<String> {
        lines(v, st, Instant::now()).into_iter().map(|l| l.text).collect()
    }

    #[test]
    fn every_stage_says_what_happens_and_what_comes_next() {
        let now = Instant::now();
        let ready = series_view(Stage::Ready { since: now });
        let t = texts(&ready, &idle_status());
        assert_eq!(t[0], format!("BenchFlight v{} · city_60s", env!("CARGO_PKG_VERSION")));
        assert_eq!(t[1], "Ready · Press F6 to start (prewarm + 3 runs)");

        let mut st = status(Phase::Warmup);
        st.warmup_t_s = 6.2;
        let t = texts(&series_view(Stage::Flying { index: 1 }), &st);
        assert_eq!(t[1], "Warm-up · 6.2 / 10.0 s (not measured)");
        assert_eq!(t[2], "Next: Recording · Run 1 / 3");
        assert!(t.contains(&"F6 = Cancel".to_owned()), "{t:?}");

        let mut st = status(Phase::Measuring);
        st.route_t_s = 38.4;
        st.measured_frames = 1206;
        let l = lines(&series_view(Stage::Flying { index: 2 }), &st, now);
        assert_eq!(l[1].text, "Recording · Run 2 / 3 · 38.4 / 60.0 s");
        assert!((l[1].bar.unwrap() - 0.64).abs() < 1e-9, "a progress bar");
        assert_eq!(l[2].text, "Live: 31.4 FPS average so far");
        assert_eq!(l[3].text, "Next: Measured Run 3 / 3");
        // 21.6 s of this run, then one more run of 5 + 3 + 10 + 60 s.
        assert_eq!(l[4].text, "Series ≈ 1:40 left");

        let t = texts(&series_view(Stage::Flying { index: 0 }), &st);
        assert_eq!(t[1], "Prewarm Run (not measured) · 38.4 / 60.0 s");
        assert_eq!(t[2], "Next: Measured Run 1 / 3");
        let t = texts(&series_view(Stage::Flying { index: 3 }), &st);
        assert_eq!(t[3], "Next: restore player & finish");
        let t = texts(&series_view(Stage::Flying { index: 3 }), &status(Phase::Restoring));
        assert_eq!(t[1], "Restoring player & writing CSV / JSON…");

        let v = series_view(Stage::Pause { next: 3, until: now + Duration::from_millis(3200) });
        let t = lines(&v, &idle_status(), now).into_iter().map(|l| l.text).collect::<Vec<_>>();
        assert_eq!(t[1], "Settling · Next: Run 3 / 3 in 3.2 s");

        let mut v = series_view(Stage::Finished(Outcome {
            tone: Tone::Good,
            headline: "Done! Avg 35.8 FPS · 1% Low 26.4".into(),
            detail: "Saved to results\\x".into(),
            since: now,
        }));
        v.warnings.push("Background: ELEVATED_BACKGROUND_LOAD (background_cpu_avg=12.4%)".into());
        let l = lines(&v, &idle_status(), now);
        assert_eq!((l[1].text.as_str(), l[1].tone), ("Done! Avg 35.8 FPS · 1% Low 26.4", Tone::Good));
        assert_eq!(l[2].text, "Saved to results\\x");
        assert_eq!(l[3].text, "Press F6 for a new series");
        assert_eq!(l[4].tone, Tone::Warn, "warnings stay with the result");
        assert!(!l.iter().any(|x| x.text.ends_with("= Cancel")), "nothing to cancel");

        let failed = View { stage: Stage::Failed { reason: "build check failed: x".into(), since: now }, ..View::default() };
        let l = lines(&failed, &idle_status(), now);
        assert_eq!((l[1].text.as_str(), l[1].tone), ("BenchFlight is off for this session", Tone::Bad));
        assert_eq!(l[2].text, "build check failed: x");

        let mut harness = series_view(Stage::Waiting { startup: true });
        harness.harness = true;
        let t = texts(&harness, &idle_status());
        assert_eq!(t[1], "Waiting for the world and the end of the story introduction");
        assert_eq!(t[2], "Harness mode: the series starts by itself");
    }

    #[test]
    fn between_runs_hides_the_overlay_while_frames_are_measured() {
        let now = Instant::now();
        let v = series_view(Stage::Flying { index: 1 });
        let mut st = status(Phase::Warmup);
        st.warmup_t_s = 7.9;
        assert!(wanted(OverlayMode::BetweenRuns, &v, &st, now), "early in the warm-up");
        st.warmup_t_s = 8.1;
        assert!(!wanted(OverlayMode::BetweenRuns, &v, &st, now), "2 s before the measurement");
        assert!(wanted(OverlayMode::On, &v, &st, now));
        let measuring = status(Phase::Measuring);
        assert!(!wanted(OverlayMode::BetweenRuns, &v, &measuring, now));
        assert!(wanted(OverlayMode::On, &v, &measuring, now));
        for phase in [Phase::Restoring, Phase::Releasing, Phase::Idle] {
            assert!(wanted(OverlayMode::BetweenRuns, &v, &status(phase), now), "{phase:?}");
        }
        assert!(!wanted(OverlayMode::Off, &v, &status(Phase::Restoring), now));
        // A notice is still hidden while measuring.
        let mut n = v.clone();
        n.notice = Some(("x".into(), now));
        assert!(!wanted(OverlayMode::BetweenRuns, &n, &measuring, now));
    }

    #[test]
    fn stages_that_wait_for_nobody_leave_the_screen_after_a_while() {
        let t0 = Instant::now();
        let idle = idle_status();
        let at = |v: &View, d: Duration| wanted(OverlayMode::On, v, &idle, t0 + d);
        let ready = series_view(Stage::Ready { since: t0 });
        assert!(at(&ready, Duration::ZERO) && !at(&ready, READY_SHOWN));
        let failed = View { stage: Stage::Failed { reason: "x".into(), since: t0 }, ..View::default() };
        assert!(at(&failed, Duration::from_secs(1)) && !at(&failed, FAILED_SHOWN));
        let done = series_view(Stage::Finished(Outcome { tone: Tone::Good, headline: "x".into(), detail: String::new(), since: t0 }));
        assert!(at(&done, Duration::from_secs(60)) && !at(&done, FINISHED_SHOWN));
        assert!(!at(&View::default(), Duration::ZERO), "nothing while the game is still loading");
        // A refused hotkey shows its notice although the stage is over.
        let mut late = ready.clone();
        late.notice = Some(("F6 ignored".into(), t0 + Duration::from_secs(30)));
        assert!(at(&late, Duration::from_secs(31)) && !at(&late, Duration::from_secs(31) + NOTICE_SHOWN));
        // The series stages stay as long as they last.
        assert!(at(&series_view(Stage::Flying { index: 1 }), Duration::from_secs(3600)));
    }

    #[test]
    fn the_panel_keeps_the_newest_warnings_once_each() {
        let mut v = View::default();
        for t in ["a", "b", "a", "c", "d"] {
            add_warning(&mut v, t.to_owned());
        }
        assert_eq!(v.warnings, ["b", "c", "d"]);
    }

    #[test]
    fn a_run_records_whether_the_overlay_was_on_screen_while_it_measured() {
        let mut st = status(Phase::Warmup);
        st.run_id = 41;
        note_shown(&st);
        assert!(!shown_while_measuring(41), "the warm-up does not count");
        st.phase = Phase::Measuring;
        note_shown(&st);
        assert!(shown_while_measuring(41));
        assert!(!shown_while_measuring(42) && !shown_while_measuring(40));
        // The record carries the mode in effect; `off` was never on screen.
        set_mode(OverlayMode::BetweenRuns);
        assert_eq!(record(41), Some(OverlayRecord { mode: OverlayMode::BetweenRuns, shown_while_measuring: true }));
        assert_eq!(record(42).map(|r| r.shown_while_measuring), Some(false));
        set_mode(OverlayMode::Off);
        assert_eq!(record(41), Some(OverlayRecord { mode: OverlayMode::Off, shown_while_measuring: false }));
    }
}
