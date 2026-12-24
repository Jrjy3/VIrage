// SPDX-License-Identifier: GPL-3.0-or-later
//! Scenario abstractions shared across `.flight` routes and VIrage multi-pass
//! tracks: camera trajectories ([`PoseSource`]), per-pass execution parameters
//! ([`ScenarioPass`]), scheduled environment transitions ([`EnvSchedule`]) and
//! multi-pass plans ([`ScenarioPlan`]).
//!
//! Sampling methods ([`PoseSource::sample`], [`PoseSource::roll_rad`],
//! [`EnvSchedule::step_at`]) perform zero heap allocations so the render-thread
//! camera hook can evaluate them safely every frame.

use std::f32::consts::TAU;

use crate::math::{Vec3, forward_from_pitch_yaw};
use crate::route::{ArcSpline, FlightRoute};

/// Column header of a VIrage recorded camera path CSV.
pub const CAMERA_PATH_CSV_HEADER: &str = "seconds,x,y,z,pitch_deg,yaw_deg";
/// Minimum keyframes required in a [`RecordedCameraPath`].
pub const MIN_CAMERA_SAMPLES: usize = 2;
/// Maximum keyframes accepted in a [`RecordedCameraPath`] (matches VIrage).
pub const MAX_CAMERA_SAMPLES: usize = 36_000;
/// VIrage's default waypoint-flight pitch in radians (`~ -6.88 deg`).
pub const VIRAGE_CAMERA_PITCH_RAD: f32 = -0.12;
/// VIrage's default waypoint-flight eye height above route points in metres.
pub const VIRAGE_EYE_Z_OFFSET_M: f32 = 0.6;
/// Default look-ahead distance for [`WaypointPath`] in metres.
pub const DEFAULT_LOOK_AHEAD_M: f32 = 20.0;

/// RAGE lowercase Jenkins one-at-a-time hash (`joaat`), as used for weather
/// type names and scripted camera type names.
pub const fn joaat_lower(s: &str) -> u32 {
    let bytes = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        h = h.wrapping_add(bytes[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// Rain, storm and snow types keep their wetness; every other type is set
/// "dry" (wetness accumulators zeroed), so a clear run never shows puddles
/// left over from earlier weather.
pub fn is_dry_weather(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    !["rain", "thunder", "storm", "wet", "snow", "drizzle"]
        .iter()
        .any(|w| n.contains(w))
}

/// Quarter-pass checkpoint timestamps (`25%`, `50%`, `75%`) matching VIrage's
/// `quarter`, `half`, and `three_quarters` events.
pub fn quarter_checkpoints(duration_s: f64) -> Vec<f64> {
    if !duration_s.is_finite() || duration_s <= 0.0 {
        return Vec::new();
    }
    vec![duration_s * 0.25, duration_s * 0.5, duration_s * 0.75]
}

/// Camera position and viewing direction at one instant of a pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub pos: Vec3,
    pub forward: Vec3,
}

/// How a pass treats the local player entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerMode {
    /// Leave the local player untouched; fly the camera alone.
    Untouched,
    /// Move the local player behind the camera so streaming and simulation
    /// follow the flight.
    FollowBehind,
}

/// Requested weather state, either by RAGE weather name (hashed with
/// [`joaat_lower`]) or by pre-resolved RAGE hash and dryness flag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WeatherTarget {
    Name(String),
    Hash { hash: u32, dry: bool },
}

impl WeatherTarget {
    /// RAGE lowercase Jenkins one-at-a-time hash for this weather target.
    pub fn resolved_hash(&self) -> u32 {
        match self {
            Self::Name(name) => joaat_lower(name),
            Self::Hash { hash, .. } => *hash,
        }
    }

    /// Whether setting this weather should zero the title's wetness
    /// accumulators.
    pub fn is_dry(&self) -> bool {
        match self {
            Self::Name(name) => is_dry_weather(name),
            Self::Hash { dry, .. } => *dry,
        }
    }

    /// Original weather name if specified as [`WeatherTarget::Name`].
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Name(name) => Some(name.as_str()),
            Self::Hash { .. } => None,
        }
    }

    /// Human-readable label for logs and reports (name or `0x`-prefixed hash).
    pub fn label(&self) -> String {
        match self {
            Self::Name(name) => name.clone(),
            Self::Hash { hash, .. } => format!("{hash:#010x}"),
        }
    }
}

/// Optional per-frame population density multipliers (`0.0..=1.0`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DensityTarget {
    pub pedestrian: Option<f32>,
    pub vehicle: Option<f32>,
}

impl DensityTarget {
    pub fn any(&self) -> bool {
        self.pedestrian.is_some() || self.vehicle.is_some()
    }
}

/// Deterministic world environment requested for a pass or time slice.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnvState {
    pub time: Option<(u8, u8)>,
    pub weather: Option<WeatherTarget>,
    pub disable_dof: bool,
    pub density: DensityTarget,
}

impl EnvState {
    pub fn any(&self) -> bool {
        self.time.is_some() || self.weather.is_some() || self.disable_dof || self.density.any()
    }
}

/// Mid-pass environment transition applied once pass time reaches `at_s`.
#[derive(Clone, Debug, PartialEq)]
pub struct EnvKeyframe {
    pub at_s: f64,
    pub time: Option<(u8, u8)>,
    pub weather: Option<WeatherTarget>,
}

/// Initial environment state plus ordered mid-pass transitions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnvSchedule {
    pub initial: EnvState,
    pub changes: Vec<EnvKeyframe>,
}

/// Version of the pose conventions [`PoseSource`] and [`ScenarioPass`] use,
/// recorded with results so a change stays visible across versions.
///
/// Version 1: `roll_rad` is the camera roll in radians, positive clockwise as
/// seen from behind the camera, `0.0` when a source has none; `fov_deg` is the
/// vertical field of view in degrees, `None` keeping the game's own.
pub const POSE_SEMANTICS_VERSION: u32 = 1;

impl EnvSchedule {
    /// A schedule checked against a pass of `duration_s` seconds: valid
    /// initial state (time/density), plus every change at a finite time
    /// strictly inside `(0, duration_s)`, in strictly increasing order, with
    /// valid keyframe time values.
    pub fn new(initial: EnvState, changes: Vec<EnvKeyframe>, duration_s: f64) -> Result<Self, String> {
        if !(duration_s.is_finite() && duration_s > 0.0) {
            return Err(format!("environment schedule duration_s must be finite and positive (got {duration_s})"));
        }
        validate_env_state(&initial)?;
        let mut last = 0.0;
        for (i, kf) in changes.iter().enumerate() {
            if !(kf.at_s.is_finite() && kf.at_s > last && kf.at_s < duration_s) {
                return Err(format!(
                    "environment change {} at {} s must come after {last} s and before the end ({duration_s} s)",
                    i + 1,
                    kf.at_s
                ));
            }
            if let Some((h, m)) = kf.time
                && (h > 23 || m > 59)
            {
                return Err(format!("environment change {}: invalid time {h:02}:{m:02}", i + 1));
            }
            last = kf.at_s;
        }
        Ok(Self { initial, changes })
    }

