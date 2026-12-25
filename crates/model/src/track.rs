// SPDX-License-Identifier: GPL-3.0-or-later
//! VIrage TOML tracks (`tracks/*.toml`) resolved into ordered passes.
//!
//! This is the single resolver the unified DLL and the VIrage runner share
//! (issue #36, option C). It follows `virage/track_config.py` rule for rule,
//! and its `track_sha256` is computed the same way, from the raw bytes of
//! every file, so fingerprints of existing tracks do not change:
//!
//! - a plain track: SHA-256 of its bytes;
//! - a track of tracks (`[[include]]`): SHA-256 of its bytes followed by
//!   `"\n<part>:<part_sha256>"` for every included pass, in order.
//!
//! Python's `round` rounds half to even; so does this resolver.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use toml::{Table, Value as Toml};

/// Version of the JSON [`ResolvedTrack::to_json`] writes.
pub const RESOLVED_TRACK_SCHEMA: u32 = 1;

pub const WEATHER: [&str; 3] = ["sunny", "overcast", "fog"];

const PASS_KEYS: &[&str] = &[
    "name",
    "seconds",
    "speed_mps",
    "hour",
    "hour_after_half",
    "weather",
    "weather_after_half",
    "hour_changes",
    "pedestrian_density",
    "vehicle_density",
    "trace",
    "camera_nudge_s",
    "fov_deg",
];
/// What a track made of other tracks may impose on every pass it includes.
const OVERRIDE_KEYS: &[&str] = &["camera_nudge_s", "pedestrian_density", "vehicle_density", "trace", "motion", "fov_deg"];
const RESERVED_ENV: &[&str] = &[
    "VICTORY_GAME_DIR",
    "VICTORY_DATA_DIR",
    "VICTORY_LOAD_DLLS",
    "VICTORY_CACHE_DIR",
    "VICTORY_CONTROLS",
    "VICTORY_KEYS",
    "VICTORY_KEYS_FROM",
    "VICTORY_KEYS_FILE",
    "VICTORY_INPUT_REPLAY",
];

/// One camera sample of a recorded path: seconds, x, y, z, pitch_deg, yaw_deg.
pub type CameraSample = [f64; 6];

/// One pass of a resolved track, with the settings `track_config.py` gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedPass {
    pub track: String,
    pub track_sha256: String,
    /// The plain track the pass comes from (same as `track` when not included).
    pub part: String,
    pub part_sha256: String,
    pub pass_name: String,
    pub port_environment: BTreeMap<String, String>,
    pub densities: BTreeMap<String, f64>,
    pub seconds: u32,
    pub requested_speed_mps: Option<f64>,
    pub anchor: Option<[f64; 3]>,
    pub anchor_radius: f64,
    pub flight_start: [f64; 3],
    pub flight_via: Vec<[f64; 3]>,
    pub flight_end: [f64; 3],
    pub flight_motion: String,
    pub flight_path: Option<Vec<CameraSample>>,
    pub flight_step_ms: u32,
    pub flight_hour: u8,
    pub flight_hour_after_half: Option<u8>,
    pub flight_weather: Option<String>,
    pub flight_weather_after_half: Option<String>,
    pub flight_hour_changes: Vec<(f64, u8)>,
    pub camera_nudge_s: Option<f64>,
    pub flight_trace: bool,
    /// Vertical field of view in degrees, when the pass sets one.
    pub flight_fov: Option<f64>,
}

/// The passes of a track, in flight order.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedTrack {
    pub name: String,
    pub sha256: String,
    pub passes: Vec<ResolvedPass>,
}

type Res<T> = Result<T, String>;

/// Reads the track at `path` and every track it includes.
pub fn resolve_track(path: &Path) -> Res<ResolvedTrack> {
    let passes = read_track(path, &Table::new(), &[])?;
    let first = passes.first().ok_or("A track must contain at least one pass")?;
    Ok(ResolvedTrack { name: first.track.clone(), sha256: first.track_sha256.clone(), passes })
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn hex(digest: impl AsRef<[u8]>) -> String {
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Python's `round`: to the nearest integer, ties to even.
fn round_half_even(v: f64) -> f64 {
    v.round_ties_even()
}

fn table<'a>(value: Option<&'a Toml>, keys: &[&str], label: &str) -> Res<&'a Table> {
    let Some(Toml::Table(t)) = value else {
        return Err(format!("{label} must be a table"));
    };
    let extra: BTreeSet<&str> = t.keys().map(String::as_str).filter(|k| !keys.contains(k)).collect();
    if !extra.is_empty() {
        return Err(format!("Unknown {label} setting: {}", extra.into_iter().collect::<Vec<_>>().join(", ")));
    }
    Ok(t)
}

