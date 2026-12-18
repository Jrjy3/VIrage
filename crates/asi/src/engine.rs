// SPDX-License-Identifier: GPL-3.0-or-later
//! The flight state machine. Pure logic, no title access: it is driven by
//! engine frames (`on_frame`, from the camera hook), by script-thread
//! acknowledgements (`order` / `ack`, see `script.rs`) and by the worker
//! (`start` / `cancel` / `take_result`). Everything here is unit tested
//! against a simulated title.
//!
//! Phases of one run:
//! * `Warmup`: the camera hovers at the route start (cut on the first
//!   frames), environment lock and player follow are established; ends after
//!   `warmup_s` of unpaused time, with the last second free of streaming
//!   waits. Never measured; summarized for the cold-cache check.
//! * `Measuring`: one sample per engine frame (dedup by the title's frame QPC
//!   stamp); route time advances with frame time except during streaming
//!   waits; a user/menu/system pause, an engine stall, a too long streaming
//!   wait (or any, with `strict_sys_pause`) invalidates the run.
//! * `Restoring`: the camera holds the last pose while the script thread
//!   returns the player and the environment.
//! * `Releasing`: a few frames hand the camera back to the title with the
//!   cut flag set, then `Done`.

use std::sync::Arc;

use benchflight_model::analysis::{STREAMING_BIT, WarmupSummary};
use benchflight_model::config::RunKind;
use benchflight_model::math::Vec3;
use benchflight_model::reasons;
use benchflight_model::report::{FrameSample, StoryIntro};
use benchflight_model::route::{ArcSpline, FlightRoute};
pub use benchflight_model::scenario::Pose;
use benchflight_model::scenario::{PlayerMode, ScenarioPass};

use crate::envlock::EnvTarget;
use crate::player::{BEHIND_M, follow_target};
use crate::title::SYS_PAUSE_HARD;

/// Frames with the camera-cut flag when the camera jumps.
pub const CUT_FRAMES: u8 = 3;
/// Streaming-free time required at the end of the warm-up.
pub const QUIET_MS: f64 = 1_000.0;
/// Extra warm-up time allowed for the world to settle before giving up.
pub const SETTLE_LIMIT_S: f64 = 60.0;
/// A longer frame means the engine stopped (minimized, debugger, hang).
pub const MAX_FRAME_MS: f64 = 10_000.0;
/// Frames of real time to wait for the script thread's restore.
pub const RESTORE_TIMEOUT_MS: f64 = 10_000.0;
/// The player must be this close to its target before measuring starts.
pub const PLAYER_READY_M: f32 = 2.0;
/// Follow check during the measurement (camera ahead of the player).
pub const FOLLOW_MIN_BEHIND_M: f32 = 1.0;
pub const FOLLOW_MAX_DISTANCE_M: f32 = 12.0;
/// Consecutive bad follow frames tolerated (script tick trails a frame).
pub const FOLLOW_GRACE_FRAMES: u32 = 30;

/// Everything one run needs; built by the worker.
#[derive(Clone, Debug)]
pub struct Plan {
    pub kind: RunKind,
    pub route: FlightRoute,
    pub spline: ArcSpline,
    pub env: EnvTarget,
    /// Optional general scenario pass (e.g. VIrage [`benchflight_model::scenario::TrackPass`]).
    /// When `Some`, pose, roll, duration, warm-up, FOV, player mode,
    /// environment schedule and checkpoints delegate to `pass`.
    pub pass: Option<Arc<dyn ScenarioPass>>,
    pub strict_sys_pause: bool,
    pub max_streaming_pause_ms: f64,
    pub max_frames: usize,
    /// Optional fixed route timestamps (`t_s`) held AFTER the measured window
    /// closes for non-invasive verification snapshots (never part of frames).
    pub snapshot_times_s: Vec<f64>,
}

impl Plan {
    /// Builds a [`Plan`] driven by any [`ScenarioPass`] at full per-render-frame
    /// cadence.
    pub fn from_pass(
        kind: RunKind,
        pass: Arc<dyn ScenarioPass>,
        strict_sys_pause: bool,
        max_streaming_pause_ms: f64,
        max_frames: usize,
    ) -> Self {
        let env = EnvTarget::from_state(&pass.env_schedule().at(0.0));
        let route = FlightRoute {
            name: pass.name().to_owned(),
            warmup_s: pass.warmup_s(),
            duration_s: pass.duration_s(),
            speed_kmh: 0.0,
            fov_deg: pass.fov_deg(),
            pitch_deg: 0.0,
            look_ahead_m: 1.0,
            time_of_day: env.time,
            weather: env.weather.clone(),
            disable_dof: pass.disable_dof(),
            player_flight: pass.player_mode() == PlayerMode::FollowBehind,
            static_camera: false,
            look_at: None,
            yaw_deg: None,
            waypoints: Vec::new(),
            camera_path: Vec::new(),
            ignored: Vec::new(),
        };
        let spline = ArcSpline::build(&[Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)])
            .expect("placeholder unit spline");
        Self {
            kind,
            route,
            spline,
            env,
            pass: Some(pass),
            strict_sys_pause,
            max_streaming_pause_ms,
            max_frames,
            snapshot_times_s: Vec::new(),
        }
    }

    /// An empty frame buffer with room for every frame the run may record.
    pub fn frame_buffer(&self) -> Vec<FrameSample> {
        Vec::with_capacity(self.max_frames)
    }

    pub fn speed_mps(&self) -> f64 {
        if let Some(pass) = &self.pass {
            pass.speed_mps()
        } else {
            self.route.speed_mps(self.spline.total_len())
        }
    }

    pub fn duration_s(&self) -> f64 {
        self.pass.as_ref().map_or(self.route.duration_s, |p| p.duration_s())
    }

    pub fn warmup_s(&self) -> f64 {
        self.pass.as_ref().map_or(self.route.warmup_s, |p| p.warmup_s())
    }

    pub fn fov_deg(&self) -> Option<f32> {
        self.pass.as_ref().map_or(self.route.fov_deg, |p| p.fov_deg())
    }

    pub fn player_flight(&self) -> bool {
        self.pass
            .as_ref()
            .map_or(self.route.player_flight, |p| p.player_mode() == PlayerMode::FollowBehind)
    }

    pub fn disable_dof(&self) -> bool {
        self.pass.as_ref().map_or(self.env.disable_dof, |p| p.disable_dof())
    }

    pub fn checkpoints_s(&self) -> &[f64] {
        self.pass.as_ref().map_or(&[], |p| p.checkpoints_s())
    }

    /// Camera pose at route time `t_s` (clamped to the pass duration, so
    /// the last frame sits exactly at the end of the measured distance).
    pub fn pose(&self, t_s: f64) -> Pose {
        if let Some(pass) = &self.pass {
            return pass.sample(t_s);
        }
        let s = t_s.clamp(0.0, self.route.duration_s) * self.speed_mps();
        Pose {
            pos: self.spline.sample_pos(s),
            forward: self
                .spline
                .sample_forward(s, self.route.look_ahead_m, self.route.pitch_deg),
        }
    }

    /// Camera roll around its forward axis in radians at pass time `t_s`.
    pub fn roll_rad(&self, t_s: f64) -> f32 {
        self.pass.as_ref().map_or(0.0, |p| p.roll_rad(t_s))
    }

    /// Effective environment target at pass time `t_s`.
    pub fn env_at(&self, t_s: f64) -> EnvTarget {
        if let Some(pass) = &self.pass {
            EnvTarget::from_state(&pass.env_schedule().at(t_s))
        } else {
            self.env.clone()
        }
    }

    /// Frame buffer capacity for a pass of `duration_s` seconds: room for
    /// 1000 fps (plus streaming time), at most 400 000 samples (~19 MB).
    pub fn frame_capacity_for_duration(duration_s: f64, max_streaming_pause_ms: f64) -> usize {
        let seconds = duration_s + 30.0 + max_streaming_pause_ms.max(0.0) / 1000.0;
        ((seconds * 1000.0) as usize).clamp(10_000, 400_000)
    }

    /// Frame buffer for the measurement: room for 1000 fps (plus streaming
    /// time), at most 400 000 samples (~19 MB).
    pub fn frame_capacity(route: &FlightRoute, max_streaming_pause_ms: f64) -> usize {
        Self::frame_capacity_for_duration(route.duration_s, max_streaming_pause_ms)
    }
}

/// What the camera hook writes into this frame's `camFrame`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraWrite {
    /// `None`: leave the title's camera pose alone (release frames).
    pub pose: Option<Pose>,
    pub roll_rad: f32,
    pub fov_deg: Option<f32>,
    pub cut: bool,
    pub disable_dof: bool,
}

/// Per-frame title state read by the camera hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInput {
    /// The title's QPC stamp of the current engine frame.
    pub qpc: u64,
    pub qpc_freq: u64,
    pub sys_pause: u8,
    /// User, menu or front-end pause (or system pause reason 1).
    pub paused: bool,
}

/// Instruction for the script thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    None,
    Run {
        run_id: u64,
        /// The run's kind (its name in log lines); `None` only without a plan.
        kind: Option<RunKind>,
        env: EnvTarget,
        /// Player target (player flight) or `None` (camera flight).
        follow: Option<Vec3>,
    },
    Restore {
        run_id: u64,
    },
}

