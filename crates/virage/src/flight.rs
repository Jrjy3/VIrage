//! The flyover: a scripted camera flies each pass's route while the character stays
//! hidden at the start. Settings come from BENCHMARK_* (record.py writes them); events go
//! to scenario.jsonl and per-pass telemetry to p<pass>-flight-camera.csv.
//!
//! The idea of flying a scripted camera along the route, instead of steering the game's
//! own camera, comes from GTAVI-Bench (https://github.com/Kiloutre/GTAVI-Bench); no
//! GTAVI-Bench code is used.

use std::f32::consts::PI;
use std::fs::File;
use std::io::Write;
use std::time::Instant;

use crate::natives::{self as n, Entity, Vec3};
use crate::script::{owner_tick, wait};

const POSITION_TOLERANCE: f32 = 2.0;
const ROUTE_TOLERANCE: f32 = 6.0;
const CAMERA_PITCH: f32 = -0.12;
/// The camera's vertical field of view, degrees, when the pass sets none (FLIGHT_FOV).
const FIELD_OF_VIEW: f32 = 50.0;
/// The range a pass may ask for; track_config.py checks the same.
const FIELD_OF_VIEW_RANGE: std::ops::RangeInclusive<f32> = 5.0..=120.0;
const UNSET_DENSITY: u64 = 1001;

fn usable(p: Vec3) -> bool {
    p.x.is_finite()
        && p.y.is_finite()
        && p.z.is_finite()
        && (p.x != 0.0 || p.y != 0.0 || p.z != 0.0)
}

fn distance(a: Vec3, b: Vec3) -> f32 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2) + (a.z - b.z).powi(2)).sqrt()
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn remainder(x: f32, y: f32) -> f32 {
    x - (x / y).round() * y
}

fn setting(name: &str, fallback: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(fallback)
}

fn flag(name: &str) -> bool {
    setting(name, 0) == 1
}

/// This pass's field of view: BENCHMARK_FLIGHT_FOV (degrees) when set and in range.
fn field_of_view() -> f32 {
    parse_field_of_view(std::env::var("BENCHMARK_FLIGHT_FOV").ok().as_deref())
}

/// A requested field of view in degrees; the default when missing, not a number or out of range.
fn parse_field_of_view(value: Option<&str>) -> f32 {
    value
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|fov| fov.is_finite() && FIELD_OF_VIEW_RANGE.contains(fov))
        .unwrap_or(FIELD_OF_VIEW)
}

/// A file of the run: in BENCHMARK_RUN_DIR when given, else the working folder.
fn run_file(name: &str) -> std::path::PathBuf {
    match std::env::var_os("BENCHMARK_RUN_DIR") {
        Some(dir) if !dir.is_empty() => std::path::Path::new(&dir).join(name),
        _ => name.into(),
    }
}

fn player_position() -> Vec3 {
    let ped = n::player::ped_id();
    if ped.exists() {
        n::entity::coords(ped, true)
    } else {
        Vec3::ZERO
    }
}

// ---- scenario.jsonl ---------------------------------------------------------------------

struct Events {
    file: File,
    frequency: i64,
}

fn qpc() -> i64 {
    let mut value = 0i64;
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut value) };
    value
}

impl Events {
    fn open() -> Option<Events> {
        let file = File::create(run_file("scenario.jsonl")).ok()?;
        let mut frequency = 0i64;
        unsafe {
            windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency)
        };
        Some(Events { file, frequency })
    }

    fn emit_full(
        &self,
        event: &str,
        name: &str,
        p: Vec3,
        hour: i32,
        population: bool,
        weather: u32,
    ) -> i64 {
        let now = qpc();
        let mut line = format!(
            "{{\"event\":\"{event}\",\"name\":\"{name}\",\"qpc_ticks\":{now},\"qpc_hz\":{},\
             \"position\":[{:.4},{:.4},{:.4}],\"yaw_deg\":0.000,\"hour\":{hour}",
            self.frequency, p.x, p.y, p.z
        );
        if population {
            // Counting nearby entities needs the game's entity pools, not read here.
            line.push_str(",\"population\":{\"pedestrians\":-1,\"vehicles\":-1,\"radius_m\":40}");
        }
        if weather != 0 {
            line.push_str(&format!(",\"weather_hash\":{weather}"));
        }
        line.push_str("}\n");
        let _ = (&self.file).write_all(line.as_bytes());
        let _ = (&self.file).flush();
        now
    }

    fn emit(&self, event: &str, name: &str, p: Vec3) -> i64 {
        self.emit_full(event, name, p, -1, false, 0)
    }

    fn since(&self, start: i64) -> f64 {
        (qpc() - start) as f64 / self.frequency as f64
    }
}