/// A TOML number as Python's `number` accepts it (booleans never; integers
/// only when `integer`).
fn number(value: Option<&Toml>, lower: f64, upper: f64, label: &str, integer: bool) -> Res<f64> {
    let v = match value {
        Some(Toml::Integer(i)) => *i as f64,
        Some(Toml::Float(f)) if !integer => *f,
        _ => f64::NAN,
    };
    if !(lower <= v && v <= upper) {
        return Err(format!("{label} must be in [{}, {}]", fmt_num(lower), fmt_num(upper)));
    }
    Ok(v)
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{v}") }
}

fn finite(value: &Toml) -> Option<f64> {
    match value {
        Toml::Integer(i) => Some(*i as f64),
        Toml::Float(f) if f.is_finite() => Some(*f),
        _ => None,
    }
}

fn point(value: Option<&Toml>, label: &str) -> Res<[f64; 3]> {
    let err = || format!("{label} must contain three finite world coordinates");
    let Some(Toml::Array(items)) = value else { return Err(err()) };
    let coords: Option<Vec<f64>> = items.iter().map(finite).collect();
    match coords.as_deref() {
        Some([x, y, z]) if [x, y, z].iter().any(|v| **v != 0.0) => Ok([*x, *y, *z]),
        _ => Err(err()),
    }
}

fn dist(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f64>().sqrt()
}

fn check_camera_samples(rows: &[Toml], label: &str) -> Res<Vec<CameraSample>> {
    let mut samples: Vec<CameraSample> = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        let values: Option<Vec<f64>> = match row {
            Toml::Array(items) => items.iter().map(finite).collect(),
            _ => None,
        };
        match values.as_deref() {
            Some(&[t, x, y, z, p, w]) if samples.last().is_none_or(|last| t > last[0]) => {
                samples.push([t, x, y, z, p, w]);
            }
            _ => return Err(format!("{label}: sample {} is not a later sample of six numbers", i + 1)),
        }
    }
    if !(2..=36000).contains(&samples.len()) {
        return Err(format!("{label}: a path needs 2 to 36000 samples"));
    }
    Ok(samples)
}

fn hour_schedule(value: Option<&Toml>, seconds: f64, name: &str) -> Res<Vec<(f64, u8)>> {
    let label = format!("{name}.hour_changes");
    let items = match value {
        None => return Ok(Vec::new()),
        Some(Toml::Array(items)) if items.len() <= 8 => items,
        _ => return Err(format!("{label} must list up to 8 [seconds, hour] pairs")),
    };
    let mut changes: Vec<(f64, u8)> = Vec::new();
    for change in items {
        let Toml::Array(pair) = change else {
            return Err(format!("{label} must list [seconds, hour] pairs"));
        };
        if pair.len() != 2 {
            return Err(format!("{label} must list [seconds, hour] pairs"));
        }
        let at = number(Some(&pair[0]), 1.0, seconds - 1.0, &format!("{label} time"), false)?;
        let hour = number(Some(&pair[1]), 0.0, 23.0, &format!("{label} hour"), true)? as u8;
        if changes.last().is_some_and(|(last, _)| at <= *last) {
            return Err(format!("{label} times must increase"));
        }
        changes.push((at, hour));
    }
    Ok(changes)
}

fn check_environment(value: Option<&Toml>) -> Res<BTreeMap<String, String>> {
    let err = |key: &str| format!("Invalid or reserved environment variable: {key}");
    let empty = Table::new();
    let env = match value {
        None => &empty,
        Some(Toml::Table(t)) => t,
        Some(_) => return Err("environment must be a table of string values".into()),
    };
    let mut names = BTreeSet::new();
    let mut out = BTreeMap::new();
    for (key, value) in env {
        let name = key.to_uppercase();
        let valid_key = key.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let Toml::String(text) = value else { return Err(err(key)) };
        if !valid_key
            || RESERVED_ENV.contains(&name.as_str())
            || names.contains(&name)
            || name.starts_with("BENCHMARK_")
            || text.contains('\0')
        {
            return Err(err(key));
        }
        names.insert(name);
        out.insert(key.clone(), text.clone());
    }
    Ok(out)
}