    /// A schedule with no mid-pass changes.
    pub fn constant(initial: EnvState) -> Self {
        Self {
            initial,
            changes: Vec::new(),
        }
    }

    /// Whether the initial state or any scheduled change requests an
    /// environment override.
    pub fn any(&self) -> bool {
        self.initial.any()
            || self
                .changes
                .iter()
                .any(|kf| kf.time.is_some() || kf.weather.is_some())
    }

    /// Number of transitions whose `at_s <= t_s` (`0` before the first change
    /// or when `t_s` is `NaN`). Allocation-free; expects `changes` ordered by
    /// non-decreasing `at_s`.
    pub fn step_at(&self, t_s: f64) -> usize {
        if t_s.is_nan() {
            return 0;
        }
        self.changes.partition_point(|kf| kf.at_s <= t_s)
    }

    /// Effective [`EnvState`] at pass time `t_s`, starting from `initial` and
    /// applying every keyframe up to [`Self::step_at`]`(t_s)`.
    pub fn at(&self, t_s: f64) -> EnvState {
        let mut state = self.initial.clone();
        for kf in &self.changes[..self.step_at(t_s)] {
            if let Some(time) = kf.time {
                state.time = Some(time);
            }
            if let Some(weather) = &kf.weather {
                state.weather = Some(weather.clone());
            }
        }
        state
    }
}

fn validate_env_state(state: &EnvState) -> Result<(), String> {
    if let Some((h, m)) = state.time
        && (h > 23 || m > 59)
    {
        return Err(format!("invalid environment time {h:02}:{m:02}"));
    }
    for (name, v) in [
        ("pedestrian", state.density.pedestrian),
        ("vehicle", state.density.vehicle),
    ] {
        if let Some(d) = v
            && (!d.is_finite() || !(0.0..=1.0).contains(&d))
        {
            return Err(format!("density.{name} must be finite and in 0..=1"));
        }
    }
    Ok(())
}

/// Allocation-free camera trajectory sampled by pass time `t_s` (seconds).
pub trait PoseSource: Send + Sync + std::fmt::Debug {
    fn duration_s(&self) -> f64;
    fn total_len_m(&self) -> f64;
    /// Nominal travel speed along the trajectory in m/s (`0.0` for static poses).
    fn speed_mps(&self) -> f64 {
        let dur = self.duration_s();
        if dur > 0.0 {
            self.total_len_m() / dur
        } else {
            0.0
        }
    }
    fn sample(&self, t_s: f64) -> Pose;
    fn roll_rad(&self, _t_s: f64) -> f32 {
        0.0
    }
}

/// One executable benchmark pass: trajectory, warm-up, camera settings,
/// player handling, environment schedule and optional checkpoints.
pub trait ScenarioPass: PoseSource {
    fn name(&self) -> &str;
    fn warmup_s(&self) -> f64;
    fn fov_deg(&self) -> Option<f32>;
    fn player_mode(&self) -> PlayerMode;
    fn disable_dof(&self) -> bool;
    fn env_schedule(&self) -> &EnvSchedule;
    fn checkpoints_s(&self) -> &[f64] {
        &[]
    }
}

/// Ordered sequence of passes sharing a track identity and content hash.
pub trait ScenarioPlan: Send + Sync {
    fn track_name(&self) -> &str;
    fn track_sha256(&self) -> &str;
    fn pass_count(&self) -> usize;
    fn pass(&self, index: usize) -> Option<&dyn ScenarioPass>;
}

/// Adapter wrapping a BenchFlight [`FlightRoute`], its [`ArcSpline`] and
/// effective [`EnvSchedule`]. [`PoseSource::sample`] matches BenchFlight's
/// `Plan::pose` bit-for-bit.
#[derive(Clone, Debug)]
pub struct FlightPass {
    pub route: FlightRoute,
    pub spline: ArcSpline,
    pub env: EnvSchedule,
}

impl FlightPass {
    pub fn new(route: FlightRoute, spline: ArcSpline, env: EnvSchedule) -> Self {
        Self { route, spline, env }
    }

    pub fn from_route(route: FlightRoute, env: EnvSchedule) -> Result<Self, String> {
        if route.static_camera {
            return Err("static_camera route must use StaticCameraPass".to_owned());
        }
        let spline = ArcSpline::build(&route.waypoints)?;
        Ok(Self { route, spline, env })
    }

    pub fn from_route_default_env(route: FlightRoute) -> Result<Self, String> {
        let env = EnvSchedule::constant(EnvState {
            time: route.time_of_day,
            weather: route.weather.clone().map(WeatherTarget::Name),
            disable_dof: route.disable_dof,
            density: DensityTarget::default(),
        });
        Self::from_route(route, env)
    }

    pub fn speed_mps(&self) -> f64 {
        self.route.speed_mps(self.spline.total_len())
    }
}

impl PoseSource for FlightPass {
    fn duration_s(&self) -> f64 {
        self.route.duration_s
    }

    fn total_len_m(&self) -> f64 {
        self.spline.total_len()
    }

    fn speed_mps(&self) -> f64 {
        FlightPass::speed_mps(self)
    }

    fn sample(&self, t_s: f64) -> Pose {
        let s = t_s.clamp(0.0, self.route.duration_s) * self.speed_mps();
        Pose {
            pos: self.spline.sample_pos(s),
            forward: self
                .spline
                .sample_forward(s, self.route.look_ahead_m, self.route.pitch_deg),
        }
    }
}

impl ScenarioPass for FlightPass {
    fn name(&self) -> &str {
        &self.route.name
    }

    fn warmup_s(&self) -> f64 {
        self.route.warmup_s
    }

    fn fov_deg(&self) -> Option<f32> {
        self.route.fov_deg
    }

    fn player_mode(&self) -> PlayerMode {
        if self.route.player_flight {
            PlayerMode::FollowBehind
        } else {
            PlayerMode::Untouched
        }
    }

    fn disable_dof(&self) -> bool {
        self.env.initial.disable_dof
    }

    fn env_schedule(&self) -> &EnvSchedule {
        &self.env
    }
}

fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Symmetric remainder in `[-y/2, y/2]`, matching VIrage's shortest-arc yaw
/// unwrapping (`flight.rs::remainder`).
fn remainder(x: f32, y: f32) -> f32 {
    x - (x / y).round() * y
}

/// Uniform Catmull-Rom interpolation across four control points, matching
/// VIrage's `flight.rs::catmull_rom`.
fn catmull_rom_uniform(p: [Vec3; 4], t: f32) -> Vec3 {
    let (square, cube) = (t * t, t * t * t);
    let c = |a: f32, b: f32, c: f32, d: f32| {
        (2.0 * cube - 3.0 * square + 1.0) * b
            + (cube - 2.0 * square + t) * (c - a) / 2.0
            + (3.0 * square - 2.0 * cube) * c
            + (cube - square) * (d - b) / 2.0
    };
    Vec3::new(
        c(p[0].x, p[1].x, p[2].x, p[3].x),
        c(p[0].y, p[1].y, p[2].y, p[3].y),
        c(p[0].z, p[1].z, p[2].z, p[3].z),
    )
}

/// One time-stamped camera keyframe with pitch and unwrapped yaw in radians.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraKeyframe {
    pub t_s: f64,
    pub pos: Vec3,
    pub pitch_rad: f32,
    pub yaw_rad: f32,
}