/// Result of returning player and environment.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RestoreAck {
    /// `None`: the player was never moved.
    pub player: Option<bool>,
    /// Distance between the player's position before and after the run.
    pub error_m: Option<f64>,
    pub environment: Option<bool>,
}

/// Script-thread report for the current order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ack {
    pub run_id: u64,
    pub env_applied: bool,
    pub weather_applied: bool,
    pub weather_failed: bool,
    pub notes: Vec<String>,
    pub player_bound: bool,
    pub placed: u64,
    pub player_pos: Option<Vec3>,
    pub failure: Option<String>,
    pub restore: Option<RestoreAck>,
    /// The title's story introduction at the run's first script tick.
    pub story_intro: Option<StoryIntro>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Warmup,
    Measuring,
    /// Post-measurement fixed-pose hold for non-invasive verification snapshots
    /// (measured window is already closed; zero frames are added here).
    Snapshots,
    Restoring,
    Releasing,
    Done,
}

impl Phase {
    pub fn active(self) -> bool {
        !matches!(self, Self::Idle | Self::Done)
    }
}

/// Snapshot for the worker (progress, watchdog, telemetry clock).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Status {
    pub phase: Phase,
    pub run_id: u64,
    pub kind: Option<RunKind>,
    pub frames_seen: u64,
    pub measured_frames: usize,
    pub warmup_t_s: f64,
    pub warmup_s: f64,
    pub route_t_s: f64,
    pub duration_s: f64,
    /// QPC of the frame before the first measured frame (time origin of
    /// `elapsed_ms` and of the telemetry samples).
    pub measure_start_qpc: Option<u64>,
    pub restore_pending: bool,
    /// A finished run waits in `take_result`.
    pub result_ready: bool,
    /// Active post-measurement verification snapshot pose (`Some(idx)` in `Phase::Snapshots`).
    pub snapshot_index: Option<u32>,
    pub snapshot_total: u32,
    /// Route timestamp `t_s` of the currently held snapshot pose.
    pub snapshot_t_s: f64,
    /// True once cut frames for the current snapshot pose have settled and the
    /// worker may capture the client window.
    pub snapshot_ready: bool,
}

/// A started run.
#[derive(Debug)]
pub struct Started {
    pub run_id: u64,
    /// The plan of the run before, handed out so that the caller frees it
    /// outside the engine lock.
    pub previous_plan: Option<Plan>,
}

/// One finished run.
#[derive(Clone, Debug)]
pub struct RunResult {
    pub run_id: u64,
    pub kind: RunKind,
    pub frames: Vec<FrameSample>,
    pub warmup: WarmupSummary,
    /// Machine-readable reason (`None` = valid).
    pub invalid_reason: Option<String>,
    pub notes: Vec<String>,
    pub route_time_s: f64,
    pub duplicate_commits: u64,
    pub restore: Option<RestoreAck>,
    pub weather_applied: bool,
    /// The title's story introduction when the run started (`None`: not
    /// checked, the script side never ticked for this run).
    pub story_intro: Option<StoryIntro>,
    /// QPC of the warm-up frame that started the measurement: the measured
    /// window is `(measure_start_qpc, measure_end_qpc]`.
    pub measure_start_qpc: Option<u64>,
    /// QPC of the last recorded frame.
    pub measure_end_qpc: Option<u64>,
    /// `(checkpoint_s, qpc)` pairs recorded as pass time crossed each
    /// checkpoint declared by [`Plan::checkpoints_s`].
    pub checkpoint_qpcs: Vec<(f64, u64)>,
}

impl RunResult {
    pub fn valid(&self) -> bool {
        self.invalid_reason.is_none()
    }
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

#[derive(Default)]
pub struct Engine {
    phase: Option<Phase>,
    plan: Option<Plan>,
    run_id: u64,
    last_qpc: Option<u64>,
    last_out: Option<CameraWrite>,
    last_pose: Option<Pose>,
    last_roll_rad: f32,
    follow: Option<Vec3>,
    frames_seen: u64,
    warm_t_ms: f64,
    warm_quiet_ms: f64,
    warm_total_ms: f64,
    cut_left: u8,
    warmup: WarmupSummary,
    frames: Vec<FrameSample>,
    elapsed_ms: f64,
    route_t_s: f64,
    measure_start_qpc: Option<u64>,
    measure_end_qpc: Option<u64>,
    checkpoint_idx: usize,
    checkpoint_qpcs: Vec<(f64, u64)>,
    stream_ms: f64,
    in_stream: bool,
    duplicate_commits: u64,
    follow_bad: u32,
    min_behind: Option<f32>,
    max_distance: f32,
    restore_wait_ms: f64,
    snapshot_idx: usize,
    snapshot_cut_left: u8,
    snapshot_wait_ms: f64,
    snapshot_stream_clear: bool,
    release_left: u8,
    restore_pending: Option<u64>,
    invalid: Option<String>,
    notes: Vec<String>,
    ack: Ack,
    restore: Option<RestoreAck>,
    /// The first state the script side reported for this run.
    story_intro: Option<StoryIntro>,
    result: Option<RunResult>,
}

impl Engine {
    pub fn phase(&self) -> Phase {
        self.phase.unwrap_or(Phase::Idle)
    }

    /// Starts a run (worker thread, under the engine lock). The frame
    /// buffer comes from [`Plan::frame_buffer`], allocated by the caller
    /// before it took the lock, so neither the frame hook nor this call
    /// allocates while the render thread may wait for the lock. The run
    /// never records more frames than the buffer holds.
    pub fn start_with_buffer(&mut self, mut plan: Plan, frames: Vec<FrameSample>) -> Result<Started, &'static str> {
        if self.phase().active() {
            return Err(reasons::RUN_ALREADY_ACTIVE);
        }
        if self.restore_pending.is_some() {
            return Err(reasons::PREVIOUS_RUN_NOT_RESTORED);
        }
        plan.max_frames = plan.max_frames.min(frames.capacity());
        let checkpoint_qpcs = Vec::with_capacity(plan.checkpoints_s().len());
        let run_id = self.run_id + 1;
        let previous_plan = self.plan.take();
        // `last_qpc` starts empty: the first warm-up frame is only the time
        // origin, so a long gap without frames before the start (window
        // minimized) is never counted as warm-up time.
        *self = Self {
            phase: Some(Phase::Warmup),
            run_id,
            cut_left: CUT_FRAMES,
            frames,
            checkpoint_qpcs,
            plan: Some(plan),
            ..Self::default()
        };
        Ok(Started { run_id, previous_plan })
    }