/// `name` as a track gives it: relative to that track, extension optional.
fn include_path(parent: &Path, name: Option<&Toml>) -> Res<PathBuf> {
    let Some(Toml::String(name)) = name.filter(|n| matches!(n, Toml::String(s) if !s.is_empty() && !s.contains('\\')))
    else {
        return Err("Paths in a track must be relative, with forward slashes".into());
    };
    let target = parent.parent().unwrap_or(Path::new("")).join(name).with_extension("toml");
    if !target.is_file() {
        return Err(format!("File not found: {}", target.display()));
    }
    std::fs::canonicalize(&target).map_err(|e| format!("{}: {e}", target.display()))
}

fn parse(path: &Path) -> Res<(Vec<u8>, Table)> {
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let text = std::str::from_utf8(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    let source: Table = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((raw, source))
}

fn read_track(path: &Path, override_: &Table, stack: &[PathBuf]) -> Res<Vec<ResolvedPass>> {
    let path = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if stack.contains(&path) {
        let chain: Vec<String> = stack.iter().chain([&path]).map(|p| stem(p)).collect();
        return Err(format!("Track includes itself: {}", chain.join(" -> ")));
    }
    let (raw, source) = parse(&path)?;
    let mut stack = stack.to_vec();
    stack.push(path.clone());
    if source.contains_key("include") {
        return read_composite(&path, &raw, &source, override_, &stack);
    }
    let wrapped = Toml::Table(source);
    let source = table(Some(&wrapped), &["route", "start_state", "passes", "environment", "path"], "track")?;
    let route = table(source.get("route"), &["motion", "start", "waypoints", "end", "step_ms"], "route")?;
    // A track made of tracks may fly every route it includes in one mode.
    let mut override_ = override_.clone();
    let motion_value = override_.remove("motion").or_else(|| route.get("motion").cloned());
    let mut motion = match motion_value {
        None => "camera".to_owned(),
        Some(Toml::String(s)) => s,
        Some(_) => String::new(),
    };
    // Older motion words are kept so older tracks load; the camera flies them.
    let legacy = ["actor", "position", "smooth"].contains(&motion.as_str());
    if legacy {
        motion = "camera".into();
    }
    let file_sha = hex(Sha256::digest(&raw));
    let (start, end, vias, route_length, flight_path, path_seconds);
    if let Some(p) = source.get("path") {
        if motion != "camera" || ["start", "waypoints", "end"].iter().any(|k| route.contains_key(*k)) {
            return Err("[path] needs motion = camera and no start, waypoints or end".into());
        }
        let p = table(Some(p), &["samples"], "path")?;
        let rows = match p.get("samples") {
            None => Vec::new(),
            Some(Toml::Array(rows)) => rows.clone(),
            Some(_) => vec![Toml::Boolean(false)],
        };
        let file_name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let samples = check_camera_samples(&rows, &format!("{file_name} [path]"))?;
        let (first, last) = (samples[0], samples[samples.len() - 1]);
        path_seconds = Some(last[0] - first[0]);
        start = [first[1], first[2], first[3]];
        end = [last[1], last[2], last[3]];
        vias = Vec::new();
        route_length = samples.windows(2).map(|w| dist(&w[0][1..4], &w[1][1..4])).sum::<f64>();
        flight_path = Some(samples);
    } else {
        start = point(route.get("start"), "route.start")?;
        end = point(route.get("end"), "route.end")?;
        let raw_vias = match route.get("waypoints") {
            None => Vec::new(),
            Some(Toml::Array(v)) if v.len() <= 14 => v.clone(),
            Some(_) => return Err("route.waypoints must contain up to 14 points".into()),
        };
        vias = raw_vias.iter().map(|v| point(Some(v), "route waypoint")).collect::<Res<Vec<_>>>()?;
        let points: Vec<[f64; 3]> = std::iter::once(start).chain(vias.iter().copied()).chain([end]).collect();
        let legs: Vec<f64> = points.windows(2).map(|w| dist(&w[0], &w[1])).collect();
        if legs.iter().any(|l| !(2.0 < *l && l.is_finite())) {
            return Err("Consecutive route points must be more than 2 m apart".into());
        }
        route_length = legs.iter().sum();
        flight_path = None;
        path_seconds = None;
    }
    if motion != "camera" {
        return Err("route.motion must be camera".into());
    }
    let step = match route.get("step_ms") {
        None => Toml::Integer(500),
        Some(Toml::Integer(0)) if legacy => Toml::Integer(500),
        Some(v) => v.clone(),
    };
    let step = number(Some(&step), 50.0, 1000.0, "route.step_ms", true)? as u32;

    let empty = Toml::Table(Table::new());
    let state = table(Some(source.get("start_state").unwrap_or(&empty)), &["position", "radius_m"], "start_state")?;
    let anchor = match state.get("position") {
        Some(p) => Some(point(Some(p), "start_state.position")?),
        None => None,
    };
    if state.contains_key("radius_m") && anchor.is_none() {
        return Err("start_state.radius_m requires start_state.position".into());
    }
    let radius = number(Some(state.get("radius_m").unwrap_or(&Toml::Integer(2))), 0.001, 10000.0, "start_state.radius_m", false)?;
    let environment = check_environment(source.get("environment"))?;

    let passes = match source.get("passes") {
        Some(Toml::Array(p)) if !p.is_empty() => p,
        _ => return Err("A track must contain at least one [[passes]] entry".into()),
    };
    let mut names = BTreeSet::new();
    let mut out = Vec::new();
    let track = stem(&path);
    for entry in passes {
        let mut entry = table(Some(entry), PASS_KEYS, "pass")?.clone();
        for (k, v) in &override_ {
            entry.insert(k.clone(), v.clone());
        }
        let name = match entry.get("name") {
            Some(Toml::String(n))
                if n.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                    && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                    && !names.contains(n) =>
            {
                n.clone()
            }
            _ => return Err("Pass names must be distinct lowercase identifiers".into()),
        };
        names.insert(name.clone());
        for key in ["hour", "hour_after_half"] {
            if entry.contains_key(key) {
                number(entry.get(key), 0.0, 23.0, key, true)?;
            }
        }
        let weather = |key: &str| -> Res<Option<String>> {
            match entry.get(key) {
                None => Ok(None),
                Some(Toml::String(w)) if WEATHER.contains(&w.as_str()) => Ok(Some(w.clone())),
                Some(_) => Err(format!("{key} must be one of {}", WEATHER.join(", "))),
            }
        };
        let (flight_weather, flight_weather_after_half) = (weather("weather")?, weather("weather_after_half")?);
        // A recorded path keeps its own duration unless the pass sets seconds
        // or speed_mps: the replay is then stretched to fit (same path).
        let own_duration = path_seconds.filter(|_| !entry.contains_key("seconds") && !entry.contains_key("speed_mps"));
        let (seconds, requested_speed) = if let Some(ps) = own_duration {
            let s = number(Some(&Toml::Integer(round_half_even(ps) as i64)), 8.0, 3600.0, "[path] duration", false)?;
            (s, None)
        } else if entry.contains_key("speed_mps") {
            if entry.contains_key("seconds") {
                return Err(format!("{name}: choose either seconds or speed_mps"));
            }
            if route_length <= 0.0 {
                return Err(format!("{name}: speed_mps needs a route or path that moves"));
            }
            let label = format!("{name}.speed_mps");
            let speed = number(entry.get("speed_mps"), route_length / 3600.0, route_length / 8.0, &label, false)?;
            (round_half_even(route_length / speed), Some(speed))
        } else {
            let s = number(Some(entry.get("seconds").unwrap_or(&Toml::Integer(300))), 8.0, 3600.0, "seconds", true)?;
            (s, None)
        };
        let hour_changes = hour_schedule(entry.get("hour_changes"), seconds, &name)?;
        if !hour_changes.is_empty() && entry.contains_key("hour_after_half") {
            return Err(format!("{name}: choose either hour_after_half or hour_changes"));
        }
        let camera_nudge_s = match entry.get("camera_nudge_s") {
            None => None,
            Some(v) => Some(number(Some(v), 5.0, 600.0, &format!("{name}.camera_nudge_s"), false)?),
        };
        let flight_fov = match entry.get("fov_deg") {
            None => None,
            // The range of a .flight route's `fov`.
            Some(v) => Some(number(Some(v), 10.0, 125.0, &format!("{name}.fov_deg"), false)?),
        };
        let trace = match entry.get("trace") {
            None => false,
            Some(Toml::Boolean(b)) => *b,
            Some(_) => return Err("trace must be a boolean".into()),
        };
        let mut densities = BTreeMap::new();
        for key in ["pedestrian_density", "vehicle_density"] {
            if entry.contains_key(key) {
                densities.insert(key.to_owned(), number(entry.get(key), 0.0, 1.0, key, false)?);
            }
        }
        let hour_of = |key: &str| match entry.get(key) {
            Some(Toml::Integer(h)) => Some(*h as u8),
            _ => None,
        };
        out.push(ResolvedPass {
            track: track.clone(),
            track_sha256: file_sha.clone(),
            part: track.clone(),
            part_sha256: file_sha.clone(),
            pass_name: name,
            port_environment: environment.clone(),
            densities,
            seconds: seconds as u32,
            requested_speed_mps: requested_speed,
            anchor,
            anchor_radius: radius,
            flight_start: start,
            flight_via: vias.clone(),
            flight_end: end,
            flight_motion: motion.clone(),
            flight_path: flight_path.clone(),
            flight_step_ms: step,
            flight_hour: hour_of("hour").unwrap_or(22),
            flight_hour_after_half: hour_of("hour_after_half"),
            flight_weather,
            flight_weather_after_half,
            flight_hour_changes: hour_changes,
            camera_nudge_s,
            flight_trace: trace,
            flight_fov,
        });
    }
    Ok(out)
}

fn read_composite(path: &Path, raw: &[u8], source: &Table, override_: &Table, stack: &[PathBuf]) -> Res<Vec<ResolvedPass>> {
    let wrapped = Toml::Table(source.clone());
    let source = table(Some(&wrapped), &["include", "override", "environment"], "track")?;
    let empty = Toml::Table(Table::new());
    let own = table(Some(source.get("override").unwrap_or(&empty)), OVERRIDE_KEYS, "override")?;
    // The outermost track has the last word on what it imposes.
    let mut merged = own.clone();
    for (k, v) in override_ {
        merged.insert(k.clone(), v.clone());
    }
    let environment = check_environment(source.get("environment"))?;
    let includes = match source.get("include") {
        Some(Toml::Array(i)) if !i.is_empty() => i,
        _ => return Err("include must be a list of [[include]] tables".into()),
    };
    let mut settings: Vec<ResolvedPass> = Vec::new();
    for entry in includes {
        let entry = table(Some(entry), &["track", "passes"], "include")?;
        let child = include_path(path, entry.get("track"))?;
        let mut found = read_track(&child, &merged, stack)?;
        if let Some(wanted) = entry.get("passes") {
            let child_name = stem(&child);
            let wanted: Vec<String> = match wanted {
                Toml::Array(w) if !w.is_empty() => w
                    .iter()
                    .map(|n| match n {
                        Toml::String(s) => Ok(s.clone()),
                        _ => Err(format!("{child_name} has no pass {n:?}")),
                    })
                    .collect::<Res<_>>()?,
                _ => return Err(format!("include.passes of {child_name} must be a non-empty list")),
            };
            let known: BTreeSet<&str> = found.iter().map(|s| s.pass_name.as_str()).collect();
            let unknown: BTreeSet<&str> = wanted.iter().map(String::as_str).filter(|w| !known.contains(w)).collect();
            if !unknown.is_empty() {
                return Err(format!("{child_name} has no pass {}", unknown.into_iter().collect::<Vec<_>>().join(", ")));
            }
            found.retain(|s| wanted.contains(&s.pass_name));
        }
        for item in &mut found {
            for (k, v) in &environment {
                item.port_environment.insert(k.clone(), v.clone());
            }
        }
        settings.extend(found);
    }
    let mut seen = BTreeSet::new();
    for item in &settings {
        if !seen.insert((item.part.clone(), item.pass_name.clone())) {
            return Err(format!("Pass {}/{} is included twice", item.part, item.pass_name));
        }
    }
    // One fingerprint for the whole tree: this file and every track it pulls in.
    let mut tree = Sha256::new();
    tree.update(raw);
    for item in &settings {
        tree.update(format!("\n{}:{}", item.part, item.part_sha256).as_bytes());
    }
    let (track, sha) = (stem(path), hex(tree.finalize()));
    for item in &mut settings {
        item.track.clone_from(&track);
        item.track_sha256.clone_from(&sha);
    }
    Ok(settings)
}

impl ResolvedPass {
    /// The pass as JSON, with `track_config.py`'s field names.
    pub fn to_json(&self) -> Value {
        json!({
            "track": self.track,
            "track_sha256": self.track_sha256,
            "part": self.part,
            "part_sha256": self.part_sha256,
            "pass_name": self.pass_name,
            "port_environment": self.port_environment,
            "densities": self.densities,
            "seconds": self.seconds,
            "requested_speed_mps": self.requested_speed_mps,
            "anchor": self.anchor,
            "anchor_radius": self.anchor_radius,
            "flight_start": self.flight_start,
            "flight_via": self.flight_via,
            "flight_end": self.flight_end,
            "flight_motion": self.flight_motion,
            "flight_path": self.flight_path,
            "flight_step_ms": self.flight_step_ms,
            "flight_hour": self.flight_hour,
            "flight_hour_after_half": self.flight_hour_after_half,
            "flight_weather": self.flight_weather,
            "flight_weather_after_half": self.flight_weather_after_half,
            "flight_hour_changes": self.flight_hour_changes,
            "camera_nudge_s": self.camera_nudge_s,
            "flight_trace": self.flight_trace,
            "flight_fov": self.flight_fov,
        })
    }
}

impl ResolvedTrack {
    /// `VIrage-App resolve-track --json` output (schema version
    /// [`RESOLVED_TRACK_SCHEMA`]).
    pub fn to_json(&self) -> Value {
        json!({
            "schema": "virage.resolved_track",
            "schema_version": RESOLVED_TRACK_SCHEMA,
            "track": self.name,
            "track_sha256": self.sha256,
            "passes": self.passes.iter().map(ResolvedPass::to_json).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_tracks() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tracks")
    }

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("virage-track-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn every_shipped_track_resolves() {
        for entry in std::fs::read_dir(repo_tracks()).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "toml") {
                let t = resolve_track(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                assert!(!t.passes.is_empty());
                assert_eq!(t.sha256.len(), 64);
            }
        }
    }

    #[test]
    fn reference_track_has_six_parts_and_the_camera_nudge() {
        let t = resolve_track(&repo_tracks().join("virage-reference.toml")).unwrap();
        let parts: BTreeSet<&str> = t.passes.iter().map(|p| p.part.as_str()).collect();
        assert_eq!(parts.len(), 6);
        assert!(t.passes.iter().all(|p| p.camera_nudge_s == Some(25.0) && p.flight_motion == "camera"));
        assert!(t.passes.iter().all(|p| p.track == "virage-reference" && p.track_sha256 == t.sha256));
    }

    #[test]
    fn plain_track_hash_is_the_file_hash_and_speed_rounds_half_to_even() {
        let d = tmp("plain");
        // 50 m at 4 m/s = 12.5 s: Python's round gives 12.
        let text = "[route]\nstart = [0, 0, 1]\nend = [50, 0, 1]\n[[passes]]\nname = \"a\"\nspeed_mps = 4\n";
        let p = write(&d, "t.toml", text);
        let t = resolve_track(&p).unwrap();
        assert_eq!(t.sha256, hex(Sha256::digest(text.as_bytes())));
        assert_eq!(t.passes[0].seconds, 12);
        assert_eq!(t.passes[0].flight_hour, 22);
    }

    #[test]
    fn speed_on_a_stationary_path_is_refused() {
        let d = tmp("still");
        let text = "[route]\nmotion = \"camera\"\n[[passes]]\nname = \"a\"\nspeed_mps = 0\n[path]\nsamples = [[0, 1, 2, 3, 0, 0], [5, 1, 2, 3, 0, 90]]\n";
        let e = resolve_track(&write(&d, "t.toml", text)).unwrap_err();
        assert!(e.contains("moves"), "{e}");
    }

    #[test]
    fn composite_hash_override_and_environment() {
        let d = tmp("composite");
        let leaf = "[route]\nstart = [0, 0, 1]\nend = [50, 0, 1]\n[environment]\nA = \"leaf\"\n[[passes]]\nname = \"a\"\nseconds = 30\n[[passes]]\nname = \"b\"\nseconds = 30\ncamera_nudge_s = 10\n";
        write(&d, "zones/leaf.toml", leaf);
        let top = "[override]\ncamera_nudge_s = 25\n[environment]\nA = \"top\"\n[[include]]\ntrack = \"zones/leaf\"\npasses = [\"b\"]\n";
        let t = resolve_track(&write(&d, "top.toml", top)).unwrap();
        assert_eq!(t.passes.len(), 1);
        let p = &t.passes[0];
        assert_eq!((p.part.as_str(), p.pass_name.as_str(), p.camera_nudge_s), ("leaf", "b", Some(25.0)));
        assert_eq!(p.port_environment["A"], "top");
        let mut tree = Sha256::new();
        tree.update(top.as_bytes());
        tree.update(format!("\nleaf:{}", hex(Sha256::digest(leaf.as_bytes()))).as_bytes());
        assert_eq!(t.sha256, hex(tree.finalize()));
    }

    #[test]
    fn a_pass_or_the_outer_track_sets_the_field_of_view() {
        let d = tmp("fov");
        let leaf = "[route]\nstart = [0, 0, 1]\nend = [50, 0, 1]\n[[passes]]\nname = \"a\"\n[[passes]]\nname = \"b\"\nfov_deg = 15\n";
        let fov = |t: &ResolvedTrack| t.passes.iter().map(|p| p.flight_fov).collect::<Vec<_>>();
        assert_eq!(fov(&resolve_track(&write(&d, "leaf.toml", leaf)).unwrap()), [None, Some(15.0)]);
        let top = "[override]\nfov_deg = 20.5\n[[include]]\ntrack = \"leaf\"\n";
        assert_eq!(fov(&resolve_track(&write(&d, "top.toml", top)).unwrap()), [Some(20.5), Some(20.5)]);
    }

    #[test]
    fn mistakes_are_named() {
        let d = tmp("errors");
        let cases = [
            ("[route]\nstart = [0, 0, 0]\nend = [50, 0, 1]\n[[passes]]\nname = \"a\"\n", "route.start"),
            ("[route]\nstart = [0, 0, 1]\nend = [1, 0, 1]\n[[passes]]\nname = \"a\"\n", "more than 2 m"),
            ("[route]\nstart = [0, 0, 1]\nend = [50, 0, 1]\n[[passes]]\nname = \"A\"\n", "Pass names"),
            ("[route]\nstart = [0, 0, 1]\nend = [50, 0, 1]\n[[passes]]\nname = \"a\"\nseconds = 8.5\n", "seconds"),
            ("[route]\nstart = [0, 0, 1]\nend = [50, 0, 1]\n[[passes]]\nname = \"a\"\nhour = true\n", "hour"),
            ("[route]\nstart = [0, 0, 1]\nend = [50, 0, 1]\n[[passes]]\nname = \"a\"\nseconds = 30\nhour_changes = [[20, 1], [10, 2]]\n", "increase"),
            ("[route]\nstart = [0, 0, 1]\nend = [50, 0, 1]\n[[passes]]\nname = \"a\"\nfov_deg = 9.9\n", "a.fov_deg must be in [10, 125]"),
            ("[route]\nstart = [0, 0, 1]\nend = [50, 0, 1]\n[environment]\nBENCHMARK_X = \"1\"\n[[passes]]\nname = \"a\"\n", "reserved"),
            ("[[include]]\ntrack = \"self\"\n", "includes itself"),
        ];
        for (i, (text, needle)) in cases.iter().enumerate() {
            let name = if needle.contains("itself") { "self.toml".to_owned() } else { format!("e{i}.toml") };
            let err = resolve_track(&write(&d, &name, text)).unwrap_err();
            assert!(err.contains(needle), "case {i}: {err}");
        }
    }
}