/// Recorded camera path (`seconds,x,y,z,pitch_deg,yaw_deg`), matching VIrage's
/// format: 2..=36000 strictly time-ordered keyframes, unwrapped yaw, uniform
/// Catmull-Rom position interpolation and linear pitch/yaw.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedCameraPath {
    keyframes: Vec<CameraKeyframe>,
    duration_s: f64,
    total_len_m: f64,
}

impl RecordedCameraPath {
    /// Parses a VIrage camera path CSV (`seconds,x,y,z,pitch_deg,yaw_deg`).
    pub fn parse_csv(text: &str) -> Result<Self, String> {
        let stripped = text.trim_start_matches('\u{FEFF}');
        let mut lines = stripped.lines();
        let header = lines
            .next()
            .ok_or_else(|| "camera path CSV is empty".to_owned())?
            .trim();
        if header != CAMERA_PATH_CSV_HEADER {
            return Err(format!(
                "expected camera path header `{CAMERA_PATH_CSV_HEADER}`"
            ));
        }
        let mut rows: Vec<[f64; 6]> = Vec::new();
        for (idx, raw) in lines.enumerate() {
            let line_no = idx + 2;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if rows.len() >= MAX_CAMERA_SAMPLES {
                return Err(format!(
                    "camera path has more than {MAX_CAMERA_SAMPLES} samples"
                ));
            }
            let mut cols = trimmed.split(',');
            let mut row = [0.0f64; 6];
            for slot in &mut row {
                let cell = cols
                    .next()
                    .ok_or_else(|| format!("line {line_no}: expected 6 columns"))?
                    .trim();
                let v = cell
                    .parse::<f64>()
                    .map_err(|_| format!("line {line_no}: invalid number"))?;
                if !v.is_finite() {
                    return Err(format!("line {line_no}: non-finite number"));
                }
                *slot = v;
            }
            if cols.next().is_some() {
                return Err(format!("line {line_no}: expected 6 columns"));
            }
            rows.push(row);
        }
        Self::from_samples(&rows)
    }

    /// Builds a [`RecordedCameraPath`] from raw `[seconds, x, y, z, pitch_deg,
    /// yaw_deg]` rows.
    pub fn from_samples(samples: &[[f64; 6]]) -> Result<Self, String> {
        if !(MIN_CAMERA_SAMPLES..=MAX_CAMERA_SAMPLES).contains(&samples.len()) {
            return Err(format!(
                "camera path needs {MIN_CAMERA_SAMPLES}..={MAX_CAMERA_SAMPLES} samples, got {}",
                samples.len()
            ));
        }
        let mut keyframes: Vec<CameraKeyframe> = Vec::with_capacity(samples.len());
        let mut total_len_m = 0.0f64;
        for (i, row) in samples.iter().enumerate() {
            if !row.iter().all(|v| v.is_finite()) {
                return Err(format!("sample {i}: non-finite value"));
            }
            let t_s = row[0];
            let pos = Vec3::new(row[1] as f32, row[2] as f32, row[3] as f32);
            let pitch_rad = (row[4] as f32).to_radians();
            let mut yaw_rad = (row[5] as f32).to_radians();
            if !pos.is_finite() || !pitch_rad.is_finite() || !yaw_rad.is_finite() {
                return Err(format!("sample {i}: value overflows f32"));
            }
            if let Some(prev) = keyframes.last() {
                if t_s <= prev.t_s {
                    return Err(format!(
                        "sample {i}: time {t_s} must be strictly greater than {}",
                        prev.t_s
                    ));
                }
                yaw_rad = prev.yaw_rad + remainder(yaw_rad - prev.yaw_rad, TAU);
                total_len_m += f64::from(pos.dist(prev.pos));
            }
            keyframes.push(CameraKeyframe {
                t_s,
                pos,
                pitch_rad,
                yaw_rad,
            });
        }
        let duration_s = keyframes[keyframes.len() - 1].t_s - keyframes[0].t_s;
        if !duration_s.is_finite() || duration_s <= 0.0 {
            return Err("camera path duration must be positive and finite".to_owned());
        }
        Ok(Self {
            keyframes,
            duration_s,
            total_len_m,
        })
    }

    pub fn keyframes(&self) -> &[CameraKeyframe] {
        &self.keyframes
    }

    /// Interpolates the camera keyframe at elapsed pass time `t_s` (relative to
    /// the first keyframe's timestamp, clamped to `[0, duration_s]`).
    /// Allocation-free.
    pub fn sample_keyframe(&self, t_s: f64) -> CameraKeyframe {
        let first = self.keyframes[0].t_s;
        let last = self.keyframes[self.keyframes.len() - 1].t_s;
        let time = if t_s.is_nan() {
            first
        } else {
            (first + t_s).clamp(first, last)
        };
        let next = self
            .keyframes
            .partition_point(|k| k.t_s <= time)
            .clamp(1, self.keyframes.len() - 1);
        let leg = next - 1;
        let from = self.keyframes[leg];
        let to = self.keyframes[leg + 1];
        let local = ((time - from.t_s) / (to.t_s - from.t_s)).clamp(0.0, 1.0) as f32;
        let around = [
            self.keyframes[leg.saturating_sub(1)].pos,
            from.pos,
            to.pos,
            self.keyframes[(leg + 2).min(self.keyframes.len() - 1)].pos,
        ];
        CameraKeyframe {
            t_s: time,
            pos: catmull_rom_uniform(around, local),
            pitch_rad: lerp_f32(from.pitch_rad, to.pitch_rad, local),
            yaw_rad: remainder(lerp_f32(from.yaw_rad, to.yaw_rad, local), TAU),
        }
    }

    /// Formats the keyframes back into the VIrage CSV layout
    /// (`seconds,x,y,z,pitch_deg,yaw_deg`) with yaw wrapped to `[-180, 180]`.
    pub fn to_csv(&self) -> String {
        let mut out = String::with_capacity(self.keyframes.len() * 64 + 40);
        out.push_str(CAMERA_PATH_CSV_HEADER);
        out.push('\n');
        for kf in &self.keyframes {
            let pitch_deg = kf.pitch_rad.to_degrees();
            let yaw_deg = remainder(kf.yaw_rad, TAU).to_degrees();
            out.push_str(&format!(
                "{},{},{},{},{},{}\n",
                kf.t_s, kf.pos.x, kf.pos.y, kf.pos.z, pitch_deg, yaw_deg
            ));
        }
        out
    }
}

impl PoseSource for RecordedCameraPath {
    fn duration_s(&self) -> f64 {
        self.duration_s
    }

    fn total_len_m(&self) -> f64 {
        self.total_len_m
    }

    fn sample(&self, t_s: f64) -> Pose {
        let kf = self.sample_keyframe(t_s);
        Pose {
            pos: kf.pos,
            forward: forward_from_pitch_yaw(kf.pitch_rad, kf.yaw_rad),
        }
    }
}

/// Constant-speed arc-length-parameterized waypoint path built over
/// [`ArcSpline`].
#[derive(Clone, Debug)]
pub struct WaypointPath {
    spline: ArcSpline,
    duration_s: f64,
    pitch_deg: f32,
    look_ahead_m: f32,
    eye_z_offset_m: f32,
}

