// SPDX-License-Identifier: GPL-3.0-or-later
//! `.flight` route files and the constant-speed arc-length spline.
//!
//! The format is line based and compatible with the Legend `tools/bench`
//! routes: `key value` directives, `wp x y z` waypoints, `#` comments.
//! Legend-only directives that make no sense inside a standalone `.asi`
//! (`auto_exit`, `capture_*`, ...) are accepted and reported as ignored, so a
//! Legend route can be dropped in unchanged.

use crate::math::{Vec3, apply_pitch_deg, forward_from_pitch_yaw};

/// Largest route file read from disk.
pub const MAX_ROUTE_BYTES: u64 = 1 << 20;
const MAX_WAYPOINTS: usize = 4096;
const MAX_DURATION_S: f64 = 600.0;
const MAX_WARMUP_S: f64 = 120.0;

#[derive(Clone, Debug, PartialEq)]
pub struct FlightRoute {
    pub name: String,
    pub warmup_s: f64,
    pub duration_s: f64,
    /// `0.0` = derive the speed from the spline length (`speed_kmh auto`).
    pub speed_kmh: f64,
    /// `None` keeps the title's field of view.
    pub fov_deg: Option<f32>,
    pub pitch_deg: f32,
    pub look_ahead_m: f32,
    pub time_of_day: Option<(u8, u8)>,
    pub weather: Option<String>,
    pub disable_dof: bool,
    /// Move the local player three metres behind the camera (streaming and
    /// simulation follow the flight) instead of flying the camera alone.
    pub player_flight: bool,
    /// Standing camera at a single fixed position looking at `look_at` or
    /// `(yaw_deg, pitch_deg)`.
    pub static_camera: bool,
    /// World point the static camera aims at (`look_at x y z` or 6-float `wp`).
    pub look_at: Option<Vec3>,
    /// Optional explicit azimuth in degrees (`yaw_deg`, RAGE convention: 0 = +Y)
    /// used by `static_camera` when `look_at` is absent.
    pub yaw_deg: Option<f32>,
    pub waypoints: Vec<Vec3>,
    /// Recorded camera path (`cam t x y z pitch_deg yaw_deg`, from 0 to
    /// `duration_s`): the camera replays it as it is (#70). The waypoints are
    /// then derived from it, for the route length and the reports.
    pub camera_path: Vec<[f64; 6]>,
    /// Directives accepted for compatibility but without effect here.
    pub ignored: Vec<String>,
}