    /// [`Engine::start_with_buffer`] with a buffer allocated here (tests).
    #[cfg(test)]
    pub fn start(&mut self, plan: Plan) -> Result<Started, &'static str> {
        let frames = plan.frame_buffer();
        self.start_with_buffer(plan, frames)
    }

    /// Ends an active warm-up or measurement as invalid (player and
    /// environment are restored first), or cuts short the post-measurement
    /// snapshot phase directly into restore without invalidating the completed
    /// measurement.
    pub fn cancel(&mut self, reason: &str) {
        match self.phase() {
            Phase::Warmup | Phase::Measuring => self.fail(reason),
            Phase::Snapshots => {
                self.note(format!("verification snapshots aborted ({reason})"));
                self.phase = Some(Phase::Restoring);
                self.restore_wait_ms = 0.0;
            }
            _ => {}
        }
    }

    /// Invalidates the warm-up or measurement in flight and starts the
    /// restore. Once the measurement is complete (restore, release) nothing
    /// that happens can touch a measured frame any more: the caller's note
    /// records it, and the run keeps its result (as with `force_finish`).
    fn fail(&mut self, reason: &str) {
        if !matches!(self.phase(), Phase::Warmup | Phase::Measuring) {
            return;
        }
        if self.invalid.is_none() {
            self.invalid = Some(reason.to_owned());
        }
        self.phase = Some(Phase::Restoring);
        self.restore_wait_ms = 0.0;
    }

    fn note(&mut self, n: String) {
        if !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }

    pub fn status(&self) -> Status {
        let plan = self.plan.as_ref();
        Status {
            phase: self.phase(),
            run_id: self.run_id,
            kind: plan.map(|p| p.kind),
            frames_seen: self.frames_seen,
            measured_frames: self.frames.len(),
            warmup_t_s: self.warm_t_ms / 1000.0,
            warmup_s: plan.map_or(0.0, Plan::warmup_s),
            route_t_s: self.route_t_s,
            duration_s: plan.map_or(0.0, Plan::duration_s),
            measure_start_qpc: self.measure_start_qpc,
            restore_pending: self.restore_pending.is_some(),
            result_ready: self.result.is_some(),
            snapshot_index: (self.phase() == Phase::Snapshots).then_some(self.snapshot_idx as u32),
            snapshot_total: plan.map_or(0, |p| p.snapshot_times_s.len() as u32),
            snapshot_t_s: plan
                .and_then(|p| p.snapshot_times_s.get(self.snapshot_idx).copied())
                .unwrap_or(0.0),
            snapshot_ready: self.phase() == Phase::Snapshots
                && self.snapshot_cut_left == 0
                && self.snapshot_stream_clear,
        }
    }

    /// Worker thread: steps past the currently held post-measurement snapshot
    /// pose into the next snapshot pose (or `Phase::Restoring` after the last),
    /// ignoring stale completions if a timeout already advanced past `expected_idx`.
    pub fn advance_snapshot(&mut self, expected_idx: u32) {
        if self.phase() != Phase::Snapshots || self.snapshot_idx != expected_idx as usize {
            return;
        }
        self.step_snapshot();
    }

    fn step_snapshot(&mut self) {
        let total = self.plan.as_ref().map_or(0, |p| p.snapshot_times_s.len());
        self.snapshot_idx += 1;
        if self.snapshot_idx >= total {
            self.phase = Some(Phase::Restoring);
            self.restore_wait_ms = 0.0;
        } else {
            self.snapshot_cut_left = CUT_FRAMES;
            self.snapshot_wait_ms = 0.0;
            self.snapshot_stream_clear = false;
        }
    }

    /// Camera hook, once per `CommitRenderedFrame` call.
    pub fn on_frame(&mut self, f: &FrameInput, player_pos: &dyn Fn() -> Option<Vec3>) -> Option<CameraWrite> {
        if !self.phase().active() {
            self.last_qpc = Some(f.qpc);
            return None;
        }
        let dt_ms = match self.last_qpc {
            Some(q) if f.qpc == q => {
                if self.phase() == Phase::Measuring {
                    self.duplicate_commits += 1;
                }
                return self.last_out;
            }
            Some(q) if f.qpc > q && f.qpc_freq > 0 => round4((f.qpc - q) as f64 * 1000.0 / f.qpc_freq as f64),
            Some(_) => {
                self.last_qpc = Some(f.qpc);
                self.note("engine frame clock went backwards".into());
                self.fail(reasons::CLOCK_ANOMALY);
                return self.last_out;
            }
            None => 0.0,
        };
        self.last_qpc = Some(f.qpc);
        self.frames_seen += 1;
        let out = match self.phase() {
            Phase::Warmup => self.warmup_frame(f, dt_ms),
            Phase::Measuring => self.measure_frame(f, dt_ms, player_pos),
            Phase::Snapshots => self.snapshot_frame(f, dt_ms),
            Phase::Restoring => self.restore_frame(dt_ms),
            Phase::Releasing => self.release_frame(),
            Phase::Idle | Phase::Done => None,
        };
        self.last_out = out;
        out
    }

    fn hold(&self) -> Option<CameraWrite> {
        let plan = self.plan.as_ref()?;
        Some(CameraWrite {
            pose: self.last_pose,
            roll_rad: self.last_roll_rad,
            fov_deg: plan.fov_deg(),
            cut: false,
            disable_dof: plan.disable_dof(),
        })
    }

    fn set_pose(&mut self, pose: Pose, roll_rad: f32) {
        self.last_pose = Some(pose);
        self.last_roll_rad = roll_rad;
        let flight = self.plan.as_ref().is_some_and(Plan::player_flight);
        self.follow = if flight { follow_target(pose.pos, pose.forward) } else { None };
    }

    fn script_ready(&self) -> bool {
        let Some(plan) = self.plan.as_ref() else { return false };
        let a = &self.ack;
        if a.run_id != self.run_id {
            return false;
        }
        let env_ok = !plan.env.any() || a.env_applied;
        let player_ok = match self.follow {
            Some(target) => {
                a.player_bound && a.placed > 0 && a.player_pos.is_some_and(|p| p.dist(target) <= PLAYER_READY_M)
            }
            None => true,
        };
        env_ok && player_ok
    }

    fn warmup_frame(&mut self, f: &FrameInput, dt_ms: f64) -> Option<CameraWrite> {
        let (pose, roll_rad, warmup_s, fov, dof) = {
            let p = self.plan.as_ref()?;
            (p.pose(0.0), p.roll_rad(0.0), p.warmup_s(), p.fov_deg(), p.disable_dof())
        };
        self.set_pose(pose, roll_rad);
        self.warmup.push(dt_ms, f.sys_pause);
        self.warm_total_ms += dt_ms;
        let stalled = dt_ms > MAX_FRAME_MS;
        if stalled {
            // Not a failure here (the warm-up exists to absorb the first
            // loads), but no warm-up time either: one stalled frame must
            // not stand in for `warmup_s` of rendered frames.
            self.note(format!("engine stalled in the warm-up: one frame took {dt_ms:.0} ms; the warm-up started over"));
        }
        if f.paused || f.sys_pause & SYS_PAUSE_HARD != 0 || stalled {
            // Only unpaused time of running frames counts.
            self.warm_t_ms = 0.0;
            self.warm_quiet_ms = 0.0;
        } else {
            self.warm_t_ms += dt_ms;
            self.warm_quiet_ms = if f.sys_pause & STREAMING_BIT != 0 {
                0.0
            } else {
                self.warm_quiet_ms + dt_ms
            };
        }
        if self.warm_total_ms > (warmup_s + SETTLE_LIMIT_S) * 1000.0 {
            self.note(format!(
                "world did not settle: warm-up ran {:.1} s (paused, streaming or player not in place)",
                self.warm_total_ms / 1000.0
            ));
            self.fail(reasons::WORLD_NOT_SETTLED);
            return self.hold();
        }
        let cut = self.cut_left > 0;
        if cut {
            self.cut_left -= 1;
        }
        if !cut && self.warm_t_ms >= warmup_s * 1000.0 && self.warm_quiet_ms >= QUIET_MS && self.script_ready() {
            self.phase = Some(Phase::Measuring);
            self.measure_start_qpc = Some(f.qpc);
        }
        Some(CameraWrite {
            pose: Some(pose),
            roll_rad,
            fov_deg: fov,
            cut,
            disable_dof: dof,
        })
    }

    fn measure_frame(
        &mut self,
        f: &FrameInput,
        dt_ms: f64,
        player_pos: &dyn Fn() -> Option<Vec3>,
    ) -> Option<CameraWrite> {
        let (strict, max_stream, max_frames, duration, flight) = {
            let p = self.plan.as_ref()?;
            (
                p.strict_sys_pause,
                p.max_streaming_pause_ms,
                p.max_frames,
                p.duration_s(),
                p.player_flight(),
            )
        };
        if dt_ms > MAX_FRAME_MS {
            self.note(format!("engine stalled: one frame took {dt_ms:.0} ms"));
            self.fail(reasons::ENGINE_STALL);
            return self.hold();
        }
        if f.paused || f.sys_pause & SYS_PAUSE_HARD != 0 {
            self.note(format!(
                "world paused during the measurement at {:.2} s (sys_pause {:#04x})",
                self.elapsed_ms / 1000.0,
                f.sys_pause
            ));
            self.fail(reasons::PAUSED);
            return self.hold();
        }
        let (next_elapsed_ms, frame_dt_ms) = match self.measure_start_qpc {
            Some(start) if f.qpc >= start && f.qpc_freq > 0 => {
                let exact = round4((f.qpc - start) as f64 * 1000.0 / f.qpc_freq as f64);
                let delta = round4(exact - self.elapsed_ms);
                if delta > 0.0 {
                    (exact, delta)
                } else {
                    (round4(self.elapsed_ms + dt_ms), dt_ms)
                }
            }
            _ => (round4(self.elapsed_ms + dt_ms), dt_ms),
        };
        let streaming = f.sys_pause & STREAMING_BIT != 0;
        if streaming {
            if strict {
                self.note(format!("streaming wait at {:.2} s (strict_sys_pause)", self.elapsed_ms / 1000.0));
                self.fail(reasons::STREAMING_PAUSE_STRICT);
                return self.hold();
            }
            if !self.in_stream {
                self.in_stream = true;
                self.stream_ms = 0.0;
            }
            self.stream_ms += frame_dt_ms;
            if max_stream > 0.0 && self.stream_ms > max_stream {
                self.note(format!(
                    "streaming wait longer than {max_stream:.0} ms at {:.2} s",
                    self.elapsed_ms / 1000.0
                ));
                self.fail(reasons::STREAMING_PAUSE_TOO_LONG);
                return self.hold();
            }
        } else {
            self.in_stream = false;
            self.route_t_s += frame_dt_ms / 1000.0;
        }
        if self.frames.len() >= max_frames {
            self.note(format!("frame buffer full ({max_frames} frames)"));
            self.fail(reasons::FRAME_BUFFER_FULL);
            return self.hold();
        }
        self.elapsed_ms = next_elapsed_ms;
        let (pose, roll_rad) = {
            let p = self.plan.as_ref()?;
            (p.pose(self.route_t_s), p.roll_rad(self.route_t_s))
        };
        self.set_pose(pose, roll_rad);
        let ppos = player_pos();
        // `live` in the CSV means "the world simulated this frame": a player
        // exists and no engine pause bit is set.  During a streaming wait
        // the frame is still rendered (and recorded) but the world stands
        // still, so it is not live; the verifier rejects any row that claims
        // both (`csv_plausible`).
        self.frames.push(FrameSample {
            elapsed_ms: self.elapsed_ms,
            dt_ms: frame_dt_ms,
            pos: pose.pos,
            sys_pause: f.sys_pause,
            live: ppos.is_some() && f.sys_pause == 0,
        });
        self.measure_end_qpc = Some(f.qpc);
        if let Some(checkpoints) = self.plan.as_ref().map(Plan::checkpoints_s) {
            while let Some(&cp_s) = checkpoints.get(self.checkpoint_idx) {
                if self.route_t_s >= cp_s {
                    if self.checkpoint_qpcs.len() < self.checkpoint_qpcs.capacity() {
                        self.checkpoint_qpcs.push((cp_s, f.qpc));
                    }
                    self.checkpoint_idx += 1;
                } else {
                    break;
                }
            }
        }
        if flight {
            self.check_follow(pose, ppos);
            if self.invalid.is_some() {
                return self.hold();
            }
        }
        if self.route_t_s >= duration {
            let has_snaps = self
                .plan
                .as_ref()
                .is_some_and(|p| !p.snapshot_times_s.is_empty());
            if has_snaps && self.invalid.is_none() {
                self.phase = Some(Phase::Snapshots);
                self.snapshot_idx = 0;
                self.snapshot_cut_left = CUT_FRAMES;
                self.snapshot_wait_ms = 0.0;
                self.snapshot_stream_clear = false;
            } else {
                self.phase = Some(Phase::Restoring);
                self.restore_wait_ms = 0.0;
            }
        }
        let p = self.plan.as_ref()?;
        Some(CameraWrite {
            pose: Some(pose),
            roll_rad,
            fov_deg: p.fov_deg(),
            cut: false,
            disable_dof: p.disable_dof(),
        })
    }

    /// The player must trail the camera: behind it along the view direction
    /// and not too far away (the teleport of the last script tick).
    fn check_follow(&mut self, pose: Pose, player: Option<Vec3>) {
        let Some(dir) = pose.forward.normalize() else { return };
        let ok = player.is_some_and(|p| {
            let sep = pose.pos - p;
            let behind = sep.dot(dir);
            let dist = sep.len();
            self.min_behind = Some(self.min_behind.map_or(behind, |m| m.min(behind)));
            self.max_distance = self.max_distance.max(dist);
            behind >= FOLLOW_MIN_BEHIND_M && dist <= FOLLOW_MAX_DISTANCE_M
        });
        self.follow_bad = if ok { 0 } else { self.follow_bad + 1 };
        if self.follow_bad > FOLLOW_GRACE_FRAMES {
            self.note(format!(
                "player stopped following the camera ({} frames; expected {BEHIND_M} m behind, max {FOLLOW_MAX_DISTANCE_M} m)",
                self.follow_bad
            ));
            self.fail(reasons::PLAYER_FOLLOW_LOST);
        }
    }

    /// Holds one post-measurement fixed pose while the worker captures a
    /// non-invasive PNG snapshot. Never appends to `self.frames` or alters the
    /// sealed QPC measurement window. Times out after 3 s per pose so a stalled
    /// capture can never block restore.
    fn snapshot_frame(&mut self, f: &FrameInput, dt_ms: f64) -> Option<CameraWrite> {
        const SNAPSHOT_POSE_TIMEOUT_MS: f64 = 3_000.0;
        const SNAPSHOT_STREAM_SETTLE_MAX_MS: f64 = 1_500.0;
        let (pose, roll_rad, fov, dof) = {
            let p = self.plan.as_ref()?;
            let Some(&t_s) = p.snapshot_times_s.get(self.snapshot_idx) else {
                self.phase = Some(Phase::Restoring);
                self.restore_wait_ms = 0.0;
                return self.hold();
            };
            (p.pose(t_s), p.roll_rad(t_s), p.fov_deg(), p.disable_dof())
        };
        self.set_pose(pose, roll_rad);
        let cut = self.snapshot_cut_left > 0;
        if cut {
            self.snapshot_cut_left -= 1;
        } else {
            self.snapshot_wait_ms += dt_ms;
            if !self.snapshot_stream_clear
                && ((f.sys_pause & STREAMING_BIT) == 0 || self.snapshot_wait_ms >= SNAPSHOT_STREAM_SETTLE_MAX_MS)
            {
                self.snapshot_stream_clear = true;
                // Give the worker the full capture budget once streaming has settled.
                self.snapshot_wait_ms = 0.0;
            }
            if self.snapshot_stream_clear && self.snapshot_wait_ms > SNAPSHOT_POSE_TIMEOUT_MS {
                self.step_snapshot();
            }
        }
        Some(CameraWrite {
            pose: Some(pose),
            roll_rad,
            fov_deg: fov,
            cut,
            disable_dof: dof,
        })
    }

    fn restore_frame(&mut self, dt_ms: f64) -> Option<CameraWrite> {
        self.restore_wait_ms += dt_ms;
        if self.restore.is_some() || self.restore_wait_ms > RESTORE_TIMEOUT_MS {
            if self.restore.is_none() {
                self.note(format!(
                    "script thread did not confirm the restore within {:.0} s",
                    RESTORE_TIMEOUT_MS / 1000.0
                ));
            }
            self.phase = Some(Phase::Releasing);
            self.release_left = CUT_FRAMES;
        }
        self.hold()
    }

    fn release_frame(&mut self) -> Option<CameraWrite> {
        self.release_left = self.release_left.saturating_sub(1);
        if self.release_left == 0 {
            self.finish();
        }
        Some(CameraWrite {
            pose: None,
            roll_rad: 0.0,
            fov_deg: None,
            cut: true,
            disable_dof: false,
        })
    }

    fn finish(&mut self) {
        let Some(plan) = self.plan.as_ref() else { return };
        let kind = plan.kind;
        let flight = plan.player_flight();
        if let (Some(b), true) = (self.min_behind, flight) {
            let n = format!(
                "player follow: min {b:.2} m behind the camera, max distance {:.2} m",
                self.max_distance
            );
            self.note(n);
        }
        let restore = self.restore;
        match restore {
            None => {
                self.restore_pending = Some(self.run_id);
                if self.invalid.is_none() {
                    self.invalid = Some(reasons::RESTORE_NOT_CONFIRMED.into());
                }
            }
            Some(r) => {
                if flight && r.player != Some(true) && self.invalid.is_none() {
                    self.invalid = Some(reasons::RESTORE_FAILED.into());
                }
                if r.environment == Some(false) {
                    self.note("environment (time/weather/DoF) did not read back the saved values".into());
                }
            }
        }
        self.result = Some(RunResult {
            run_id: self.run_id,
            kind,
            frames: std::mem::take(&mut self.frames),
            warmup: self.warmup,
            invalid_reason: self.invalid.clone(),
            notes: self.notes.clone(),
            route_time_s: self.route_t_s,
            duplicate_commits: self.duplicate_commits,
            restore,
            weather_applied: self.ack.weather_applied,
            story_intro: self.story_intro,
            measure_start_qpc: self.measure_start_qpc,
            measure_end_qpc: self.measure_end_qpc,
            checkpoint_qpcs: std::mem::take(&mut self.checkpoint_qpcs),
        });
        self.phase = Some(Phase::Done);
    }

    /// Worker watchdog: no frames arrive any more (game hung, minimized
    /// without rendering). Ends the run now; the restore stays ordered and
    /// happens as soon as the script thread ticks again. Only a warm-up or
    /// measurement is invalidated: a run that already measured completely
    /// keeps its result (a missing restore confirmation still invalidates
    /// it in `finish`).
    pub fn force_finish(&mut self, reason: &str) {
        let phase = self.phase();
        if !phase.active() {
            return;
        }
        if matches!(phase, Phase::Warmup | Phase::Measuring) && self.invalid.is_none() {
            self.invalid = Some(reason.to_owned());
        }
        // Called by the worker's watchdog (`engine_stall`) and by the hook
        // fault handlers (`internal_error`).
        self.note(format!("run ended early during {phase:?}: {reason}"));
        self.finish();
    }

    pub fn take_result(&mut self) -> Option<RunResult> {
        self.result.take()
    }

    /// Order for the script thread (copied under the lock).
    pub fn order(&self) -> Order {
        match self.phase() {
            Phase::Warmup | Phase::Measuring | Phase::Snapshots => {
                let t_s = match self.phase() {
                    Phase::Measuring => self.route_t_s,
                    Phase::Snapshots => self
                        .plan
                        .as_ref()
                        .and_then(|p| p.snapshot_times_s.get(self.snapshot_idx).copied())
                        .unwrap_or(0.0),
                    _ => 0.0,
                };
                Order::Run {
                    run_id: self.run_id,
                    kind: self.plan.as_ref().map(|p| p.kind),
                    env: self.plan.as_ref().map(|p| p.env_at(t_s)).unwrap_or_default(),
                    follow: self.follow,
                }
            }
            Phase::Restoring | Phase::Releasing => Order::Restore { run_id: self.run_id },
            Phase::Idle | Phase::Done => match self.restore_pending {
                Some(run_id) => Order::Restore { run_id },
                None => Order::None,
            },
        }
    }

    /// Script thread report.
    pub fn ack(&mut self, a: Ack) {
        if let (Some(id), Some(r)) = (self.restore_pending, a.restore)
            && a.run_id == id
        {
            // Late restore of a run already written by the watchdog path.
            self.restore_pending = None;
            self.restore = Some(r);
            return;
        }
        if a.run_id != self.run_id {
            return;
        }
        for n in &a.notes {
            self.note(n.clone());
        }
        self.story_intro = self.story_intro.or(a.story_intro);
        if a.restore.is_some() {
            self.restore = a.restore;
        }
        if let Some(e) = &a.failure
            && matches!(self.phase(), Phase::Warmup | Phase::Measuring)
        {
            self.note(format!("player flight failed: {e}"));
            self.fail(reasons::PLAYER_FOLLOW_FAILED);
        }
        // The environment is in place or failed for good: a weather the
        // title does not know ends the run here, in the warm-up, instead of
        // a measurement in the title's changing weather (the script side
        // sent the note with the name).
        if a.env_applied
            && !a.weather_applied
            && (a.weather_failed || self.plan.as_ref().is_some_and(|p| p.env.has_weather()))
            && matches!(self.phase(), Phase::Warmup | Phase::Measuring)
        {
            self.fail(reasons::WEATHER_NOT_APPLIED);
        }
        self.ack = a;
    }

    /// Restore result that arrived after the run was written (watchdog).
    pub fn late_restore(&self) -> Option<RestoreAck> {
        self.restore_pending.is_none().then_some(self.restore).flatten()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::envlock::tests::FakeEnv;
    use crate::player::tests::FakeWorld;
    use crate::script::ScriptSide;
    use crate::startup::tests::FakeScripts;
    use benchflight_model::route::SHIPPED_ROUTES;

    pub(crate) const FREQ: u64 = 10_000_000;

    pub(crate) fn plan(route_text: &str) -> Plan {
        let route = FlightRoute::parse(route_text).unwrap();
        let spline = ArcSpline::build(&route.waypoints).unwrap();
        Plan {
            kind: RunKind::Measured(1),
            env: EnvTarget {
                time: route.time_of_day,
                weather: route.weather.clone(),
                disable_dof: route.disable_dof,
                ..EnvTarget::default()
            },
            pass: None,
            max_frames: Plan::frame_capacity(&route, 2000.0),
            route,
            spline,
            strict_sys_pause: false,
            max_streaming_pause_ms: 2000.0,
            snapshot_times_s: Vec::new(),
        }
    }

    /// Simulated title: engine frames with a QPC clock, a script tick after
    /// every frame, player and environment state.
    pub(crate) struct Sim {
        pub engine: Engine,
        pub script: ScriptSide,
        pub world: FakeWorld,
        pub env: FakeEnv,
        /// The title's script threads (none of the start-up scripts).
        pub scripts: FakeScripts,
        pub qpc: u64,
        pub cameras: Vec<CameraWrite>,
    }

    impl Sim {
        pub(crate) fn new() -> Self {
            Self {
                engine: Engine::default(),
                script: ScriptSide::default(),
                world: FakeWorld::new(Vec3::new(120.0, -40.0, 7.0)),
                env: FakeEnv::new(),
                scripts: FakeScripts::new(Vec::new()),
                qpc: 1_000_000_000,
                cameras: Vec::new(),
            }
        }

        /// One engine frame of `dt_ms` (and `commits` camera commits).
        pub(crate) fn frame(&mut self, dt_ms: f64, sys_pause: u8, paused: bool, commits: u32) {
            self.qpc += (dt_ms * FREQ as f64 / 1000.0).round() as u64;
            let input = FrameInput {
                qpc: self.qpc,
                qpc_freq: FREQ,
                sys_pause,
                paused,
            };
            let world = &self.world;
            let player = || world.state.get().map(|s| s.pos);
            for _ in 0..commits.max(1) {
                if let Some(c) = self.engine.on_frame(&input, &player) {
                    self.cameras.push(c);
                }
            }
            let order = self.engine.order();
            if let Some(ack) = self.script.tick(&order, &self.world, &self.env, &self.scripts) {
                self.engine.ack(ack);
            }
        }

        pub(crate) fn run_to_end(&mut self, dt_ms: f64, limit: usize) -> RunResult {
            for _ in 0..limit {
                self.frame(dt_ms, 0, false, 1);
                if let Some(r) = self.engine.take_result() {
                    return r;
                }
            }
            panic!("run did not finish; phase {:?}", self.engine.phase());
        }
    }

    /// The state the script side read at the run's start reaches the
    /// result (and so `story_intro` of the run document), run by run.
    #[test]
    fn the_story_intro_at_the_start_reaches_the_run_result() {
        let fly = |sim: &mut Sim| {
            sim.frame(16.0, 0, false, 1);
            sim.engine.start(plan(SHIPPED_ROUTES[0].1)).unwrap();
            sim.run_to_end(1000.0 / 60.0, 10_000)
        };
        let mut sim = Sim::new();
        assert_eq!(fly(&mut sim).story_intro, Some(StoryIntro::NotRunning));
        // A fresh start: both start-up scripts run.
        sim.scripts = FakeScripts::fresh_start();
        let r = fly(&mut sim);
        assert_eq!(r.story_intro, Some(StoryIntro::Running), "{:?}", r.notes);
        assert!(r.notes.iter().any(|n| n.contains("story introduction is running")), "{:?}", r.notes);
        // Ended (harness mode) before the next run.
        for t in sim.scripts.threads.borrow_mut().iter_mut() {
            t.state = crate::title::startup::STATE_ENDED;
        }
        assert_eq!(fly(&mut sim).story_intro, Some(StoryIntro::NotRunning));
        sim.scripts.unreadable.set(true);
        assert_eq!(fly(&mut sim).story_intro, Some(StoryIntro::Unknown));
        // A run the script side never ticked for: not checked.
        let mut e = Engine::default();
        e.start(plan(SHIPPED_ROUTES[0].1)).unwrap();
        e.force_finish(reasons::USER_ABORT);
        assert_eq!(e.take_result().map(|r| r.story_intro), Some(None));
    }

    #[test]
    fn an_unknown_weather_ends_the_run_in_the_warm_up() {
        let mut sim = Sim::new();
        sim.frame(16.0, 0, false, 1);
        let mut p = plan(SHIPPED_ROUTES[0].1);
        p.env.weather = Some("clera".into());
        sim.engine.start(p).unwrap();
        let r = sim.run_to_end(1000.0 / 60.0, 2_000);
        assert_eq!(r.invalid_reason.as_deref(), Some(reasons::WEATHER_NOT_APPLIED), "{:?}", r.notes);
        assert!(r.frames.is_empty(), "never measured");
        assert!(r.notes.iter().any(|n| n.contains("weather 'clera'") && n.contains("NOT locked")), "{:?}", r.notes);
        // The environment and the player are restored as after any run.
        assert_eq!(r.restore.map(|x| x.environment), Some(Some(true)), "{:?}", r.restore);
        // A known weather still flies.
        let mut sim = Sim::new();
        sim.frame(16.0, 0, false, 1);
        let mut p = plan(SHIPPED_ROUTES[0].1);
        p.env.weather = Some("am_clear".into());
        sim.engine.start(p).unwrap();
        let r = sim.run_to_end(1000.0 / 60.0, 10_000);
        assert!(r.valid() && r.weather_applied, "{:?} {:?}", r.invalid_reason, r.notes);
    }

    #[test]
    fn sixty_seconds_at_sixty_fps_is_one_valid_run_with_everything_restored() {
        let mut sim = Sim::new();
        sim.frame(16.0, 0, false, 1); // idle frame: baseline only
        let p = plan(SHIPPED_ROUTES[0].1);
        let (warmup_s, duration) = (p.route.warmup_s, p.route.duration_s);
        let id = sim.engine.start(p.clone()).unwrap().run_id;
        assert_eq!(id, 1);
        assert!(sim.engine.start(p.clone()).is_err(), "one run at a time");
        let r = sim.run_to_end(1000.0 / 60.0, 10_000);
        assert!(r.valid(), "{:?} {:?}", r.invalid_reason, r.notes);
        // 60 s of route time in 16.6667 ms frames.
        assert_eq!(r.frames.len(), 3600);
        assert!((r.route_time_s - duration).abs() < 0.02);
        assert!((r.frames.last().unwrap().elapsed_ms - 60_000.0).abs() < 0.5);
        // The QPC window (start, end] covers exactly the recorded frames: the
        // frame-generation count uses it to pick the matching present events.
        let (start, end) = (r.measure_start_qpc.unwrap(), r.measure_end_qpc.unwrap());
        assert!(start < end && end <= sim.qpc);
        let window_ms = (end - start) as f64 * 1000.0 / FREQ as f64;
        assert!((window_ms - r.frames.last().unwrap().elapsed_ms).abs() < 1e-6, "{window_ms}");
        // The last frame sits exactly at the end of the measured distance.
        let end = p.pose(duration).pos;
        assert!(r.frames.last().unwrap().pos.dist(end) < 1e-3);
        // Warm-up: at least warmup_s plus the quiet second, never measured.
        assert!(r.warmup.frames as f64 >= warmup_s * 60.0);
        assert_eq!(r.warmup.settle_spikes, 0);
        // Camera: cut on the first warm-up frames, none while measuring, cut on release.
        assert!(sim.cameras[..3].iter().all(|c| c.cut && c.pose.is_some()));
        assert!(!sim.cameras[3].cut);
        assert!(sim.cameras.iter().rev().take(3).all(|c| c.cut && c.pose.is_none()));
        assert!(sim.cameras.iter().all(|c| c.pose.is_none() || c.fov_deg == Some(58.0)));
        // Restored player and environment.
        let restore = r.restore.unwrap();
        assert_eq!(restore.player, Some(true));
        assert_eq!(restore.error_m, Some(0.0));
        assert_eq!(restore.environment, Some(true));
        assert_eq!(sim.world.state.get().unwrap().pos, Vec3::new(120.0, -40.0, 7.0));
        assert_eq!(sim.world.state.get().unwrap().collision_bits, 0);
        assert_eq!(sim.env.clock.get(), (21, 47, 13));
        assert!(r.weather_applied);
        assert_eq!(sim.engine.phase(), Phase::Done);
        assert_eq!(sim.engine.order(), Order::None);
        // Ready for the next run of the series.
        let started = sim.engine.start(p).unwrap();
        assert_eq!(started.run_id, 2);
        assert!(started.previous_plan.is_some(), "the old plan is handed out, not freed under the lock");
    }

    #[test]
    fn streaming_waits_freeze_the_route_and_are_kept_as_frames() {
        let mut sim = Sim::new();
        sim.engine.start(plan(SHIPPED_ROUTES[0].1)).unwrap();
        // Warm-up with streaming at the start: the quiet second is required.
        for _ in 0..30 {
            sim.frame(20.0, STREAMING_BIT, false, 1);
        }
        while sim.engine.phase() == Phase::Warmup {
            sim.frame(20.0, 0, false, 1);
        }
        // 20 s, then a 400 ms streaming wait (8 frames), then the rest.
        for _ in 0..1000 {
            sim.frame(20.0, 0, false, 1);
        }
        let t_before = sim.engine.status().route_t_s;
        for _ in 0..8 {
            sim.frame(50.0, STREAMING_BIT, false, 1);
        }
        assert_eq!(sim.engine.status().route_t_s, t_before, "route time frozen while streaming");
        let r = sim.run_to_end(20.0, 10_000);
        assert!(r.valid(), "{:?}", r.invalid_reason);
        let streaming: Vec<_> = r.frames.iter().filter(|f| f.sys_pause & STREAMING_BIT != 0).collect();
        assert_eq!(streaming.len(), 8);
        // Positions do not move during the wait, and the world is not live.
        assert!(streaming.windows(2).all(|w| w[0].pos == w[1].pos));
        assert!(streaming.iter().all(|f| !f.live), "a streaming frame is never live");
        // Every other frame had the player present and the world running.
        assert!(r.frames.iter().filter(|f| f.sys_pause == 0).all(|f| f.live));
        // 60 s of route time + 0.4 s of waiting (at most one more 20 ms frame
        // when the summed route time lands a hair below 60 s).
        let end = r.frames.last().unwrap().elapsed_ms;
        assert!((60_400.0..=60_420.5).contains(&end), "{end}");
    }

    #[test]
    fn every_invalidating_event_restores_and_reports_its_reason() {
        type Case = (&'static str, Box<dyn Fn(&mut Sim)>);
        let cases: [Case; 6] = [
            ("paused", Box::new(|s| s.frame(16.7, 0, true, 1))),
            ("paused", Box::new(|s| s.frame(16.7, SYS_PAUSE_HARD, false, 1))),
            ("engine_stall", Box::new(|s| s.frame(12_000.0, 0, false, 1))),
            (
                "streaming_pause_too_long",
                Box::new(|s| {
                    for _ in 0..50 {
                        s.frame(50.0, STREAMING_BIT, false, 1);
                    }
                }),
            ),
            ("user_abort", Box::new(|s| s.engine.cancel("user_abort"))),
            (
                "player_follow_failed",
                Box::new(|s| {
                    // The player got into a vehicle: snapshot gone.
                    s.world.state.set(None);
                    s.frame(16.7, 0, false, 1);
                }),
            ),
        ];
        for (reason, event) in cases {
            let mut sim = Sim::new();
            sim.engine.start(plan(SHIPPED_ROUTES[0].1)).unwrap();
            while sim.engine.phase() == Phase::Warmup {
                sim.frame(16.7, 0, false, 1);
            }
            for _ in 0..300 {
                sim.frame(16.7, 0, false, 1);
            }
            event(&mut sim);
            let r = sim.run_to_end(16.7, 2_000);
            assert_eq!(r.invalid_reason.as_deref(), Some(reason), "notes {:?}", r.notes);
            assert!(!r.frames.is_empty());
            if reason != "player_follow_failed" {
                // The player is back where it started, collision on.
                let st = sim.world.state.get().unwrap();
                assert_eq!((st.pos, st.collision_bits), (Vec3::new(120.0, -40.0, 7.0), 0), "{reason}");
            }
            assert_eq!(sim.env.clock.get(), (21, 47, 13), "{reason}");
        }
    }

    #[test]
    fn strict_mode_rejects_any_streaming_wait() {
        let mut sim = Sim::new();
        let mut p = plan(SHIPPED_ROUTES[0].1);
        p.strict_sys_pause = true;
        sim.engine.start(p).unwrap();
        while sim.engine.phase() == Phase::Warmup {
            sim.frame(16.7, 0, false, 1);
        }
        sim.frame(16.7, 0, false, 1);
        sim.frame(16.7, STREAMING_BIT, false, 1);
        let r = sim.run_to_end(16.7, 1_000);
        assert_eq!(r.invalid_reason.as_deref(), Some("streaming_pause_strict"));
    }

    #[test]
    fn duplicate_commits_are_counted_once_and_get_the_same_camera() {
        let mut sim = Sim::new();
        sim.engine.start(plan(SHIPPED_ROUTES[0].1)).unwrap();
        while sim.engine.phase() == Phase::Warmup {
            sim.frame(16.7, 0, false, 1);
        }
        let before = sim.cameras.len();
        sim.frame(16.7, 0, false, 2); // two commits in one engine frame
        assert_eq!(sim.cameras.len(), before + 2);
        assert_eq!(sim.cameras[before], sim.cameras[before + 1]);
        let r = sim.run_to_end(16.7, 10_000);
        assert_eq!(r.duplicate_commits, 1);
        assert!(r.valid());
        assert!((r.frames.len() as f64 - 60_000.0 / 16.7).abs() <= 1.0);
    }

    #[test]
    fn pause_during_warmup_restarts_it_and_a_world_that_never_settles_fails() {
        let mut sim = Sim::new();
        let p = plan(SHIPPED_ROUTES[0].1);
        sim.engine.start(p.clone()).unwrap();
        for _ in 0..300 {
            sim.frame(20.0, 0, false, 1);
        }
        assert!(sim.engine.status().warmup_t_s > 5.0);
        sim.frame(20.0, 0, true, 1);
        assert_eq!(sim.engine.status().warmup_t_s, 0.0);
        let mut sim = Sim::new();
        sim.engine.start(p).unwrap();
        let r = loop {
            sim.frame(50.0, STREAMING_BIT, false, 1);
            if let Some(r) = sim.engine.take_result() {
                break r;
            }
        };
        assert_eq!(r.invalid_reason.as_deref(), Some("world_not_settled"));
        assert!(r.frames.is_empty());
    }

    #[test]
    fn a_stalled_frame_in_the_warm_up_starts_it_over() {
        let mut sim = Sim::new();
        let p = plan(SHIPPED_ROUTES[0].1);
        sim.engine.start(p.clone()).unwrap();
        for _ in 0..300 {
            sim.frame(20.0, 0, false, 1);
        }
        assert!(sim.engine.status().warmup_t_s > 5.0);
        // Twelve seconds in one frame: longer than the route's whole
        // warm-up, yet it ends nothing and counts for nothing.
        sim.frame(MAX_FRAME_MS + 2000.0, 0, false, 1);
        assert_eq!(sim.engine.phase(), Phase::Warmup);
        assert_eq!(sim.engine.status().warmup_t_s, 0.0);
        let r = sim.run_to_end(20.0, 20_000);
        assert!(r.valid(), "{:?} {:?}", r.invalid_reason, r.notes);
        assert!(r.notes.iter().any(|n| n.starts_with("engine stalled in the warm-up: one frame took 12000 ms")), "{:?}", r.notes);
        // 6 s (the first frame is only the time origin), the stall, then
        // the whole warm-up again; had the stall counted, the measurement
        // would have started right after it (17.98 s).
        assert!(r.warmup.duration_ms >= 5980.0 + 12_000.0 + p.route.warmup_s * 1000.0, "{:?}", r.warmup);
        // The same stall in the measurement ends the run.
        let mut sim = Sim::new();
        sim.engine.start(p).unwrap();
        while sim.engine.phase() != Phase::Measuring {
            sim.frame(20.0, 0, false, 1);
        }
        sim.frame(MAX_FRAME_MS + 2000.0, 0, false, 1);
        let r = sim.run_to_end(20.0, 1_000);
        assert_eq!(r.invalid_reason.as_deref(), Some(reasons::ENGINE_STALL));
    }

    #[test]
    fn watchdog_finish_keeps_the_restore_ordered_until_the_script_returns() {
        let mut sim = Sim::new();
        let p = plan(SHIPPED_ROUTES[0].1);
        sim.engine.start(p.clone()).unwrap();
        while sim.engine.phase() == Phase::Warmup {
            sim.frame(16.7, 0, false, 1);
        }
        sim.engine.force_finish("engine_stall");
        let r = sim.engine.take_result().unwrap();
        assert_eq!(r.invalid_reason.as_deref(), Some("engine_stall"));
        assert!(sim.engine.status().restore_pending);
        assert!(sim.engine.start(p.clone()).is_err(), "no new run before the restore");
        assert!(matches!(sim.engine.order(), Order::Restore { run_id: 1 }));
        // The title ticks again: the restore happens and unblocks the series.
        sim.frame(16.7, 0, false, 1);
        assert!(!sim.engine.status().restore_pending);
        assert_eq!(sim.engine.late_restore().unwrap().player, Some(true));
        assert_eq!(sim.world.state.get().unwrap().pos, Vec3::new(120.0, -40.0, 7.0));
        assert!(sim.engine.start(p).is_ok());
    }

    #[test]
    fn the_watchdog_keeps_a_complete_measurement_valid() {
        let mut sim = Sim::new();
        sim.engine.start(plan(SHIPPED_ROUTES[0].1)).unwrap();
        // Measured and restored; the game stops committing frames during the
        // camera release (window minimized).
        while sim.engine.phase() != Phase::Releasing {
            sim.frame(1000.0 / 60.0, 0, false, 1);
        }
        sim.engine.force_finish("engine_stall");
        let r = sim.engine.take_result().unwrap();
        assert!(r.valid(), "{:?}", r.invalid_reason);
        assert_eq!(r.frames.len(), 3600);
        assert!(r.notes.iter().any(|n| n.contains("ended early during Releasing: engine_stall")), "{:?}", r.notes);
        assert!(!sim.engine.status().restore_pending);
        // During the measurement the same watchdog still invalidates.
        let mut sim = Sim::new();
        sim.engine.start(plan(SHIPPED_ROUTES[0].1)).unwrap();
        while sim.engine.phase() != Phase::Measuring {
            sim.frame(1000.0 / 60.0, 0, false, 1);
        }
        sim.engine.force_finish("engine_stall");
        assert_eq!(sim.engine.take_result().unwrap().invalid_reason.as_deref(), Some("engine_stall"));
    }

    #[test]
    fn a_long_gap_without_frames_before_the_start_is_not_warm_up_time() {
        let mut sim = Sim::new();
        sim.frame(16.0, 0, false, 1); // the last commit before the gap
        // Ten minutes without a commit (window minimized), then the start.
        sim.qpc += 600 * FREQ;
        let p = plan(SHIPPED_ROUTES[0].1);
        sim.engine.start(p.clone()).unwrap();
        let r = sim.run_to_end(1000.0 / 60.0, 10_000);
        assert!(r.valid(), "{:?} {:?}", r.invalid_reason, r.notes);
        // The first frame after the start is only the time origin.
        assert!(r.warmup.worst_ms < 20.0, "{:?}", r.warmup);
        assert!(r.warmup.duration_ms < (p.route.warmup_s + 5.0) * 1000.0, "{:?}", r.warmup);
    }

    #[test]
    fn camera_only_routes_never_touch_the_player() {
        let text = SHIPPED_ROUTES
            .iter()
            .map(|r| r.1)
            .find(|t| !FlightRoute::parse(t).unwrap().player_flight)
            .expect("a camera-only route is shipped");
        let mut sim = Sim::new();
        sim.engine.start(plan(text)).unwrap();
        let r = sim.run_to_end(1000.0 / 60.0, 20_000);
        assert!(r.valid(), "{:?}", r.invalid_reason);
        assert_eq!(sim.world.placements.get(), 0);
        let restore = r.restore.unwrap();
        assert_eq!(restore.player, None);
        assert_eq!(restore.error_m, Some(0.0), "player drift is still measured");
    }

    /// A frame stamp that steps back once the measurement is complete
    /// (camera release after the restore) touches no measured frame: the run
    /// keeps its result and only carries the note (found by the audit).
    #[test]
    fn a_clock_step_back_after_a_complete_measurement_keeps_the_run_valid() {
        let mut sim = Sim::new();
        sim.engine.start(plan(SHIPPED_ROUTES[0].1)).unwrap();
        while sim.engine.phase() != Phase::Releasing {
            sim.frame(1000.0 / 60.0, 0, false, 1);
        }
        let back = FrameInput {
            qpc: sim.qpc - 1,
            qpc_freq: FREQ,
            sys_pause: 0,
            paused: false,
        };
        sim.engine.on_frame(&back, &|| None);
        let r = sim.run_to_end(1000.0 / 60.0, 100);
        assert_eq!(r.frames.len(), 3600, "the measurement itself is complete");
        assert!(r.valid(), "{:?} {:?}", r.invalid_reason, r.notes);
        assert!(r.notes.iter().any(|n| n == "engine frame clock went backwards"), "{:?}", r.notes);
    }

    #[test]
    fn frame_buffer_capacity_scales_with_the_route() {
        let p = plan(SHIPPED_ROUTES[0].1);
        assert_eq!(Plan::frame_capacity(&p.route, 2000.0), 92_000);
        let mut long = p.route.clone();
        long.duration_s = 600.0;
        assert_eq!(Plan::frame_capacity(&long, 0.0), 400_000);
    }

    #[test]
    fn track_pass_with_recorded_camera_mid_flight_env_schedule_and_checkpoints() {
        use benchflight_model::scenario::{
            DensityTarget, EnvKeyframe, EnvSchedule, EnvState, PoseSource, RecordedCameraPath, TrackPass,
            WeatherTarget, quarter_checkpoints,
        };

        let csv = "\
seconds,x,y,z,pitch_deg,yaw_deg
0.0,0.0,0.0,20.0,-6.0,0.0
4.0,0.0,100.0,25.0,-8.0,45.0
8.0,-100.0,200.0,30.0,-5.0,90.0
12.0,-200.0,200.0,22.0,-7.0,135.0
";
        let recorded = RecordedCameraPath::parse_csv(csv).unwrap();
        let schedule = EnvSchedule {
            initial: EnvState {
                time: Some((12, 0)),
                weather: Some(WeatherTarget::Name("am_clear".into())),
                disable_dof: true,
                density: DensityTarget {
                    pedestrian: Some(0.5),
                    vehicle: Some(0.75),
                },
            },
            changes: vec![EnvKeyframe {
                at_s: 6.0,
                time: Some((22, 0)),
                weather: Some(WeatherTarget::Name("rain".into())),
            }],
        };
        let checkpoints = quarter_checkpoints(12.0);
        assert_eq!(checkpoints, vec![3.0, 6.0, 9.0]);

        let pass = Arc::new(TrackPass {
            path: Box::new(recorded),
            name: "virage-pass-1".to_owned(),
            warmup_s: 2.0,
            fov_deg: Some(62.0),
            player_mode: PlayerMode::Untouched,
            env_schedule: schedule,
            checkpoints_s: checkpoints,
        });
        let p = Plan::from_pass(
            RunKind::Measured(1),
            pass.clone(),
            false,
            2000.0,
            Plan::frame_capacity_for_duration(pass.duration_s(), 2000.0),
        );

        let mut sim = Sim::new();
        sim.frame(16.0, 0, false, 1);
        sim.engine.start(p).unwrap();

        let mut saw_day = false;
        let mut saw_night = false;
        let result = loop {
            sim.frame(1000.0 / 60.0, 0, false, 1);
            let st = sim.engine.status();
            if st.phase == Phase::Measuring {
                if st.route_t_s > 1.0 && st.route_t_s < 5.5 {
                    assert_eq!(sim.env.clock.get(), (12, 0, 0));
                    assert_eq!(sim.env.weather.get().forced, 1);
                    saw_day = true;
                } else if st.route_t_s > 6.5 {
                    assert_eq!(sim.env.clock.get(), (22, 0, 0));
                    assert_eq!(sim.env.weather.get().forced, 3);
                    saw_night = true;
                }
            }
            if let Some(r) = sim.engine.take_result() {
                break r;
            }
        };

        assert!(saw_day && saw_night, "mid-flight schedule must transition from day/clear to night/rain");
        assert!(result.valid(), "{:?} {:?}", result.invalid_reason, result.notes);
        assert_eq!(result.frames.len(), 720);
        assert_eq!(sim.world.placements.get(), 0, "PlayerMode::Untouched must not move the player");
        assert!(sim.cameras.iter().all(|c| c.pose.is_none() || c.fov_deg == Some(62.0)));
        assert!(result.frames.last().unwrap().pos.dist(pass.sample(12.0).pos) < 1e-3);

        // Quarter checkpoints recorded with monotonic QPCs aligned to 3 s, 6 s, 9 s.
        let start_qpc = result.measure_start_qpc.unwrap();
        let end_qpc = result.measure_end_qpc.unwrap();
        assert_eq!(result.checkpoint_qpcs.len(), 3);
        let mut prev_qpc = start_qpc;
        for (&(cp_s, cp_qpc), &expected_s) in result.checkpoint_qpcs.iter().zip(&[3.0, 6.0, 9.0]) {
            assert_eq!(cp_s, expected_s);
            assert!(cp_qpc > prev_qpc && cp_qpc <= end_qpc);
            let elapsed_s = (cp_qpc - start_qpc) as f64 / FREQ as f64;
            assert!((elapsed_s - expected_s).abs() < 0.05, "cp {expected_s}s recorded at {elapsed_s}s");
            prev_qpc = cp_qpc;
        }

        // Pre-run original environment restored after mid-flight transition.
        assert_eq!(sim.env.clock.get(), (21, 47, 13));
        assert_eq!(sim.env.weather.get().forced, -1);
        assert_eq!(sim.env.wet.get(), [0.7f32.to_bits(), 0.55f32.to_bits()]);
        assert_eq!(sim.env.dof.get(), Some((0x7FF0_0000_1000, 2)));
        assert!(!sim.env.density_calls.borrow().is_empty());
    }

    #[test]
    fn non_10mhz_qpc_elapsed_ms_never_drifts_against_qpc_window() {
        use crate::player::PedWorld;
        // Worst-case B19 trigger: 3,579,545 Hz (ACPI PM timer) with constant
        // tick delta 59,659 (~16.666643 ms/frame) over 60 seconds (3600 frames).
        const PM_HZ: u64 = 3_579_545;
        const TICKS_PER_FRAME: u64 = 59_659;
        let mut sim = Sim::new();
        let p = plan(SHIPPED_ROUTES[2].1); // city_60s_camera.flight (60 s)
        sim.engine.start(p).unwrap();
        let mut qpc = 1_000_000u64;
        loop {
            qpc += TICKS_PER_FRAME;
            let f = FrameInput {
                qpc,
                qpc_freq: PM_HZ,
                sys_pause: 0,
                paused: false,
            };
            let _ = sim.engine.on_frame(&f, &|| sim.world.position());
            let order = sim.engine.order();
            if let Some(ack) = sim.script.tick(&order, &sim.world, &sim.env, &sim.scripts) {
                sim.engine.ack(ack);
            }
            if sim.engine.phase() == Phase::Done {
                break;
            }
        }
        let res = sim.engine.take_result().unwrap();
        assert!(res.valid(), "{:?}", res.invalid_reason);
        assert!(res.frames.len() >= 3600);
        let start = res.measure_start_qpc.unwrap();
        let end = res.measure_end_qpc.unwrap();
        let qpc_ms = (end - start) as f64 * 1000.0 / PM_HZ as f64;
        let last_elapsed = res.frames.last().unwrap().elapsed_ms;
        let sum_dt: f64 = res.frames.iter().map(|f| f.dt_ms).sum();
        assert!(
            (last_elapsed - qpc_ms).abs() < 0.001,
            "QPC drift too large: elapsed {last_elapsed} vs qpc {qpc_ms}"
        );
        assert!(
            (last_elapsed - sum_dt).abs() < 1e-6,
            "sum(dt_ms) must telescope to elapsed_ms: {sum_dt} vs {last_elapsed}"
        );
    }

    #[test]
    fn post_measurement_snapshot_phase_holds_fixed_poses_without_altering_measured_frames() {
        let mut sim = Sim::new();
        let mut p = plan(SHIPPED_ROUTES[2].1);
        p.snapshot_times_s = vec![0.0, p.duration_s() * 0.5];
        sim.engine.start(p).unwrap();

        let mut measured_at_snap_entry: Option<(usize, Option<u64>)> = None;
        let mut captured_poses = Vec::new();
        for _ in 0..10_000 {
            sim.frame(16.0, 0, false, 1);
            let st = sim.engine.status();
            if st.phase == Phase::Snapshots {
                if measured_at_snap_entry.is_none() {
                    measured_at_snap_entry = Some((st.measured_frames, sim.engine.measure_end_qpc));
                }
                if st.snapshot_ready {
                    let idx = st.snapshot_index.unwrap();
                    captured_poses.push((idx, st.snapshot_t_s));
                    // A stale completion for an older pose index must never skip the next pose.
                    if idx > 0 {
                        sim.engine.advance_snapshot(idx - 1);
                        assert_eq!(sim.engine.status().snapshot_index, Some(idx));
                    }
                    sim.engine.advance_snapshot(idx);
                }
            }
            if sim.engine.phase() == Phase::Done {
                break;
            }
        }
        let res = sim.engine.take_result().unwrap();
        assert!(res.valid(), "{:?}", res.invalid_reason);
        assert_eq!(captured_poses, vec![(0, 0.0), (1, 30.0)]);
        let (frames_before_snaps, qpc_before_snaps) = measured_at_snap_entry.expect("entered Snapshots");
        assert_eq!(res.frames.len(), frames_before_snaps, "snapshots must add zero measured frames");
        assert_eq!(res.measure_end_qpc, qpc_before_snaps, "snapshots must not shift measure_end_qpc");

        // Cancel during Phase::Snapshots cuts straight to Restoring without
        // invalidating the completed measurement.
        let mut sim2 = Sim::new();
        let mut plan2 = plan(SHIPPED_ROUTES[2].1);
        plan2.snapshot_times_s = vec![0.0, 30.0];
        sim2.engine.start(plan2).unwrap();
        let mut cancelled_in_snaps = false;
        for _ in 0..10_000 {
            sim2.frame(16.0, 0, false, 1);
            if !cancelled_in_snaps && sim2.engine.phase() == Phase::Snapshots {
                sim2.engine.cancel("user_abort");
                assert_eq!(sim2.engine.phase(), Phase::Restoring);
                cancelled_in_snaps = true;
            }
            if sim2.engine.phase() == Phase::Done {
                break;
            }
        }
        assert!(cancelled_in_snaps);
        let res2 = sim2.engine.take_result().unwrap();
        assert!(res2.valid(), "cancel in Snapshots must keep completed measurement valid");
        assert!(res2.notes.iter().any(|n| n.contains("verification snapshots aborted")));

        // End-to-end reproduction of PR #65: city_30s_smoke at 100 km/h with a
        // valid 4.12 s stutter frame (~114.5 m single-frame advance) AND
        // post-run snapshot poses jumping back to t=0s and t=15s. Every
        // measured frame must stay on-route with zero backward steps.
        let smoke_text = SHIPPED_ROUTES[3].1;
        let smoke_route = FlightRoute::parse(smoke_text).unwrap();
        let smoke_spline = benchflight_model::route::ArcSpline::build(&smoke_route.waypoints).unwrap();
        let mut sim3 = Sim::new();
        let mut plan3 = plan(smoke_text);
        plan3.snapshot_times_s = vec![0.0, smoke_route.duration_s * 0.5];
        sim3.engine.start(plan3).unwrap();
        let mut injected_stutter = false;
        for _ in 0..10_000 {
            let dt = if !injected_stutter
                && sim3.engine.phase() == Phase::Measuring
                && sim3.engine.status().measured_frames == 40
            {
                injected_stutter = true;
                4120.0
            } else {
                160.0
            };
            sim3.frame(dt, 0, false, 1);
            let st = sim3.engine.status();
            if st.phase == Phase::Snapshots && st.snapshot_ready {
                sim3.engine.advance_snapshot(st.snapshot_index.unwrap());
            }
            if sim3.engine.phase() == Phase::Done {
                break;
            }
        }
        assert!(injected_stutter);
        let res3 = sim3.engine.take_result().unwrap();
        assert!(res3.valid(), "{:?}", res3.invalid_reason);
        let mut prev_s = 0.0_f64;
        let mut max_off = 0.0_f32;
        let mut backward = 0usize;
        for (i, f) in res3.frames.iter().enumerate() {
            let (s, d) = smoke_spline.nearest(f.pos, prev_s, 60.0);
            max_off = max_off.max(d);
            if i > 0 && s + 5.0 < prev_s {
                backward += 1;
            }
            prev_s = s;
        }
        assert!(
            max_off <= 3.0 && backward == 0,
            "stutter + snapshots must pass route_path: max_off={max_off:.3}m backward={backward}"
        );
    }

    #[test]
    fn plan_from_flight_pass_preserves_explicit_route_speed_mps() {
        use benchflight_model::scenario::{EnvSchedule, EnvState, FlightPass};
        use std::sync::Arc;
        // city_brickell_50kmh_60s.flight has explicit speed_kmh = 50 on a longer spline (~1090 m).
        let text = SHIPPED_ROUTES
            .iter()
            .find(|(name, _)| *name == "city_brickell_50kmh_60s.flight")
            .unwrap()
            .1;
        let route = FlightRoute::parse(text).unwrap();
        let expected_mps = 50.0 / 3.6;
        let pass = Arc::new(FlightPass::from_route(route, EnvSchedule::constant(EnvState::default())).unwrap());
        let p = Plan::from_pass(RunKind::Measured(1), pass, false, 2000.0, 20_000);
        assert!(
            (p.speed_mps() - expected_mps).abs() < 1e-6,
            "got {}, expected {expected_mps}",
            p.speed_mps()
        );
    }
}