// ---- route ------------------------------------------------------------------------------

fn parse_point(text: &str) -> Option<Vec3> {
    let mut parts = text.split_whitespace().map(|v| v.parse::<f32>());
    let p = Vec3::new(
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    (parts.next().is_none() && usable(p)).then_some(p)
}

fn route_point(name: &str) -> Option<Vec3> {
    parse_point(&std::env::var(name).ok()?)
}

fn read_waypoints() -> Option<Vec<Vec3>> {
    let Ok(text) = std::env::var("BENCHMARK_FLIGHT_VIA") else {
        return Some(Vec::new());
    };
    if text.is_empty() {
        return Some(Vec::new());
    }
    let points: Option<Vec<Vec3>> = text.split(';').map(parse_point).collect();
    points.filter(|p| p.len() <= 15)
}

fn catmull_rom(p: [Vec3; 4], t: f32) -> Vec3 {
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

fn route_position(points: &[Vec3], fraction: f64, smooth: bool) -> Vec3 {
    let legs = points.len() - 1;
    let time = fraction.clamp(0.0, 1.0) * legs as f64;
    let leg = (time as usize).min(legs - 1);
    let local = (time - leg as f64) as f32;
    let (from, to) = (points[leg], points[leg + 1]);
    if !smooth || legs == 1 {
        return Vec3::new(
            lerp(from.x, to.x, local),
            lerp(from.y, to.y, local),
            lerp(from.z, to.z, local),
        );
    }
    let previous = points[if leg > 0 { leg - 1 } else { leg }];
    let next = points[(leg + 2).min(legs)];
    catmull_rom([previous, from, to, next], local)
}

#[derive(Clone, Copy)]
struct Sample {
    seconds: f64,
    position: Vec3,
    pitch: f32,
    yaw: f32,
}

/// A track's camera path (seconds,x,y,z,pitch_deg,yaw_deg), yaw unwrapped, in radians.
fn load_path(file: &str) -> Result<Vec<Sample>, &'static str> {
    let text = std::fs::read_to_string(file).map_err(|_| "flight_path_unreadable")?;
    let mut samples: Vec<Sample> = Vec::new();
    for line in text.lines().skip(1).filter(|l| !l.trim().is_empty()) {
        let v: Vec<f64> = line
            .split(',')
            .filter_map(|c| c.trim().parse().ok())
            .collect();
        if v.len() != 6 {
            return Err("flight_path_invalid");
        }
        let position = Vec3::new(v[1] as f32, v[2] as f32, v[3] as f32);
        let (pitch, mut yaw) = ((v[4] as f32).to_radians(), (v[5] as f32).to_radians());
        if !usable(position)
            || !pitch.is_finite()
            || !yaw.is_finite()
            || samples.last().is_some_and(|s| v[0] <= s.seconds)
            || samples.len() == 36000
        {
            return Err("flight_path_invalid");
        }
        if let Some(last) = samples.last() {
            yaw = last.yaw + remainder(yaw - last.yaw, 2.0 * PI);
        }
        samples.push(Sample {
            seconds: v[0],
            position,
            pitch,
            yaw,
        });
    }
    if samples.len() < 2 {
        Err("flight_path_invalid")
    } else {
        Ok(samples)
    }
}

fn path_at(samples: &[Sample], seconds: f64) -> Sample {
    let (first, last) = (samples[0].seconds, samples[samples.len() - 1].seconds);
    let time = (first + seconds).clamp(first, last);
    let next = samples
        .partition_point(|s| s.seconds <= time)
        .clamp(1, samples.len() - 1);
    let leg = next - 1;
    let (from, to) = (samples[leg], samples[leg + 1]);
    let local = ((time - from.seconds) / (to.seconds - from.seconds)) as f32;
    let around = [
        samples[if leg > 0 { leg - 1 } else { leg }].position,
        from.position,
        to.position,
        samples[(leg + 2).min(samples.len() - 1)].position,
    ];
    Sample {
        seconds: time,
        position: catmull_rom(around, local),
        pitch: lerp(from.pitch, to.pitch, local),
        yaw: remainder(lerp(from.yaw, to.yaw, local), 2.0 * PI),
    }
}

// ---- camera and character -----------------------------------------------------------------

const fn joaat(text: &str) -> u32 {
    let bytes = text.as_bytes();
    let mut hash: u32 = 0;
    let mut index = 0;
    while index < bytes.len() {
        hash = hash.wrapping_add(bytes[index].to_ascii_lowercase() as u32);
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
        index += 1;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash.wrapping_add(hash << 15)
}

struct Camera(i32);

impl Camera {
    fn create(position: Vec3, heading: f32, pitch: f32) -> Result<Camera, &'static str> {
        if !owner_tick() {
            return Err("script_camera_no_owner_tick");
        }
        let cam = n::cam::create_with_params(
            joaat("DEFAULT_SCRIPTED_CAMERA"),
            position,
            Vec3::new(CAMERA_PITCH, 0.0, heading),
            field_of_view(),
            true,
            2,
        );
        if cam <= 0 {
            return Err("script_camera_not_created");
        }
        let camera = Camera(cam);
        n::cam::set_coord(cam, position);
        camera.turn(heading, pitch);
        n::cam::set_active(cam, true);
        n::cam::render_script_cams(true);
        Ok(camera)
    }
    fn turn(&self, heading: f32, pitch: f32) {
        n::cam::set_rot(self.0, Vec3::new(pitch, 0.0, heading), 2);
    }
    fn place(&self, position: Vec3, heading: f32, pitch: f32) {
        n::cam::set_coord(self.0, position);
        self.turn(heading, pitch);
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        n::cam::render_script_cams(false);
        if owner_tick() {
            n::cam::destroy(self.0);
        }
    }
}

/// The character left at the start: frozen, hidden, the world's focus on the camera.
struct Parked {
    ped: Entity,
    frozen: bool,
    hidden: bool,
}

impl Parked {
    fn new(ped: Entity) -> Parked {
        Parked {
            ped,
            frozen: false,
            hidden: false,
        }
    }
    fn hide(&mut self) {
        if !self.hidden {
            n::entity::set_visible(self.ped, false);
            self.hidden = true;
        }
    }
    fn freeze(&mut self) {
        if !self.frozen {
            n::entity::freeze_position(self.ped, true);
            self.frozen = true;
        }
    }
}

impl Drop for Parked {
    fn drop(&mut self) {
        if self.hidden {
            n::streaming::clear_focus();
            n::entity::set_visible(self.ped, true);
        }
        if self.frozen {
            n::entity::freeze_position(self.ped, false);
        }
    }
}

// ---- passes -------------------------------------------------------------------------------

const PASS_SETTINGS: &[&str] = &[
    "SCENARIO_SECONDS",
    "FLIGHT_START",
    "FLIGHT_END",
    "FLIGHT_VIA",
    "FLIGHT_TRACE",
    "FLIGHT_STATIONARY",
    "FLIGHT_FROM_SPAWN",
    "FLIGHT_INPUT",
    "FLIGHT_INPUT_REPOSITION",
    "FLIGHT_SMOOTH",
    "FLIGHT_ACTOR",
    "FLIGHT_CAMERA",
    "FLIGHT_HOUR",
    "FLIGHT_HOUR_AFTER_HALF",
    "FLIGHT_WEATHER",
    "FLIGHT_WEATHER_AFTER_HALF",
    "FLIGHT_STEP_MS",
    "FLIGHT_PEDESTRIAN_DENSITY",
    "FLIGHT_VEHICLE_DENSITY",
    "FLIGHT_PATH",
    "FLIGHT_HOUR_CHANGES",
    "FLIGHT_FOV",
];

/// Pass i's settings, BENCHMARK_P<i>_<NAME>, become BENCHMARK_<NAME>; missing ones are removed.
fn use_pass_settings(index: u64) {
    for name in PASS_SETTINGS {
        let target = format!("BENCHMARK_{name}");
        // SAFETY: only the script fiber touches these variables.
        unsafe {
            match std::env::var_os(format!("BENCHMARK_P{index}_{name}")) {
                Some(value) => std::env::set_var(&target, value),
                None => std::env::remove_var(&target),
            }
        }
    }
}

/// "MS:HOUR;MS:HOUR", up to 8, increasing and inside the flight.
fn read_hour_changes(flight_ms: u64) -> Option<Vec<(u64, i32)>> {
    let text = std::env::var("BENCHMARK_FLIGHT_HOUR_CHANGES").unwrap_or_default();
    let mut changes: Vec<(u64, i32)> = Vec::new();
    for part in text.split(';').filter(|p| !p.is_empty()) {
        let (ms, hour) = part.split_once(':')?;
        let (ms, hour): (u64, u64) = (ms.parse().ok()?, hour.parse().ok()?);
        if hour > 23
            || ms == 0
            || ms >= flight_ms
            || changes.len() == 8
            || changes.last().is_some_and(|c| ms <= c.0)
        {
            return None;
        }
        changes.push((ms, hour as i32));
    }
    Some(changes)
}

fn tick_with_density(pedestrians: u64, vehicles: u64) {
    if pedestrians < UNSET_DENSITY {
        n::population::set_ped_density_this_frame(pedestrians as f32 / 1000.0);
    }
    if vehicles < UNSET_DENSITY {
        n::population::set_vehicle_density_this_frame(vehicles as f32 / 1000.0);
    }
    wait(0);
}

fn run_pass(events: &Events, ped: Entity, anchor: Vec3, first: bool, pass: u64) -> bool {
    let seconds = setting("BENCHMARK_SCENARIO_SECONDS", 0);
    let hour = setting("BENCHMARK_FLIGHT_HOUR", 24);
    let hour_after_half = setting("BENCHMARK_FLIGHT_HOUR_AFTER_HALF", hour);
    let mut weather = setting("BENCHMARK_FLIGHT_WEATHER", 0) as u32;
    let weather_after_half = setting("BENCHMARK_FLIGHT_WEATHER_AFTER_HALF", 0) as u32;
    let smooth = flag("BENCHMARK_FLIGHT_SMOOTH");
    let hour_changes = read_hour_changes(seconds * 1000);
    let (Some(mut start), Some(finish), Some(hour_changes)) = (
        route_point("BENCHMARK_FLIGHT_START"),
        route_point("BENCHMARK_FLIGHT_END"),
        hour_changes,
    ) else {
        events.emit("error", "invalid_flight_route", Vec3::ZERO);
        return false;
    };
    if !(8..=3600).contains(&seconds)
        || hour > 23
        || hour_after_half > 23
        || (!hour_changes.is_empty() && hour_after_half != hour)
    {
        events.emit("error", "invalid_flight_route", Vec3::ZERO);
        return false;
    }
    let Some(via) = read_waypoints() else {
        events.emit("error", "invalid_flight_waypoint", Vec3::ZERO);
        return false;
    };
    let mut points = vec![start];
    points.extend(via);
    points.push(finish);
    let path = match std::env::var("BENCHMARK_FLIGHT_PATH") {
        Ok(file) if !file.is_empty() => match load_path(&file) {
            Ok(path) if distance(path[0].position, start) > POSITION_TOLERANCE => {
                events.emit("error", "flight_path_start_mismatch", start);
                return false;
            }
            Ok(path) => Some(path),
            Err(problem) => {
                events.emit("error", problem, start);
                return false;
            }
        },
        _ => None,
    };
    let duration = path.as_ref().map(|p| p[p.len() - 1].seconds - p[0].seconds);
    if path.is_none()
        && points
            .windows(2)
            .any(|w| distance(w[0], w[1]) <= POSITION_TOLERANCE)
    {
        events.emit("error", "invalid_flight_route", Vec3::ZERO);
        return false;
    }
    let path_scale = duration.map_or(1.0, |d| d / seconds as f64);
    let pedestrians = setting("BENCHMARK_FLIGHT_PEDESTRIAN_DENSITY", UNSET_DENSITY);
    let vehicles = setting("BENCHMARK_FLIGHT_VEHICLE_DENSITY", UNSET_DENSITY);
    let next_tick = || tick_with_density(pedestrians, vehicles);

    n::clock::set_time(hour as i32, 0, 0);
    next_tick();
    if first {
        events.emit_full("anchor", "player", anchor, n::clock::hours(), true, 0);
    }
    events.emit("pass", &pass.to_string(), anchor);
    if weather != 0 {
        n::misc::set_weather_type(weather);
    }
    let weather_readback = |weather: u32| {
        if weather != 0 {
            n::misc::next_weather_type_hash_name()
        } else {
            0
        }
    };

    // The camera is at the start of the route from the beginning of the pass, the character
    // hidden: it is still moved there, as the title streams the world around it.
    let mut parked = Parked::new(ped);
    let opening = match &path {
        Some(p) => path_at(p, 0.0),
        None => {
            let toward = points[1];
            Sample {
                seconds: 0.0,
                position: Vec3::new(start.x, start.y, start.z + 0.6),
                pitch: CAMERA_PITCH,
                yaw: (start.x - toward.x).atan2(toward.y - start.y),
            }
        }
    };
    let cam = match Camera::create(opening.position, opening.yaw, opening.pitch) {
        Ok(cam) => cam,
        Err(reason) => {
            events.emit("error", reason, opening.position);
            return false;
        }
    };
    parked.hide();
    n::streaming::set_focus_pos_and_vel(opening.position, Vec3::ZERO);

    let from_spawn = flag("BENCHMARK_FLIGHT_FROM_SPAWN")
        || (smooth && distance(anchor, start) <= POSITION_TOLERANCE);
    if from_spawn {
        start = anchor;
        events.emit("setup", "spawn", anchor);
    } else {
        events.emit("setup", "teleport", start);
        if distance(player_position(), start) > POSITION_TOLERANCE {
            // The title's own teleport: setting the coordinates from the script tick can wait
            // for ever on the character's update jobs.
            n::player::start_teleport(n::player::index(), start, n::entity::heading(ped));
            let teleport = qpc();
            let mut ready_since = -1.0;
            while events.since(teleport) < 20.0 {
                next_tick();
                let near = distance(player_position(), start) <= POSITION_TOLERANCE;
                if near {
                    parked.freeze();
                }
                let elapsed = events.since(teleport);
                if !near || !n::cam::is_screen_faded_in() {
                    ready_since = -1.0;
                } else {
                    if ready_since < 0.0 {
                        ready_since = elapsed;
                    }
                    if elapsed - ready_since >= 1.0 {
                        break;
                    }
                }
            }
        }
    }
    parked.freeze();
    if !from_spawn && distance(player_position(), start) > POSITION_TOLERANCE {
        if smooth {
            n::entity::set_coords_no_offset(ped, start);
        } else {
            n::entity::set_coords(ped, start);
        }
    }
    let warmup = events.emit("phase", "warmup", if from_spawn { anchor } else { start });
    while events.since(warmup) < 14.0 {
        next_tick();
    }
    let actual = player_position();
    if !usable(actual) || distance(actual, start) > POSITION_TOLERANCE || n::player::ped_id() != ped
    {
        events.emit(
            "error",
            "flight_position_mismatch",
            if usable(actual) { actual } else { Vec3::ZERO },
        );
        return false;
    }
    points[0] = actual;

    // Steady speed along the route, by length rather than by segment.
    let mut by_length: Vec<(f32, f64)> = vec![(0.0, 0.0)];
    let count = (points.len() - 1) * 16;
    let mut previous = points[0];
    let mut length = 0.0f32;
    for sample in 1..=count {
        let fraction = sample as f64 / count as f64;
        let current = route_position(&points, fraction, smooth);
        length += distance(previous, current);
        by_length.push((length, fraction));
        previous = current;
    }
    let flight_position = |fraction: f64| -> Vec3 {
        if let Some(p) = &path {
            return path_at(p, fraction.clamp(0.0, 1.0) * duration.unwrap()).position;
        }
        let target = fraction.clamp(0.0, 1.0) as f32 * by_length[by_length.len() - 1].0;
        let next = by_length.partition_point(|s| s.0 < target);
        if next == 0 {
            return points[0];
        }
        if next == by_length.len() {
            return points[points.len() - 1];
        }
        let (a, b) = (by_length[next - 1], by_length[next]);
        let f = a.1 + (b.1 - a.1) * ((target - a.0) / (b.0 - a.0)) as f64;
        route_position(&points, f, smooth)
    };
    let seconds_f = seconds as f64;
    let heading_at = |elapsed: f64| -> f32 {
        if let Some(p) = &path {
            return path_at(p, elapsed * path_scale).yaw;
        }
        let ahead = flight_position(((elapsed + 0.6) / seconds_f).min(1.0));
        let behind = flight_position(((elapsed - 0.6) / seconds_f).max(0.0));
        (behind.x - ahead.x).atan2(ahead.y - behind.y)
    };
    let pitch_at = |elapsed: f64| {
        path.as_ref()
            .map_or(CAMERA_PITCH, |p| path_at(p, elapsed * path_scale).pitch)
    };
    let eye = |p: Vec3| {
        if path.is_some() {
            p
        } else {
            Vec3::new(p.x, p.y, p.z + 0.6)
        }
    };

    cam.turn(heading_at(0.0), pitch_at(0.0));
    n::streaming::set_focus_pos_and_vel(flight_position(0.0), Vec3::ZERO);
    let observed_hour = n::clock::hours();
    if observed_hour != hour as i32 {
        events.emit_full(
            "error",
            "flight_clock_readback_mismatch",
            actual,
            observed_hour,
            false,
            0,
        );
        return false;
    }
    let Ok(mut camera_log) = File::create(run_file(&format!("p{pass}-flight-camera.csv"))) else {
        events.emit("error", "camera_telemetry_unavailable", Vec3::ZERO);
        return false;
    };
    let _ = camera_log
        .write_all(b"seconds,x,y,z,route_error_m,route_yaw_deg,camera_yaw,camera_yaw_error\n");
    let flight = events.emit_full(
        "phase",
        "flight",
        actual,
        observed_hour,
        true,
        weather_readback(weather),
    );

    let mut camera_point = eye(flight_position(0.0));
    let mut previous_camera_point = camera_point;
    let mut off_route_since = -1.0;
    let mut next_sample = 1.0;
    let place = |elapsed: f64, camera_point: &mut Vec3, previous: &mut Vec3| {
        let point = flight_position(elapsed / seconds_f);
        let ahead = flight_position(((elapsed + 0.5) / seconds_f).min(1.0));
        *previous = *camera_point;
        *camera_point = eye(point);
        cam.place(*camera_point, heading_at(elapsed), pitch_at(elapsed));
        n::streaming::set_focus_pos_and_vel(
            point,
            Vec3::new(
                (ahead.x - point.x) * 2.0,
                (ahead.y - point.y) * 2.0,
                (ahead.z - point.z) * 2.0,
            ),
        );
    };
    // The rendered camera against where it was placed (this place or the one before), once a
    // second; off the route it is checked every 0.1 s and fails after a whole second.
    let mut sample = |elapsed: f64,
                      next: &mut f64,
                      camera_point: Vec3,
                      previous: Vec3,
                      log: &mut File|
     -> Option<Vec3> {
        let actual = n::cam::final_rendered_coord();
        let route_error = distance(camera_point, actual).min(distance(previous, actual));
        let tolerance = ROUTE_TOLERANCE.max(distance(
            flight_position((elapsed - 0.25).max(0.0) / seconds_f),
            flight_position(elapsed / seconds_f),
        ));
        let heading = heading_at(elapsed).to_degrees();
        // The game reads rotations back in radians.
        let camera_heading = n::cam::final_rendered_rot(2).z.to_degrees();
        let camera_error = remainder(camera_heading - heading, 360.0).abs();
        let _ = writeln!(
            log,
            "{elapsed:.3},{:.4},{:.4},{:.4},{route_error:.2},{heading:.2},{camera_heading:.2},{camera_error:.2}",
            actual.x, actual.y, actual.z
        );
        if n::cam::is_screen_faded_in() && usable(actual) && route_error <= tolerance {
            off_route_since = -1.0;
            *next = elapsed + 1.0;
            return Some(actual);
        }
        if off_route_since < 0.0 {
            off_route_since = elapsed;
        }
        if elapsed - off_route_since < 1.0 {
            *next = elapsed + 0.1;
            return Some(actual);
        }
        events.emit(
            "error",
            "camera_not_on_route",
            if usable(actual) { actual } else { Vec3::ZERO },
        );
        None
    };

    let mut expected_hour = hour as i32;
    let mut hour_set = false;
    let mut next_change = 0;
    let half_change = hour_after_half != hour || weather_after_half != 0;
    let names = ["quarter", "half", "three_quarters"];
    for section in 1..=4 {
        let checkpoint = section as f64 * seconds_f / 4.0;
        let mut elapsed = events.since(flight);
        while elapsed < checkpoint {
            while next_change < hour_changes.len()
                && elapsed * 1000.0 >= hour_changes[next_change].0 as f64
            {
                expected_hour = hour_changes[next_change].1;
                n::clock::set_time(expected_hour, 0, 0);
                hour_set = true;
                next_change += 1;
            }
            place(elapsed, &mut camera_point, &mut previous_camera_point);
            if elapsed >= next_sample
                && sample(
                    elapsed,
                    &mut next_sample,
                    camera_point,
                    previous_camera_point,
                    &mut camera_log,
                )
                .is_none()
            {
                return false;
            }
            next_tick();
            elapsed = events.since(flight);
        }
        // The camera keeps flying through the checkpoint: a frame without a new place shows as a stop.
        place(
            events.since(flight),
            &mut camera_point,
            &mut previous_camera_point,
        );
        next_tick();
        let Some(actual) = sample(
            events.since(flight),
            &mut next_sample,
            camera_point,
            previous_camera_point,
            &mut camera_log,
        ) else {
            return false;
        };
        if section == 2 && half_change {
            if hour_after_half != hour {
                expected_hour = hour_after_half as i32;
                n::clock::set_time(expected_hour, 0, 0);
                hour_set = true;
            }
            if weather_after_half != 0 {
                weather = weather_after_half;
                n::misc::set_weather_type(weather);
            }
            place(
                events.since(flight),
                &mut camera_point,
                &mut previous_camera_point,
            );
            next_tick();
        }
        let current_hour = n::clock::hours();
        if hour_set && current_hour != expected_hour {
            events.emit_full(
                "error",
                "flight_clock_readback_mismatch",
                actual,
                current_hour,
                false,
                0,
            );
            return false;
        }
        if section < 4 {
            events.emit_full(
                "checkpoint",
                names[section - 1],
                actual,
                current_hour,
                true,
                weather_readback(weather),
            );
        } else {
            events.emit_full(
                "finish",
                "flyover",
                actual,
                current_hour,
                true,
                weather_readback(weather),
            );
        }
    }
    true
}

/// Waits until the player can play and stands somewhere usable (camera only: no need for
/// the gameplay camera or a still character).
fn wait_for_player(events: &Events) -> Option<Vec3> {
    let waiting = Instant::now();
    let timeout = setting("BENCHMARK_SCENARIO_STARTUP_TIMEOUT", 120);
    let mut reported: Option<Instant> = None;
    while waiting.elapsed().as_secs() < timeout {
        let playing = n::player::is_playing(0);
        let at = if playing {
            player_position()
        } else {
            Vec3::ZERO
        };
        if reported.is_none_or(|r| r.elapsed().as_secs() >= 2) {
            reported = Some(Instant::now());
            eprintln!(
                "virage: ready-check t={} faded_in={} playing={} pos={:.1},{:.1},{:.1}",
                waiting.elapsed().as_secs(),
                n::cam::is_screen_faded_in() as u8,
                playing as u8,
                at.x,
                at.y,
                at.z
            );
        }
        // Early on the character reads as playing at the origin (0, 0, 1): not in the world yet.
        if usable(at) && at.x.abs() + at.y.abs() > 10.0 && n::cam::is_screen_faded_in() {
            return Some(at);
        }
        wait(100);
    }
    events.emit("error", "player_or_scene_unavailable", Vec3::ZERO);
    None
}

/// The script: every pass of the session, then `finish session`.
pub fn run() {
    let Some(events) = Events::open() else {
        eprintln!("virage: cannot open scenario.jsonl");
        return;
    };
    let passes = setting("BENCHMARK_PASS_COUNT", 0);
    if !(1..=64).contains(&passes) {
        events.emit("error", "invalid_pass_count", Vec3::ZERO);
        return;
    }
    use_pass_settings(1);
    let Some(anchor) = wait_for_player(&events) else {
        return;
    };
    let ped = n::player::ped_id();
    if !ped.exists() {
        events.emit("error", "player_unavailable", Vec3::ZERO);
        return;
    }
    for index in 1..=passes {
        if index > 1 {
            use_pass_settings(index);
        }
        let at = if index == 1 {
            anchor
        } else {
            player_position()
        };
        if !run_pass(&events, ped, at, index == 1, index) {
            return;
        }
    }
    events.emit("finish", "session", player_position());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joaat_matches_the_game_hash() {
        assert_eq!(
            joaat("DEFAULT_SCRIPTED_CAMERA"),
            joaat("default_scripted_camera")
        );
        assert_eq!(joaat("a"), 0xCA2E9442);
    }

    #[test]
    fn hour_changes_must_increase_inside_the_flight() {
        // SAFETY: tests run this one at a time for this variable.
        unsafe { std::env::set_var("BENCHMARK_FLIGHT_HOUR_CHANGES", "30000:22;60000:12") };
        assert_eq!(
            read_hour_changes(90_000),
            Some(vec![(30000, 22), (60000, 12)])
        );
        assert_eq!(read_hour_changes(50_000), None);
        unsafe { std::env::remove_var("BENCHMARK_FLIGHT_HOUR_CHANGES") };
    }

    #[test]
    fn field_of_view_defaults_unless_the_request_is_in_range() {
        assert_eq!(parse_field_of_view(None), 50.0);
        assert_eq!(parse_field_of_view(Some("15")), 15.0);
        assert_eq!(parse_field_of_view(Some(" 20.5 ")), 20.5);
        assert_eq!(parse_field_of_view(Some("5")), 5.0);
        assert_eq!(parse_field_of_view(Some("120")), 120.0);
        for bad in ["4.9", "120.1", "0", "-30", "nan", "inf", "wide", ""] {
            assert_eq!(parse_field_of_view(Some(bad)), 50.0, "{bad}");
        }
    }

    #[test]
    fn a_route_goes_through_its_points() {
        let points = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(10.0, 10.0, 0.0),
        ];
        assert_eq!(route_position(&points, 0.5, false), points[1]);
        assert_eq!(route_position(&points, 1.0, true), points[2]);
    }
}