impl WaypointPath {
    pub fn build(
        waypoints: &[Vec3],
        duration_s: f64,
        pitch_deg: f32,
        look_ahead_m: f32,
        eye_z_offset_m: f32,
    ) -> Result<Self, String> {
        if !duration_s.is_finite() || duration_s <= 0.0 {
            return Err("waypoint path duration_s must be positive and finite".to_owned());
        }
        if !pitch_deg.is_finite() {
            return Err("waypoint path pitch_deg must be finite".to_owned());
        }
        if !look_ahead_m.is_finite() || look_ahead_m < 0.5 {
            return Err("waypoint path look_ahead_m must be >= 0.5".to_owned());
        }
        if !eye_z_offset_m.is_finite() {
            return Err("waypoint path eye_z_offset_m must be finite".to_owned());
        }
        let spline = ArcSpline::build(waypoints)?;
        Ok(Self {
            spline,
            duration_s,
            pitch_deg: pitch_deg.clamp(-85.0, 85.0),
            look_ahead_m,
            eye_z_offset_m,
        })
    }

    /// Builds a [`WaypointPath`] using VIrage's default waypoint-flight pitch
    /// ([`VIRAGE_CAMERA_PITCH_RAD`]), eye height ([`VIRAGE_EYE_Z_OFFSET_M`])
    /// and look-ahead ([`DEFAULT_LOOK_AHEAD_M`]).
    pub fn from_virage(waypoints: &[Vec3], duration_s: f64) -> Result<Self, String> {
        Self::build(
            waypoints,
            duration_s,
            VIRAGE_CAMERA_PITCH_RAD.to_degrees(),
            DEFAULT_LOOK_AHEAD_M,
            VIRAGE_EYE_Z_OFFSET_M,
        )
    }

    pub fn spline(&self) -> &ArcSpline {
        &self.spline
    }

    pub fn speed_mps(&self) -> f64 {
        self.spline.total_len() / self.duration_s
    }

    pub fn pitch_deg(&self) -> f32 {
        self.pitch_deg
    }

    pub fn look_ahead_m(&self) -> f32 {
        self.look_ahead_m
    }

    pub fn eye_z_offset_m(&self) -> f32 {
        self.eye_z_offset_m
    }
}

impl PoseSource for WaypointPath {
    fn duration_s(&self) -> f64 {
        self.duration_s
    }

    fn total_len_m(&self) -> f64 {
        self.spline.total_len()
    }

    fn sample(&self, t_s: f64) -> Pose {
        let frac = if t_s.is_nan() {
            0.0
        } else {
            (t_s / self.duration_s).clamp(0.0, 1.0)
        };
        let s = frac * self.spline.total_len();
        let mut pos = self.spline.sample_pos(s);
        pos.z += self.eye_z_offset_m;
        let forward = self
            .spline
            .sample_forward(s, self.look_ahead_m, self.pitch_deg);
        Pose { pos, forward }
    }
}

/// Fixed standing camera pose (`PoseSource`) holding one world position and
/// viewing direction for `duration_s` seconds (zero movement / minimal
/// streaming noise).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StaticCameraPose {
    pose: Pose,
    roll_rad: f32,
    duration_s: f64,
}

impl StaticCameraPose {
    pub fn new(pos: Vec3, forward: Vec3, duration_s: f64) -> Result<Self, String> {
        if !pos.is_finite() {
            return Err("static camera position must be finite".to_owned());
        }
        let Some(forward) = forward.normalize() else {
            return Err("static camera forward direction must be non-zero and finite".to_owned());
        };
        if !duration_s.is_finite() || duration_s <= 0.0 {
            return Err("static camera duration_s must be positive and finite".to_owned());
        }
        Ok(Self {
            pose: Pose { pos, forward },
            roll_rad: 0.0,
            duration_s,
        })
    }

    pub fn look_at(pos: Vec3, target: Vec3, duration_s: f64) -> Result<Self, String> {
        if !target.is_finite() {
            return Err("static camera look_at must be finite".to_owned());
        }
        let delta = target - pos;
        if delta.len() < 0.01 {
            return Err("static camera look_at must be distinct from position".to_owned());
        }
        Self::new(pos, delta, duration_s)
    }

    pub fn with_roll_rad(mut self, roll_rad: f32) -> Result<Self, String> {
        if !roll_rad.is_finite() {
            return Err("static camera roll_rad must be finite".to_owned());
        }
        self.roll_rad = roll_rad;
        Ok(self)
    }

    pub fn pose(&self) -> Pose {
        self.pose
    }
}

impl PoseSource for StaticCameraPose {
    fn duration_s(&self) -> f64 {
        self.duration_s
    }

    fn total_len_m(&self) -> f64 {
        0.0
    }

    fn sample(&self, _t_s: f64) -> Pose {
        self.pose
    }

    fn roll_rad(&self, _t_s: f64) -> f32 {
        self.roll_rad
    }
}

/// Standing-camera benchmark pass backed by [`StaticCameraPose`].
#[derive(Clone, Debug)]
pub struct StaticCameraPass {
    pub route: FlightRoute,
    pub camera: StaticCameraPose,
    pub env: EnvSchedule,
}

impl StaticCameraPass {
    pub fn from_route(route: FlightRoute, env: EnvSchedule) -> Result<Self, String> {
        if !route.static_camera {
            return Err("StaticCameraPass requires a static_camera route".to_owned());
        }
        let pos = *route
            .waypoints
            .first()
            .ok_or_else(|| "static_camera route has no position".to_owned())?;
        let forward = route
            .static_forward()
            .ok_or_else(|| "static_camera route has no viewing direction".to_owned())?;
        let camera = StaticCameraPose::new(pos, forward, route.duration_s)?;
        Ok(Self { route, camera, env })
    }

    pub fn from_route_default_env(route: FlightRoute) -> Result<Self, String> {
        let env = EnvSchedule::constant(EnvState {
            time: route.time_of_day,
            weather: route.weather.clone().map(WeatherTarget::Name),
            disable_dof: route.disable_dof,
            density: DensityTarget::default(),
        });
        Self::from_route(route, env)
    }
}

impl PoseSource for StaticCameraPass {
    fn duration_s(&self) -> f64 {
        self.camera.duration_s()
    }

    fn total_len_m(&self) -> f64 {
        0.0
    }

    fn sample(&self, t_s: f64) -> Pose {
        self.camera.sample(t_s)
    }

    fn roll_rad(&self, t_s: f64) -> f32 {
        self.camera.roll_rad(t_s)
    }
}

impl ScenarioPass for StaticCameraPass {
    fn name(&self) -> &str {
        &self.route.name
    }

    fn warmup_s(&self) -> f64 {
        self.route.warmup_s
    }

    fn fov_deg(&self) -> Option<f32> {
        self.route.fov_deg
    }

    fn player_mode(&self) -> PlayerMode {
        PlayerMode::Untouched
    }

    fn disable_dof(&self) -> bool {
        self.env.initial.disable_dof
    }

    fn env_schedule(&self) -> &EnvSchedule {
        &self.env
    }
}