impl FlightRoute {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut route = Self {
            name: "unnamed".to_owned(),
            warmup_s: 8.0,
            duration_s: 30.0,
            speed_kmh: 100.0,
            fov_deg: Some(58.0),
            pitch_deg: -7.0,
            look_ahead_m: 20.0,
            time_of_day: None,
            weather: None,
            disable_dof: false,
            player_flight: false,
            static_camera: false,
            look_at: None,
            yaw_deg: None,
            waypoints: Vec::new(),
            camera_path: Vec::new(),
            ignored: Vec::new(),
        };
        let mut speed_explicit = false;
        let mut wp_look_at: Option<Vec3> = None;
        let mut has_explicit_look_at = false;
        let mut has_yaw_deg = false;
        for (idx, raw) in text.trim_start_matches('\u{FEFF}').lines().enumerate() {
            let n = idx + 1;
            let line = raw.split('#').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            let f32v = |s: &str| -> Result<f32, String> {
                s.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| format!("line {n}: invalid number `{}`", shown(s)))
            };
            let f64v = |s: &str| -> Result<f64, String> {
                s.parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| format!("line {n}: invalid number `{}`", shown(s)))
            };
            let boolv =
                |s: &str| parse_bool(s).ok_or_else(|| format!("line {n}: invalid bool `{}`", shown(s)));
            match parts.as_slice() {
                ["name", v] => {
                    if !valid_ident(v) {
                        return Err(format!("line {n}: name must be [A-Za-z0-9_.-]{{1,64}}"));
                    }
                    route.name = (*v).to_owned();
                }
                ["mode", "player_flight"] => {
                    route.player_flight = true;
                    route.static_camera = false;
                }
                ["mode", "camera"] => {
                    route.player_flight = false;
                    route.static_camera = false;
                }
                ["mode", "static_camera"] => {
                    route.player_flight = false;
                    route.static_camera = true;
                }
                ["mode", other] => {
                    return Err(format!(
                        "line {n}: mode `{}` is not supported by BenchFlight.asi (use player_flight, camera or static_camera)",
                        shown(other)
                    ));
                }
                ["warmup_s", v] => {
                    route.warmup_s = f64v(v)?;
                    if !(0.0..=MAX_WARMUP_S).contains(&route.warmup_s) {
                        return Err(format!("line {n}: warmup_s must be in 0..={MAX_WARMUP_S}"));
                    }
                }
                ["duration_s", v] => {
                    route.duration_s = f64v(v)?;
                    if !(route.duration_s > 0.0 && route.duration_s <= MAX_DURATION_S) {
                        return Err(format!(
                            "line {n}: duration_s must be in (0, {MAX_DURATION_S}]"
                        ));
                    }
                }
                ["speed_kmh", "auto"] => {
                    route.speed_kmh = 0.0;
                    speed_explicit = true;
                }
                ["speed_kmh", v] => {
                    route.speed_kmh = f64v(v)?;
                    if !(0.0..=1000.0).contains(&route.speed_kmh) {
                        return Err(format!("line {n}: speed_kmh must be in 0..=1000"));
                    }
                    speed_explicit = true;
                }
                ["fov", "keep" | "title" | "default"] => route.fov_deg = None,
                ["fov", v] => {
                    let fov = f32v(v)?;
                    if !(10.0..=125.0).contains(&fov) {
                        return Err(format!("line {n}: fov must be in 10..=125"));
                    }
                    route.fov_deg = Some(fov);
                }
                ["pitch_deg", v] => route.pitch_deg = f32v(v)?.clamp(-85.0, 85.0),
                ["yaw_deg", v] => {
                    route.yaw_deg = Some(f32v(v)?);
                    has_yaw_deg = true;
                }
                ["look_at", x, y, z] => {
                    route.look_at = Some(Vec3::new(f32v(x)?, f32v(y)?, f32v(z)?));
                    has_explicit_look_at = true;
                }
                ["look_ahead_m", v] => {
                    route.look_ahead_m = f32v(v)?;
                    if route.look_ahead_m < 0.5 {
                        return Err(format!("line {n}: look_ahead_m must be >= 0.5"));
                    }
                }
                ["time_of_day", "keep" | "default"] => route.time_of_day = None,
                ["time_of_day", v] => {
                    route.time_of_day = Some(
                        parse_hhmm(v)
                            .ok_or_else(|| format!("line {n}: time_of_day must be HH:MM"))?,
                    );
                }
                ["weather", "keep" | "default" | "none"] => route.weather = None,
                ["weather", v] => {
                    if !valid_weather(v) {
                        return Err(format!("line {n}: weather must be [a-z0-9_]{{1,63}}"));
                    }
                    route.weather = Some(v.to_ascii_lowercase());
                }
                ["disable_dof", v] => route.disable_dof = boolv(v)?,
                ["cam", t, x, y, z, pitch, yaw] => {
                    if route.camera_path.len() >= crate::scenario::MAX_CAMERA_SAMPLES {
                        return Err(format!("line {n}: more than {} `cam` samples", crate::scenario::MAX_CAMERA_SAMPLES));
                    }
                    route.camera_path.push([f64v(t)?, f64v(x)?, f64v(y)?, f64v(z)?, f64v(pitch)?, f64v(yaw)?]);
                }
                ["wp", x, y, z] => route
                    .waypoints
                    .push(Vec3::new(f32v(x)?, f32v(y)?, f32v(z)?)),
                ["wp", x, y, z, lx, ly, lz] => {
                    let target = Vec3::new(f32v(lx)?, f32v(ly)?, f32v(lz)?);
                    route
                        .waypoints
                        .push(Vec3::new(f32v(x)?, f32v(y)?, f32v(z)?));
                    if wp_look_at.is_none() {
                        wp_look_at = Some(target);
                    }
                }
                [
                    key @ ("auto_exit" | "menu_auto_continue" | "skip_cutscenes"
                    | "trace_positions" | "capture_interval_s"),
                    _,
                ]
                | [key @ "capture_window_s", _, _] => route.ignored.push((*key).to_owned()),
                ["hover", ..] => return Err(format!("line {n}: hover spots are not supported")),
                // Only the first word: a file that is not a route never has
                // a whole line of its echoed into the log.
                _ => {
                    return Err(format!(
                        "line {n}: unrecognized directive `{}`",
                        shown(parts.first().copied().unwrap_or_default())
                    ));
                }
            }
            if route.waypoints.len() > MAX_WAYPOINTS {
                return Err(format!("more than {MAX_WAYPOINTS} waypoints"));
            }
        }
        if !route.camera_path.is_empty() {
            if route.static_camera || route.player_flight {
                return Err("`cam` samples need mode camera".to_owned());
            }
            if !route.waypoints.is_empty() {
                return Err("a route has either `cam` samples or `wp` waypoints, not both".to_owned());
            }
            if speed_explicit && route.speed_kmh > 0.0 {
                return Err("`cam` samples set their own speed: use speed_kmh auto".to_owned());
            }
            route.speed_kmh = 0.0;
            crate::scenario::RecordedCameraPath::from_samples(&route.camera_path).map_err(|e| format!("cam: {e}"))?;
            let (first, last) = (route.camera_path[0][0], route.camera_path[route.camera_path.len() - 1][0]);
            if first.abs() > 1e-6 || (last - route.duration_s).abs() > 1e-3 {
                return Err(format!("`cam` samples must run from 0 to duration_s ({} s), not {first} to {last}", route.duration_s));
            }
            route.waypoints = path_waypoints(&route.camera_path);
        }
        if route.static_camera {
            if !speed_explicit {
                route.speed_kmh = 0.0;
            } else if route.speed_kmh > 0.0 {
                return Err("static_camera requires speed_kmh 0 (or omitted)".to_owned());
            }
            if route.look_at.is_none()
                && let Some(target) = wp_look_at
            {
                route.look_at = Some(target);
            } else if has_explicit_look_at && wp_look_at.is_some() {
                route.ignored.push("wp look-at".to_owned());
            }
            if route.look_at.is_some() && has_yaw_deg {
                route.ignored.push("yaw_deg".to_owned());
            }
            if route.waypoints.len() != 1 {
                return Err("static_camera needs exactly 1 `wp` camera position".to_owned());
            }
            if route.static_forward().is_none() {
                return Err(
                    "static_camera needs `look_at x y z` (distinct from `wp`) or `yaw_deg`"
                        .to_owned(),
                );
            }
        } else {
            if wp_look_at.is_some() {
                route.ignored.push("wp look-at".to_owned());
            }
            if has_explicit_look_at {
                route.ignored.push("look_at".to_owned());
            }
            if has_yaw_deg {
                route.ignored.push("yaw_deg".to_owned());
            }
            if route.waypoints.len() < 2 {
                return Err("route needs at least 2 `wp` waypoints".to_owned());
            }
            if route.player_flight && route.warmup_s < 1.0 {
                return Err("player_flight needs at least 1 s warmup".to_owned());
            }
        }
        Ok(route)
    }

    /// Mode identifier written into `route.mode` of the run document.
    pub fn mode_name(&self) -> &'static str {
        if self.static_camera {
            "static_camera"
        } else if self.player_flight {
            "player_flight"
        } else {
            "camera"
        }
    }

    /// Normalized viewing direction for a `static_camera` route.
    pub fn static_forward(&self) -> Option<Vec3> {
        if !self.static_camera {
            return None;
        }
        let pos = *self.waypoints.first()?;
        if let Some(target) = self.look_at {
            let delta = target - pos;
            if delta.len() < 0.01 {
                return None;
            }
            return delta.normalize();
        }
        self.yaw_deg
            .map(|yaw| forward_from_pitch_yaw(self.pitch_deg.to_radians(), yaw.to_radians()))
    }

    /// Effective speed in m/s for a spline of `total_len` metres.
    pub fn speed_mps(&self, total_len: f64) -> f64 {
        if self.static_camera {
            0.0
        } else if self.speed_kmh > 0.0 {
            self.speed_kmh / 3.6
        } else {
            total_len / self.duration_s
        }
    }
}