/// A general pass composed of any [`PoseSource`] (such as
/// [`RecordedCameraPath`] or [`WaypointPath`]) plus pass metadata, environment
/// schedule and checkpoints.
#[derive(Debug)]
pub struct TrackPass {
    pub path: Box<dyn PoseSource>,
    pub name: String,
    pub warmup_s: f64,
    pub fov_deg: Option<f32>,
    pub player_mode: PlayerMode,
    pub env_schedule: EnvSchedule,
    pub checkpoints_s: Vec<f64>,
}

impl PoseSource for TrackPass {
    fn duration_s(&self) -> f64 {
        self.path.duration_s()
    }

    fn total_len_m(&self) -> f64 {
        self.path.total_len_m()
    }

    fn sample(&self, t_s: f64) -> Pose {
        self.path.sample(t_s)
    }

    fn roll_rad(&self, t_s: f64) -> f32 {
        self.path.roll_rad(t_s)
    }

    fn speed_mps(&self) -> f64 {
        self.path.speed_mps()
    }
}

impl ScenarioPass for TrackPass {
    fn name(&self) -> &str {
        &self.name
    }

    fn warmup_s(&self) -> f64 {
        self.warmup_s
    }

    fn fov_deg(&self) -> Option<f32> {
        self.fov_deg
    }

    fn player_mode(&self) -> PlayerMode {
        self.player_mode
    }

    fn disable_dof(&self) -> bool {
        self.env_schedule.initial.disable_dof
    }

    fn env_schedule(&self) -> &EnvSchedule {
        &self.env_schedule
    }

    fn checkpoints_s(&self) -> &[f64] {
        &self.checkpoints_s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::SHIPPED_ROUTES;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn env_schedule_rejects_unordered_or_outside_changes() {
        let kf = |at_s| EnvKeyframe { at_s, time: Some((12, 0)), weather: None };
        assert!(EnvSchedule::new(EnvState::default(), vec![kf(10.0), kf(20.0)], 60.0).is_ok());
        for bad in [vec![kf(20.0), kf(10.0)], vec![kf(10.0), kf(10.0)], vec![kf(0.0)], vec![kf(60.0)], vec![kf(f64::NAN)]] {
            assert!(EnvSchedule::new(EnvState::default(), bad, 60.0).is_err());
        }
    }

    #[test]
    fn weather_target_hashes_and_dryness() {
        assert_eq!(joaat_lower(""), 0);
        assert_eq!(joaat_lower("a"), 0xCA2E_9442);
        assert_eq!(joaat_lower("adder"), 0xB779_A091);
        assert_eq!(joaat_lower("ADDER"), 0xB779_A091);
        assert_eq!(joaat_lower("clear"), 0x36A8_3D84);

        let clear = WeatherTarget::Name("AM_Clear".into());
        assert_eq!(clear.resolved_hash(), joaat_lower("am_clear"));
        assert!(clear.is_dry());
        assert_eq!(clear.name(), Some("AM_Clear"));
        assert_eq!(clear.label(), "AM_Clear");

        for wet in ["rain", "Light_Rain", "THUNDER", "storm_heavy", "snow", "drizzle", "wet_road"] {
            assert!(!WeatherTarget::Name(wet.into()).is_dry(), "{wet} should not be dry");
        }

        let raw_dry = WeatherTarget::Hash { hash: 0x36A8_3D84, dry: true };
        assert_eq!(raw_dry.resolved_hash(), 0x36A8_3D84);
        assert!(raw_dry.is_dry());
        assert_eq!(raw_dry.name(), None);
        assert_eq!(raw_dry.label(), "0x36a83d84");

        let raw_wet = WeatherTarget::Hash { hash: 0x54A6_9840, dry: false };
        assert!(!raw_wet.is_dry());
    }

    #[test]
    fn env_schedule_step_and_state_transitions() {
        let empty = EnvSchedule::default();
        assert!(!empty.any());
        assert!(!empty.initial.any());
        assert!(!empty.initial.density.any());
        assert_eq!(empty.step_at(0.0), 0);
        assert_eq!(empty.step_at(100.0), 0);
        assert_eq!(empty.at(50.0), EnvState::default());

        let initial = EnvState {
            time: Some((12, 0)),
            weather: Some(WeatherTarget::Name("am_clear".into())),
            disable_dof: true,
            density: DensityTarget {
                pedestrian: Some(0.5),
                vehicle: None,
            },
        };
        assert!(initial.any() && initial.density.any());
        let schedule = EnvSchedule {
            initial: initial.clone(),
            changes: vec![
                EnvKeyframe {
                    at_s: 30.0,
                    time: Some((22, 0)),
                    weather: None,
                },
                EnvKeyframe {
                    at_s: 60.0,
                    time: Some((12, 0)),
                    weather: Some(WeatherTarget::Hash { hash: 0x1234_5678, dry: false }),
                },
                EnvKeyframe {
                    at_s: 90.0,
                    time: Some((22, 0)),
                    weather: None,
                },
            ],
        };
        assert!(schedule.any());
        assert_eq!(schedule.step_at(f64::NAN), 0);
        assert_eq!(schedule.step_at(f64::NEG_INFINITY), 0);
        assert_eq!(schedule.step_at(-5.0), 0);
        assert_eq!(schedule.step_at(0.0), 0);
        assert_eq!(schedule.step_at(29.999), 0);
        assert_eq!(schedule.step_at(30.0), 1);
        assert_eq!(schedule.step_at(59.999), 1);
        assert_eq!(schedule.step_at(60.0), 2);
        assert_eq!(schedule.step_at(89.999), 2);
        assert_eq!(schedule.step_at(90.0), 3);
        assert_eq!(schedule.step_at(200.0), 3);
        assert_eq!(schedule.step_at(f64::INFINITY), 3);

        assert_eq!(schedule.at(0.0), initial);
        assert_eq!(schedule.at(f64::NAN), initial);

        let at_30 = schedule.at(30.0);
        assert_eq!(at_30.time, Some((22, 0)));
        assert_eq!(at_30.weather, initial.weather);
        assert!(at_30.disable_dof);
        assert_eq!(at_30.density, initial.density);

        let at_60 = schedule.at(60.0);
        assert_eq!(at_60.time, Some((12, 0)));
        assert_eq!(at_60.weather, Some(WeatherTarget::Hash { hash: 0x1234_5678, dry: false }));

        let at_120 = schedule.at(120.0);
        assert_eq!(at_120.time, Some((22, 0)));
        assert_eq!(at_120.weather, Some(WeatherTarget::Hash { hash: 0x1234_5678, dry: false }));
        assert!(at_120.disable_dof);
        assert_eq!(at_120.density, initial.density);
    }

    #[test]
    fn flight_pass_matches_plan_pose_bit_for_bit_for_every_shipped_route() {
        for (file, text) in SHIPPED_ROUTES {
            let route = FlightRoute::parse(text).unwrap_or_else(|e| panic!("{file}: {e}"));
            if route.static_camera {
                let pass = StaticCameraPass::from_route_default_env(route.clone()).unwrap();
                assert_eq!(pass.name(), route.name.as_str());
                assert_eq!(pass.warmup_s(), route.warmup_s);
                assert_eq!(pass.duration_s(), route.duration_s);
                assert_eq!(pass.total_len_m(), 0.0);
                assert_eq!(pass.fov_deg(), route.fov_deg);
                assert_eq!(pass.player_mode(), PlayerMode::Untouched);
                assert_eq!(pass.disable_dof(), route.disable_dof);
                let expected_fwd = route.static_forward().unwrap();
                let p0 = pass.sample(0.0);
                assert_eq!(p0.pos, route.waypoints[0], "{file}");
                assert!(p0.forward.dist(expected_fwd) < 1e-6, "{file}");
                for t_s in [-1.0, 0.0, route.duration_s * 0.5, route.duration_s] {
                    assert_eq!(pass.sample(t_s), p0, "{file} at {t_s}");
                }
                continue;
            }
            let spline = ArcSpline::build(&route.waypoints).unwrap();
            let pass = FlightPass::from_route_default_env(route.clone()).unwrap();

            assert_eq!(pass.name(), route.name.as_str());
            assert_eq!(pass.warmup_s(), route.warmup_s);
            assert_eq!(pass.duration_s(), route.duration_s);
            assert_eq!(pass.total_len_m(), spline.total_len());
            assert_eq!(pass.fov_deg(), route.fov_deg);
            assert_eq!(
                pass.player_mode(),
                if route.player_flight {
                    PlayerMode::FollowBehind
                } else {
                    PlayerMode::Untouched
                }
            );
            assert_eq!(pass.disable_dof(), route.disable_dof);
            assert!(pass.checkpoints_s().is_empty());

            let speed = route.speed_mps(spline.total_len());
            for t_s in [
                -1.0,
                0.0,
                0.001,
                1.5,
                10.0,
                route.duration_s * 0.5,
                route.duration_s - 0.1,
                route.duration_s,
                route.duration_s + 5.0,
            ] {
                let s = t_s.clamp(0.0, route.duration_s) * speed;
                let expected = Pose {
                    pos: spline.sample_pos(s),
                    forward: spline.sample_forward(s, route.look_ahead_m, route.pitch_deg),
                };
                let got = pass.sample(t_s);
                assert_eq!(got.pos.x.to_bits(), expected.pos.x.to_bits(), "{file} t={t_s}");
                assert_eq!(got.pos.y.to_bits(), expected.pos.y.to_bits(), "{file} t={t_s}");
                assert_eq!(got.pos.z.to_bits(), expected.pos.z.to_bits(), "{file} t={t_s}");
                assert_eq!(got.forward.x.to_bits(), expected.forward.x.to_bits(), "{file} t={t_s}");
                assert_eq!(got.forward.y.to_bits(), expected.forward.y.to_bits(), "{file} t={t_s}");
                assert_eq!(got.forward.z.to_bits(), expected.forward.z.to_bits(), "{file} t={t_s}");
                assert_eq!(pass.roll_rad(t_s), 0.0);
            }
        }

        // INI override of disable_dof in EnvSchedule takes precedence over route.disable_dof.
        let route = FlightRoute::parse(SHIPPED_ROUTES[0].1).unwrap();
        assert!(route.disable_dof);
        let overridden = FlightPass::from_route(route, EnvSchedule::default()).unwrap();
        assert!(!overridden.disable_dof());
    }

    #[test]
    fn recorded_camera_path_csv_round_trip_and_interpolation() {
        let csv = "\u{FEFF}seconds,x,y,z,pitch_deg,yaw_deg\r\n\
                   10.0,0.0,0.0,5.0,-5.0,0.0\r\n\
                   11.0,0.0,10.0,5.0,-10.0,30.0\r\n\
                   \r\n\
                   12.0,-10.0,20.0,6.0,-15.0,60.0\r\n\
                   14.0,-20.0,20.0,7.0,-5.0,90.0\r\n";
        let path = RecordedCameraPath::parse_csv(csv).unwrap();
        assert_eq!(path.keyframes().len(), 4);
        assert!((path.duration_s() - 4.0).abs() < 1e-9);
        let expected_len = 10.0 + (100.0f64 + 100.0 + 1.0).sqrt() + (100.0f64 + 1.0).sqrt();
        assert!((path.total_len_m() - expected_len).abs() < 1e-4);

        // Endpoints and clamping.
        let p0 = path.sample(0.0);
        assert!(p0.pos.dist(Vec3::new(0.0, 0.0, 5.0)) < 1e-5);
        assert_eq!(path.sample(-2.0), p0);
        assert_eq!(path.sample(f64::NAN), p0);

        let pend = path.sample(4.0);
        assert!(pend.pos.dist(Vec3::new(-20.0, 20.0, 7.0)) < 1e-5);
        assert_eq!(path.sample(99.0), pend);
        assert!(pend.forward.x < -0.99, "yaw=90 deg looks toward -X: {:?}", pend.forward);

        // CSV round-trip preserves poses.
        let again = RecordedCameraPath::parse_csv(&path.to_csv()).unwrap();
        assert_eq!(again.keyframes().len(), path.keyframes().len());
        for t in [0.0, 0.5, 1.0, 1.5, 2.5, 3.5, 4.0] {
            let a = path.sample(t);
            let b = again.sample(t);
            assert!(a.pos.dist(b.pos) < 1e-5, "t={t}: {a:?} vs {b:?}");
            assert!(a.forward.dist(b.forward) < 1e-5, "t={t}: {a:?} vs {b:?}");
        }

        // Validation failures.
        for bad in [
            "",
            "t,x,y,z,pitch,yaw\n0,0,0,0,0,0\n1,1,0,0,0,0\n",
            "seconds,x,y,z,pitch_deg,yaw_deg\n0,0,0,0,0,0\n",
            "seconds,x,y,z,pitch_deg,yaw_deg\n0,0,0,0,0\n1,1,0,0,0,0\n",
            "seconds,x,y,z,pitch_deg,yaw_deg\n0,0,0,0,0,0,0\n1,1,0,0,0,0\n",
            "seconds,x,y,z,pitch_deg,yaw_deg\n0,NaN,0,0,0,0\n1,1,0,0,0,0\n",
            "seconds,x,y,z,pitch_deg,yaw_deg\n1,0,0,0,0,0\n1,1,0,0,0,0\n",
            "seconds,x,y,z,pitch_deg,yaw_deg\n2,0,0,0,0,0\n1,1,0,0,0,0\n",
        ] {
            assert!(RecordedCameraPath::parse_csv(bad).is_err(), "should fail: {bad:?}");
        }
        assert!(RecordedCameraPath::from_samples(&[[0.0; 6]]).is_err());
        let too_many: Vec<[f64; 6]> = (0..=MAX_CAMERA_SAMPLES)
            .map(|i| [i as f64, i as f64, 0.0, 5.0, 0.0, 0.0])
            .collect();
        assert!(RecordedCameraPath::from_samples(&too_many).is_err());
    }

    #[test]
    fn recorded_camera_path_unwraps_yaw_across_plus_minus_180() {
        // Crossing +175 -> -175: midpoint must face -Y (180 deg), not +Y (0 deg).
        let pos_wrap = RecordedCameraPath::from_samples(&[
            [0.0, 0.0, 0.0, 5.0, 0.0, 175.0],
            [1.0, 0.0, -10.0, 5.0, 0.0, -175.0],
        ])
        .unwrap();
        let mid = pos_wrap.sample(0.5);
        assert!(
            mid.forward.dist(Vec3::new(0.0, -1.0, 0.0)) < 1e-5,
            "expected -Y across +175/-175 wrap, got {:?}",
            mid.forward
        );

        // Reverse crossing -175 -> +175: midpoint must also face -Y (180 deg).
        let neg_wrap = RecordedCameraPath::from_samples(&[
            [0.0, 0.0, 0.0, 5.0, 0.0, -175.0],
            [1.0, 0.0, -10.0, 5.0, 0.0, 175.0],
        ])
        .unwrap();
        let mid_rev = neg_wrap.sample(0.5);
        assert!(
            mid_rev.forward.dist(Vec3::new(0.0, -1.0, 0.0)) < 1e-5,
            "expected -Y across -175/+175 wrap, got {:?}",
            mid_rev.forward
        );

        // Multi-turn continuous rotation: 0 -> 120 -> -120 (=240) -> 0 (=360) -> 120 (=480).
        let spin = RecordedCameraPath::from_samples(&[
            [0.0, 0.0, 0.0, 5.0, 0.0, 0.0],
            [1.0, 1.0, 0.0, 5.0, 0.0, 120.0],
            [2.0, 2.0, 0.0, 5.0, 0.0, -120.0],
            [3.0, 3.0, 0.0, 5.0, 0.0, 0.0],
            [4.0, 4.0, 0.0, 5.0, 0.0, 120.0],
        ])
        .unwrap();
        let kfs = spin.keyframes();
        for (i, expected_deg) in [0.0f32, 120.0, 240.0, 360.0, 480.0].into_iter().enumerate() {
            assert!(
                (kfs[i].yaw_rad.to_degrees() - expected_deg).abs() < 1e-3,
                "kf {i}: got {} deg, want {expected_deg}",
                kfs[i].yaw_rad.to_degrees()
            );
        }
        // Halfway between 120 and 240 is 180 deg -> -Y.
        let at_1_5 = spin.sample(1.5);
        assert!(at_1_5.forward.dist(Vec3::new(0.0, -1.0, 0.0)) < 1e-5);
    }

    #[test]
    fn waypoint_path_constant_speed_and_eye_offset() {
        let straight = WaypointPath::from_virage(
            &[Vec3::new(100.0, 200.0, 10.0), Vec3::new(100.0, 500.0, 10.0)],
            60.0,
        )
        .unwrap();
        assert!((straight.duration_s() - 60.0).abs() < 1e-9);
        assert!((straight.total_len_m() - 300.0).abs() < 1e-3);
        assert!((straight.speed_mps() - 5.0).abs() < 1e-3);
        assert!((straight.eye_z_offset_m() - VIRAGE_EYE_Z_OFFSET_M).abs() < 1e-6);

        let p0 = straight.sample(0.0);
        let p_mid = straight.sample(30.0);
        let p_end = straight.sample(60.0);
        assert!(p0.pos.dist(Vec3::new(100.0, 200.0, 10.6)) < 1e-4);
        assert!(p_mid.pos.dist(Vec3::new(100.0, 350.0, 10.6)) < 1e-3);
        assert!(p_end.pos.dist(Vec3::new(100.0, 500.0, 10.6)) < 1e-4);
        assert!(p0.forward.y > 0.98 && p0.forward.z < -0.1);
        assert_eq!(straight.sample(-10.0), p0);
        assert_eq!(straight.sample(f64::NAN), p0);
        assert_eq!(straight.sample(100.0), p_end);

        // Multi-waypoint curve maintains constant speed.
        let curved = WaypointPath::build(
            &[
                Vec3::new(0.0, 0.0, 15.0),
                Vec3::new(120.0, 80.0, 16.0),
                Vec3::new(260.0, 40.0, 15.5),
                Vec3::new(400.0, 180.0, 14.0),
            ],
            40.0,
            -7.0,
            20.0,
            0.0,
        )
        .unwrap();
        let target_v = curved.speed_mps();
        let mut prev = curved.sample(0.0).pos;
        for step in 1..=40 {
            let cur = curved.sample(f64::from(step)).pos;
            let v = f64::from(cur.dist(prev));
            assert!((v - target_v).abs() < 0.3, "step {step}: {v} vs {target_v}");
            prev = cur;
        }

        // Invalid parameters rejected.
        let pts = [Vec3::new(0.0, 0.0, 0.0), Vec3::new(10.0, 0.0, 0.0)];
        assert!(WaypointPath::from_virage(&pts[..1], 10.0).is_err());
        assert!(WaypointPath::from_virage(&pts, 0.0).is_err());
        assert!(WaypointPath::from_virage(&pts, -5.0).is_err());
        assert!(WaypointPath::from_virage(&pts, f64::NAN).is_err());
        assert!(WaypointPath::build(&pts, 10.0, f32::NAN, 20.0, 0.0).is_err());
        assert!(WaypointPath::build(&pts, 10.0, -7.0, 0.1, 0.0).is_err());
        assert!(WaypointPath::build(&pts, 10.0, -7.0, 20.0, f32::INFINITY).is_err());
    }

    #[test]
    fn track_pass_and_scenario_plan_trait_objects() {
        assert_send_sync::<FlightPass>();
        assert_send_sync::<RecordedCameraPath>();
        assert_send_sync::<WaypointPath>();
        assert_send_sync::<TrackPass>();
        assert_send_sync::<Box<dyn PoseSource>>();
        assert_send_sync::<Box<dyn ScenarioPlan>>();

        struct SimplePlan {
            name: String,
            sha256: String,
            passes: Vec<TrackPass>,
        }
        impl ScenarioPlan for SimplePlan {
            fn track_name(&self) -> &str {
                &self.name
            }
            fn track_sha256(&self) -> &str {
                &self.sha256
            }
            fn pass_count(&self) -> usize {
                self.passes.len()
            }
            fn pass(&self, index: usize) -> Option<&dyn ScenarioPass> {
                self.passes.get(index).map(|p| p as &dyn ScenarioPass)
            }
        }

        let wp = WaypointPath::from_virage(
            &[Vec3::new(0.0, 0.0, 10.0), Vec3::new(0.0, 300.0, 10.0)],
            60.0,
        )
        .unwrap();
        let rec = RecordedCameraPath::from_samples(&[
            [0.0, 10.0, 10.0, 5.0, -3.0, 0.0],
            [20.0, 10.0, 30.0, 5.0, -3.0, 0.0],
        ])
        .unwrap();

        let plan = SimplePlan {
            name: "sample-track".into(),
            sha256: "a".repeat(64),
            passes: vec![
                TrackPass {
                    path: Box::new(wp),
                    name: "zone-1".into(),
                    warmup_s: 14.0,
                    fov_deg: Some(50.0),
                    player_mode: PlayerMode::Untouched,
                    env_schedule: EnvSchedule::constant(EnvState {
                        time: Some((12, 0)),
                        weather: Some(WeatherTarget::Name("am_clear".into())),
                        disable_dof: true,
                        density: DensityTarget::default(),
                    }),
                    checkpoints_s: quarter_checkpoints(60.0),
                },
                TrackPass {
                    path: Box::new(rec),
                    name: "zone-2".into(),
                    warmup_s: 14.0,
                    fov_deg: None,
                    player_mode: PlayerMode::Untouched,
                    env_schedule: EnvSchedule::default(),
                    checkpoints_s: quarter_checkpoints(20.0),
                },
            ],
        };

        assert_eq!(plan.track_name(), "sample-track");
        assert_eq!(plan.track_sha256().len(), 64);
        assert_eq!(plan.pass_count(), 2);
        assert!(plan.pass(2).is_none());

        let p0 = plan.pass(0).unwrap();
        assert_eq!(p0.name(), "zone-1");
        assert_eq!(p0.warmup_s(), 14.0);
        assert_eq!(p0.fov_deg(), Some(50.0));
        assert_eq!(p0.player_mode(), PlayerMode::Untouched);
        assert!(p0.disable_dof());
        assert_eq!(p0.checkpoints_s(), [15.0, 30.0, 45.0].as_slice());
        assert!(p0.env_schedule().any());
        assert_eq!(p0.roll_rad(0.0), 0.0);

        let p1 = plan.pass(1).unwrap();
        assert_eq!(p1.name(), "zone-2");
        assert_eq!(p1.duration_s(), 20.0);
        assert_eq!(p1.fov_deg(), None);
        assert!(!p1.disable_dof());
        assert_eq!(p1.checkpoints_s(), [5.0, 10.0, 15.0].as_slice());
        assert!(p1.sample(10.0).pos.dist(Vec3::new(10.0, 20.0, 5.0)) < 1e-4);

        assert!(quarter_checkpoints(0.0).is_empty());
        assert!(quarter_checkpoints(-5.0).is_empty());
        assert!(quarter_checkpoints(f64::NAN).is_empty());
    }

    #[test]
    fn env_schedule_new_rejects_unordered_and_invalid_entries() {
        let valid = EnvSchedule::new(
            EnvState {
                time: Some((15, 0)),
                weather: Some(WeatherTarget::Name("am_clear".into())),
                disable_dof: true,
                density: DensityTarget {
                    pedestrian: Some(0.5),
                    vehicle: Some(1.0),
                },
            },
            vec![
                EnvKeyframe {
                    at_s: 5.0,
                    time: Some((16, 0)),
                    weather: None,
                },
                EnvKeyframe {
                    at_s: 15.0,
                    time: Some((23, 30)),
                    weather: Some(WeatherTarget::Name("am_fog".into())),
                },
            ],
            60.0,
        )
        .unwrap();
        assert_eq!(valid.step_at(15.0), 2);
        assert_eq!(valid.at(15.0).time, Some((23, 30)));

        // Out-of-order keyframes rejected.
        assert!(
            EnvSchedule::new(
                EnvState::default(),
                vec![
                    EnvKeyframe { at_s: 20.0, time: None, weather: None },
                    EnvKeyframe { at_s: 10.0, time: None, weather: None },
                ],
                60.0,
            )
            .is_err()
        );
        // Negative / NaN timestamp rejected.
        assert!(
            EnvSchedule::new(
                EnvState::default(),
                vec![EnvKeyframe { at_s: -1.0, time: None, weather: None }],
                60.0,
            )
            .is_err()
        );
        assert!(
            EnvSchedule::new(
                EnvState::default(),
                vec![EnvKeyframe { at_s: f64::NAN, time: None, weather: None }],
                60.0,
            )
            .is_err()
        );
        // Bad time / out-of-range density rejected.
        assert!(
            EnvSchedule::new(
                EnvState { time: Some((24, 0)), ..EnvState::default() },
                Vec::new(),
                60.0,
            )
            .is_err()
        );
        assert!(
            EnvSchedule::new(
                EnvState {
                    density: DensityTarget { pedestrian: Some(1.5), vehicle: None },
                    ..EnvState::default()
                },
                Vec::new(),
                60.0,
            )
            .is_err()
        );
        // Non-finite or non-positive duration_s rejected even with empty changes.
        for bad_dur in [0.0, -5.0, f64::NAN, f64::INFINITY] {
            assert!(EnvSchedule::new(EnvState::default(), Vec::new(), bad_dur).is_err());
        }
        assert!(
            EnvSchedule::new(
                EnvState::default(),
                vec![EnvKeyframe { at_s: 10.0, time: Some((12, 0)), weather: None }],
                f64::INFINITY,
            )
            .is_err()
        );
    }

    #[test]
    fn track_pass_delegates_explicit_speed_mps() {
        let (_, text) = SHIPPED_ROUTES
            .iter()
            .find(|(n, _)| *n == "city_brickell_50kmh_60s.flight")
            .expect("brickell route shipped");
        let route = FlightRoute::parse(text).unwrap();
        let expected_speed = route.speed_kmh / 3.6;
        let flight = FlightPass::from_route_default_env(route).unwrap();
        assert!((flight.speed_mps() - expected_speed).abs() < 1e-9);
        let wrapped = TrackPass {
            path: Box::new(flight),
            name: "wrapped".into(),
            warmup_s: 0.0,
            fov_deg: None,
            player_mode: PlayerMode::Untouched,
            env_schedule: EnvSchedule::constant(EnvState::default()),
            checkpoints_s: Vec::new(),
        };
        assert!((wrapped.speed_mps() - expected_speed).abs() < 1e-9);
    }

    #[test]
    fn static_camera_pose_and_pass_hold_constant_pose_and_shipped_route() {
        assert_send_sync::<StaticCameraPose>();
        assert_send_sync::<StaticCameraPass>();

        let (_, text) = SHIPPED_ROUTES
            .iter()
            .find(|(n, _)| *n == "static_gpu_30s.flight")
            .expect("static_gpu_30s shipped");
        let route = FlightRoute::parse(text).unwrap();
        assert!(FlightPass::from_route_default_env(route.clone()).is_err());

        let pass = StaticCameraPass::from_route_default_env(route).unwrap();
        assert_eq!(pass.name(), "static_gpu_30s");
        assert_eq!(pass.duration_s(), 30.0);
        assert_eq!(pass.total_len_m(), 0.0);
        assert_eq!(pass.player_mode(), PlayerMode::Untouched);
        assert_eq!(pass.sample(0.0), pass.sample(15.0));
        assert_eq!(pass.sample(0.0), pass.sample(30.0));
        assert_eq!(pass.roll_rad(5.0), 0.0);
        assert!((pass.sample(0.0).forward.len() - 1.0).abs() < 1e-5);

        let rolled = StaticCameraPose::look_at(
            Vec3::new(0.0, 0.0, 10.0),
            Vec3::new(0.0, 50.0, 10.0),
            10.0,
        )
        .unwrap()
        .with_roll_rad(0.25)
        .unwrap();
        assert_eq!(rolled.roll_rad(3.0), 0.25);
        assert!(
            StaticCameraPose::look_at(Vec3::new(1.0, 2.0, 3.0), Vec3::new(1.0, 2.0, 3.0), 10.0)
                .is_err()
        );
    }
}