/// Points along a recorded path for the spline of a `cam` route: at least
/// 2 m apart, the last sample always kept, at most `MAX_WAYPOINTS`.
fn path_waypoints(samples: &[[f64; 6]]) -> Vec<Vec3> {
    let p = |r: &[f64; 6]| Vec3::new(r[1] as f32, r[2] as f32, r[3] as f32);
    let total: f32 = samples.windows(2).map(|w| p(&w[0]).dist(p(&w[1]))).sum();
    let spacing = (total / (MAX_WAYPOINTS - 1) as f32).max(2.0);
    let mut out = vec![p(&samples[0])];
    for r in &samples[1..] {
        if p(r).dist(*out.last().unwrap()) >= spacing {
            out.push(p(r));
        }
    }
    let end = p(&samples[samples.len() - 1]);
    if out.len() > 1 && out.last().unwrap().dist(end) < spacing {
        out.pop();
    }
    if out.last().unwrap().dist(end) > 0.01 {
        out.push(end);
    }
    if out.len() < 2 {
        // A stationary or tiny looping path (a pan in place): the `cam` lines
        // drive the camera; the nominal route only needs two distinct points.
        let a = out[0];
        out.push(Vec3::new(a.x, a.y, a.z + 0.01));
    }
    out
}

pub fn parse_bool(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub fn parse_hhmm(v: &str) -> Option<(u8, u8)> {
    let (hh, mm) = v.trim().split_once(':')?;
    let h: u8 = hh.parse().ok()?;
    let m: u8 = mm.parse().ok()?;
    (h <= 23 && m <= 59 && mm.len() == 2).then_some((h, m))
}

pub fn valid_weather(v: &str) -> bool {
    (1..=63).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A word of the route file as error messages show it: at most 24
/// characters of `[A-Za-z0-9_.:+-]`, anything else as `?`.
fn shown(s: &str) -> String {
    let mut out: String = s
        .chars()
        .take(24)
        .map(|c| if c.is_ascii_alphanumeric() || "_.:+-".contains(c) { c } else { '?' })
        .collect();
    if s.chars().count() > 24 {
        out.push_str("...");
    }
    out
}

fn valid_ident(v: &str) -> bool {
    (1..=64).contains(&v.len())
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Centripetal Catmull-Rom spline (`alpha = 0.5`) with an arc-length table,
/// so that a constant distance step is a constant speed along the curve.
#[derive(Clone, Debug)]
pub struct ArcSpline {
    points: Vec<Vec3>,
    cum_dist: Vec<f64>,
    total_len: f64,
}

impl ArcSpline {
    const SUBDIVS: usize = 128;

    pub fn build(waypoints: &[Vec3]) -> Result<Self, String> {
        let n = waypoints.len();
        if n < 2 {
            return Err("spline needs at least 2 waypoints".to_owned());
        }
        let mut pts = Vec::with_capacity(n + 2);
        // Reflected end points give natural end tangents.
        pts.push(waypoints[0].scale(2.0) - waypoints[1]);
        pts.extend_from_slice(waypoints);
        pts.push(waypoints[n - 1].scale(2.0) - waypoints[n - 2]);

        let mut samples = Vec::with_capacity((n - 1) * Self::SUBDIVS + 1);
        let mut cum = Vec::with_capacity((n - 1) * Self::SUBDIVS + 1);
        let mut total = 0.0f64;
        for seg in 0..n - 1 {
            let first = if seg == 0 { 0 } else { 1 };
            for i in first..=Self::SUBDIVS {
                let u = i as f32 / Self::SUBDIVS as f32;
                let p =
                    catmull_rom_centripetal(pts[seg], pts[seg + 1], pts[seg + 2], pts[seg + 3], u);
                if !p.is_finite() {
                    return Err("spline produced a non-finite point".to_owned());
                }
                if let Some(&prev) = samples.last() {
                    total += f64::from(p.dist(prev));
                }
                samples.push(p);
                cum.push(total);
            }
        }
        if total < 0.01 {
            return Err("spline arc length must be > 0.01 m".to_owned());
        }
        Ok(Self {
            points: samples,
            cum_dist: cum,
            total_len: total,
        })
    }

    pub fn total_len(&self) -> f64 {
        self.total_len
    }

    /// Position at arc length `s` (clamped to the ends).
    pub fn sample_pos(&self, s: f64) -> Vec3 {
        if s.is_nan() || s <= 0.0 {
            return self.points[0];
        }
        if s >= self.total_len {
            return self.points[self.points.len() - 1];
        }
        let idx = self.cum_dist.partition_point(|&d| d < s).max(1);
        let (d0, d1) = (self.cum_dist[idx - 1], self.cum_dist[idx]);
        let t = ((s - d0) / (d1 - d0).max(1e-9)).clamp(0.0, 1.0) as f32;
        let (a, b) = (self.points[idx - 1], self.points[idx]);
        a + (b - a).scale(t)
    }

    /// Arc length and distance of the spline sample nearest to `p`, searching
    /// forward from arc length `from_s` (runs only move forward). A full scan
    /// is used when the forward window finds nothing closer than `window_m`.
    pub fn nearest(&self, p: Vec3, from_s: f64, window_m: f64) -> (f64, f32) {
        let scan = |lo: usize, hi: usize| {
            let mut best = (lo, f32::INFINITY);
            for (offset, &pt) in self.points[lo..hi].iter().enumerate() {
                let d = pt.dist(p);
                if d < best.1 {
                    best = (lo + offset, d);
                }
            }
            best
        };
        let lo = self
            .cum_dist
            .partition_point(|&d| d < from_s - window_m)
            .min(self.points.len() - 1);
        let hi = self
            .cum_dist
            .partition_point(|&d| d <= from_s + window_m)
            .max(lo + 1)
            .min(self.points.len());
        let mut best = scan(lo, hi);
        if f64::from(best.1) > window_m
            || (best.0 == lo && lo > 0)
            || (best.0 + 1 == hi && hi < self.points.len())
        {
            best = scan(0, self.points.len());
        }
        // Refine on the two neighbouring chords.
        let mut out = (self.cum_dist[best.0], best.1);
        for (a, b) in [
            (best.0.saturating_sub(1), best.0),
            (best.0, (best.0 + 1).min(self.points.len() - 1)),
        ] {
            if a == b {
                continue;
            }
            let (pa, pb) = (self.points[a], self.points[b]);
            let ab = pb - pa;
            let t = ((p - pa).dot(ab) / ab.dot(ab).max(1e-12)).clamp(0.0, 1.0);
            let q = pa + ab.scale(t);
            let d = q.dist(p);
            if d < out.1 {
                out = (
                    self.cum_dist[a] + f64::from(t) * (self.cum_dist[b] - self.cum_dist[a]),
                    d,
                );
            }
        }
        out
    }

    /// Viewing direction at `s`: towards the point `look_ahead_m` further on,
    /// tilted by `pitch_deg`. Near the end the final tangent is used.
    pub fn sample_forward(&self, s: f64, look_ahead_m: f32, pitch_deg: f32) -> Vec3 {
        let la = f64::from(look_ahead_m.max(1.0));
        let dir = if s + la <= self.total_len {
            self.sample_pos(s + la) - self.sample_pos(s)
        } else {
            let tail = (self.total_len - la).max(0.0);
            self.sample_pos(self.total_len) - self.sample_pos(tail)
        };
        apply_pitch_deg(dir, pitch_deg)
    }
}

fn catmull_rom_centripetal(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, u: f32) -> Vec3 {
    let dt = |a: Vec3, b: Vec3| a.dist(b).sqrt().max(1e-4);
    let t0 = 0.0f32;
    let t1 = t0 + dt(p0, p1);
    let t2 = t1 + dt(p1, p2);
    let t3 = t2 + dt(p2, p3);
    let t = t1 + u * (t2 - t1);
    let lerp = |a: Vec3, b: Vec3, ta: f32, tb: f32| {
        let w = (t - ta) / (tb - ta).max(1e-5);
        a.scale(1.0 - w) + b.scale(w)
    };
    let a1 = lerp(p0, p1, t0, t1);
    let a2 = lerp(p1, p2, t1, t2);
    let a3 = lerp(p2, p3, t2, t3);
    let b1 = lerp(a1, a2, t0, t2);
    let b2 = lerp(a2, a3, t1, t3);
    lerp(b1, b2, t1, t2)
}

/// Every route shipped in `routes/` (file name, contents). The runner
/// installs these next to the `.asi`.
pub const SHIPPED_ROUTES: &[(&str, &str)] = &[
    (
        "city_60s.flight",
        include_str!("../../../routes/city_60s.flight"),
    ),
    (
        "city_60s_reverse.flight",
        include_str!("../../../routes/city_60s_reverse.flight"),
    ),
    (
        "city_60s_camera.flight",
        include_str!("../../../routes/city_60s_camera.flight"),
    ),
    (
        "city_30s_smoke.flight",
        include_str!("../../../routes/city_30s_smoke.flight"),
    ),
    (
        "city_brickell_50kmh_60s.flight",
        include_str!("../../../routes/city_brickell_50kmh_60s.flight"),
    ),
    (
        "static_gpu_30s.flight",
        include_str!("../../../routes/static_gpu_30s.flight"),
    ),
    (
        "night_fog_60s.flight",
        include_str!("../../../routes/night_fog_60s.flight"),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    const SHIPPED: &[(&str, &str)] = SHIPPED_ROUTES;

    /// `route_sha256` hashes the file bytes: a checkout that turned the line
    /// ends into CRLF would give the same route another hash on another
    /// machine (`.gitattributes` pins `*.flight` to LF).
    #[test]
    fn shipped_routes_have_lf_line_ends_on_every_checkout() {
        for (name, text) in SHIPPED {
            assert!(!text.contains('\r'), "{name} has CR line ends: route hashes would differ between machines");
        }
    }

    #[test]
    fn default_city_route_matches_the_legend_reference_course() {
        let r = FlightRoute::parse(SHIPPED[0].1).unwrap();
        assert_eq!(r.name, "city_60s");
        assert!(r.player_flight && r.disable_dof);
        assert_eq!((r.warmup_s, r.duration_s, r.speed_kmh), (10.0, 60.0, 100.0));
        assert_eq!(r.time_of_day, Some((15, 0)));
        assert_eq!(r.weather.as_deref(), Some("am_clear"));
        assert_eq!(r.waypoints.len(), 17);
        assert_eq!(r.waypoints[0], Vec3::new(-432.0, 737.0, 5.5));
        assert_eq!(r.waypoints[16], Vec3::new(-720.0, -1025.0, 5.5));
        assert!(r.ignored.is_empty());
    }

    #[test]
    fn every_shipped_route_parses_and_is_long_enough_for_its_speed() {
        for (file, text) in SHIPPED {
            let r = FlightRoute::parse(text).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert_eq!(
                format!("{}.flight", r.name),
                *file,
                "name must match file name"
            );
            if r.static_camera {
                assert_eq!(r.waypoints.len(), 1, "{file}");
                assert_eq!(r.speed_kmh, 0.0, "{file}");
                assert!(r.static_forward().is_some(), "{file}");
            } else {
                let sp = ArcSpline::build(&r.waypoints).unwrap();
                let needed = r.speed_mps(sp.total_len()) * r.duration_s;
                assert!(
                    sp.total_len() + 1.0 >= needed,
                    "{file}: {} m < {needed} m",
                    sp.total_len()
                );
            }
            assert!(r.ignored.is_empty(), "{file}: {:?}", r.ignored);
        }
    }

    #[test]
    fn static_camera_routes_parse_with_look_at_or_yaw_and_reject_bad_forms() {
        let by_look = FlightRoute::parse(
            "name spot\nmode static_camera\nduration_s 30\nwp 10 20 5\nlook_at 10 120 5\n",
        )
        .unwrap();
        assert!(by_look.static_camera && !by_look.player_flight);
        assert_eq!(by_look.mode_name(), "static_camera");
        assert_eq!(by_look.speed_kmh, 0.0);
        assert_eq!(by_look.speed_mps(0.0), 0.0);
        assert!(by_look.static_forward().unwrap().dist(Vec3::new(0.0, 1.0, 0.0)) < 1e-5);

        let by_yaw = FlightRoute::parse(
            "name spot_yaw\nmode static_camera\nduration_s 15\nyaw_deg 90\npitch_deg 0\nwp 0 0 10\n",
        )
        .unwrap();
        assert!(by_yaw.static_forward().unwrap().dist(Vec3::new(-1.0, 0.0, 0.0)) < 1e-5);

        // 6-float Legend waypoint also provides look_at for static_camera.
        let by_wp6 = FlightRoute::parse(
            "name spot_wp6\nmode static_camera\nduration_s 15\nwp 0 0 10 100 0 10\n",
        )
        .unwrap();
        assert!(by_wp6.ignored.is_empty());
        assert!(by_wp6.static_forward().unwrap().dist(Vec3::new(1.0, 0.0, 0.0)) < 1e-5);

        // Invalid static_camera definitions.
        assert!(FlightRoute::parse("mode static_camera\nwp 0 0 5\n").is_err());
        assert!(FlightRoute::parse("mode static_camera\nwp 0 0 5\nlook_at 0 0 5\n").is_err());
        assert!(FlightRoute::parse("mode static_camera\nwp 0 0 5\nwp 10 0 5\nlook_at 20 0 5\n").is_err());
        assert!(FlightRoute::parse("mode static_camera\nspeed_kmh 50\nwp 0 0 5\nlook_at 10 0 5\n").is_err());
    }

    #[test]
    fn reverse_route_is_the_mirrored_course() {
        let fwd = FlightRoute::parse(SHIPPED[0].1).unwrap();
        let rev = FlightRoute::parse(SHIPPED[1].1).unwrap();
        let mut w = fwd.waypoints.clone();
        w.reverse();
        assert_eq!(w, rev.waypoints);
    }

    #[test]
    fn legend_routes_drop_in_with_ignored_directives_reported() {
        let legend = "name vice_city_player_60s\nwarmup_s 10.0\nduration_s 60.0\nauto_exit true\n\
                      menu_auto_continue true\nskip_cutscenes true\ncapture_interval_s 0.2\n\
                      capture_window_s 1 2\ntrace_positions true\nmode player_flight\n\
                      wp 0 0 5\nwp 0 2000 5\n";
        let r = FlightRoute::parse(legend).unwrap();
        assert!(r.player_flight);
        assert_eq!(r.ignored.len(), 6);
    }

    #[test]
    fn parser_rejects_bad_input_with_line_numbers() {
        let base = "wp 0 0 5\nwp 100 0 5\n";
        for (bad, needle) in [
            ("time_of_day 25:00", "line 3"),
            ("time_of_day 15:7", "line 3"),
            ("fov 200", "fov"),
            ("duration_s 0", "duration_s"),
            ("duration_s 9999", "duration_s"),
            ("warmup_s -1", "warmup_s"),
            ("speed_kmh NaN", "invalid number"),
            ("weather am clear!", "unrecognized"),
            ("weather Am-Clear", "weather"),
            ("mode gameplay", "not supported"),
            ("hover a 1 2 3 4 5 6", "hover"),
            ("look_ahead_m 0.1", "look_ahead_m"),
            ("name ../../evil", "name"),
            ("bogus 1", "unrecognized"),
        ] {
            let err = FlightRoute::parse(&format!("{base}{bad}\n")).unwrap_err();
            assert!(err.contains(needle), "{bad}: {err}");
        }
        assert!(FlightRoute::parse("wp 0 0 0\n").is_err());
        assert!(
            FlightRoute::parse("mode player_flight\nwarmup_s 0.5\nwp 0 0 0\nwp 9 9 9").is_err()
        );
        // A file that is not a route: the error names the line and its
        // first word (cut to 24 characters), never the rest of the line.
        let foreign = FlightRoute::parse("password = hunter2 secret\n").unwrap_err();
        assert_eq!(foreign, "line 1: unrecognized directive `password`");
        let long = FlightRoute::parse("C:\\Users\\someone\\very\\long\\path 1\n").unwrap_err();
        assert_eq!(long, "line 1: unrecognized directive `C:?Users?someone?very?lo...`");
        let num = FlightRoute::parse(&format!("{base}fov token=abc/def\n")).unwrap_err();
        assert_eq!(num, "line 3: invalid number `token?abc?def`");
        // BOM, CRLF and trailing comments are fine.
        let ok = FlightRoute::parse("\u{FEFF}wp 0 0 5 # a\r\nwp 100 0 5\r\nweather AM_CLEAR\r\n")
            .unwrap();
        assert_eq!(ok.weather.as_deref(), Some("am_clear"));
    }

    #[test]
    fn spline_keeps_constant_speed_and_passes_through_waypoints() {
        let wps = [
            Vec3::new(0.0, 0.0, 20.0),
            Vec3::new(250.0, 120.0, 22.0),
            Vec3::new(500.0, 350.0, 21.0),
            Vec3::new(820.0, 520.0, 20.0),
        ];
        let sp = ArcSpline::build(&wps).unwrap();
        let v = 100.0 / 3.6;
        let mut prev = sp.sample_pos(0.0);
        for step in 1..=60 {
            let cur = sp.sample_pos(v * f64::from(step) * 0.5);
            let speed = f64::from(cur.dist(prev)) / 0.5;
            assert!((speed - v).abs() < 0.25, "step {step}: {speed}");
            prev = cur;
        }
        assert_eq!(sp.sample_pos(-5.0), wps[0]);
        assert_eq!(sp.sample_pos(f64::NAN), wps[0]);
        assert!(sp.sample_pos(1e9).dist(wps[3]) < 1e-3);
        let f = sp.sample_forward(sp.total_len(), 25.0, -1.0);
        assert!(f.is_finite() && (f.len() - 1.0).abs() < 1e-5);
        for s in [0.0, 123.4, 700.0, sp.total_len()] {
            let (back, d) = sp.nearest(sp.sample_pos(s), s - 5.0, 50.0);
            assert!((back - s).abs() < 0.05 && d < 1e-3, "{s}: {back} {d}");
        }
        let (_, off) = sp.nearest(sp.sample_pos(300.0) + Vec3::new(0.0, 0.0, 7.0), 0.0, 50.0);
        assert!((off - 7.0).abs() < 0.05);
        assert!(ArcSpline::build(&wps[..1]).is_err());
        assert!(ArcSpline::build(&[wps[0], wps[0]]).is_err());
    }

    #[test]
    fn spline_nearest_falls_back_when_best_hits_window_boundary() {
        // Reproduces a single valid stutter frame advancing between window_m (60 m)
        // and 2 * window_m (120 m) along city_30s_smoke at 100 km/h (27.78 m/s):
        // previously the clamped boundary sample had distance <= 60 m and skipped
        // the global fallback, producing a false ~54.5 m off-route error.
        let route = FlightRoute::parse(SHIPPED_ROUTES[3].1).unwrap();
        let sp = ArcSpline::build(&route.waypoints).unwrap();
        let s_prev = 200.0;
        let s_stutter = s_prev + 114.5;
        let (found_s, dist) = sp.nearest(sp.sample_pos(s_stutter), s_prev, 60.0);
        assert!(
            dist < 0.05 && (found_s - s_stutter).abs() < 0.1,
            "stutter step inside (60 m, 120 m] must not report false off-route: s={found_s} d={dist}"
        );

        // A backward jump inside (60 m, 120 m] must resolve to the true earlier s
        // (so the verifier detects a backward step instead of misreporting off-route).
        let s_back = s_prev - 90.0;
        let (back_s, back_d) = sp.nearest(sp.sample_pos(s_back), s_prev, 60.0);
        assert!(
            back_d < 0.05 && (back_s - s_back).abs() < 0.1,
            "backward jump must resolve accurately: s={back_s} d={back_d}"
        );

        // Genuine lateral off-route displacement is still reported accurately.
        let (_, lateral_d) = sp.nearest(sp.sample_pos(s_prev + 10.0) + Vec3::new(0.0, 0.0, 12.0), s_prev, 60.0);
        assert!((lateral_d - 12.0).abs() < 0.1, "lateral_d={lateral_d}");
    }

    #[test]
    fn hhmm_and_bool_helpers() {
        assert_eq!(parse_hhmm("15:00"), Some((15, 0)));
        assert_eq!(parse_hhmm("00:59"), Some((0, 59)));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm("1500"), None);
        assert_eq!(parse_bool("ON"), Some(true));
        assert_eq!(parse_bool("nein"), None);
    }
}
