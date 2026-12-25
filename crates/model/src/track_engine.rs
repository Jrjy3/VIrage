// SPDX-License-Identifier: GPL-3.0-or-later
//! A resolved VIrage track pass as the in-game engine flies it (#70).
//!
//! The engine flies `.flight` routes. A track pass becomes the equivalent
//! route text: the same points (start, via, end) with VIrage's eye height,
//! pitch and field of view, the pass length in seconds at the speed that
//! fills it, its starting hour and weather, plus the mid-pass changes as an
//! environment schedule. Reports, the series folder and the verifier then
//! work as for any route: the folder keeps the generated `.flight`.
//!
//! What the engine cannot do yet is refused here with a clear message, never
//! dropped silently.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::route::FlightRoute;
use crate::scenario::{EnvKeyframe, VIRAGE_CAMERA_PITCH_RAD, VIRAGE_EYE_Z_OFFSET_M, WeatherTarget};
use crate::track::ResolvedPass;

/// VIrage's camera field of view (degrees) for a track pass that sets no `fov_deg`.
pub const VIRAGE_FOV_DEG: f32 = 50.0;
/// Seconds the camera holds the first frame before the measurement, as the
/// shipped routes do (lets the title stream the start).
pub const TRACK_WARMUP_S: f64 = 5.0;
/// How far ahead the camera looks along the route (metres). VIrage aims
/// along the flight direction over ±0.6 s; this keeps the same heading on
/// straight legs.
pub const TRACK_LOOK_AHEAD_M: f32 = 20.0;

/// One track pass ready for the engine.
#[derive(Clone, Debug, PartialEq)]
pub struct EnginePass {
    /// The route file name the series folder keeps (`<part>-<pass>.flight`).
    pub file_name: String,
    /// The generated `.flight` text.
    pub flight: String,
    /// Hour and weather changes during the measured pass.
    pub env_changes: Vec<EnvKeyframe>,
    /// Settings of the pass the engine applies differently, for the reports.
    pub notes: Vec<String>,
}

/// `[A-Za-z0-9_-]` only, other characters as `_`.
fn word(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

impl ResolvedPass {
    /// The route text and environment schedule of this pass.
    pub fn to_engine_pass(&self) -> Result<EnginePass, String> {
        let shown = format!("{}/{}", self.part, self.pass_name);
        if !self.densities.is_empty() {
            let keys: Vec<&str> = self.densities.keys().map(String::as_str).collect();
            return Err(format!(
                "{shown}: {} cannot be applied by the in-game engine yet; remove it from the track",
                keys.join(" and ")
            ));
        }
        if !self.port_environment.is_empty() {
            return Err(format!(
                "{shown}: [environment] variables are set by the runner before the game starts, not by the in-game engine"
            ));
        }
        if self.anchor.is_some() {
            return Err(format!("{shown}: a player anchor cannot be used by the in-game engine yet"));
        }
        let mut notes = Vec::new();
        if let Some(n) = self.camera_nudge_s {
            notes.push(format!(
                "{shown}: camera_nudge_s {n} not used: the engine drives the camera itself every frame"
            ));
        }

        let mut flight = String::new();
        // A route name is at most 64 characters.
        let name: String = format!("{}-{}", word(&self.part), word(&self.pass_name)).chars().take(64).collect();
        let _ = writeln!(flight, "# Generated from VIrage track {} ({}), pass {}.", self.track, self.track_sha256, shown);
        let _ = writeln!(flight, "name {name}");
        // track.rs normalises `actor` to `camera`: every track pass flies the camera.
        let _ = writeln!(flight, "mode camera");
        let _ = writeln!(flight, "warmup_s {TRACK_WARMUP_S:.1}");
        let _ = writeln!(flight, "duration_s {}.0", self.seconds);
        let _ = writeln!(flight, "speed_kmh auto");
        match self.flight_fov {
            Some(fov) => drop(writeln!(flight, "fov {fov}")),
            None => drop(writeln!(flight, "fov {VIRAGE_FOV_DEG:.1}")),
        }
        let _ = writeln!(flight, "pitch_deg {:.4}", VIRAGE_CAMERA_PITCH_RAD.to_degrees());
        let _ = writeln!(flight, "look_ahead_m {TRACK_LOOK_AHEAD_M:.1}");
        let _ = writeln!(flight, "time_of_day {:02}:00", self.flight_hour);
        if let Some(w) = &self.flight_weather {
            let _ = writeln!(flight, "weather {w}");
        }
        // The title's depth of field blurs the screen as its focus moves; the
        // shipped routes switch it off, so do track passes.
        let _ = writeln!(flight, "disable_dof true");
        if let Some(path) = &self.flight_path {
            // Replayed as recorded (no eye offset), its time stretched to
            // the pass's seconds as VIrage does.
            let (t0, t1) = (path[0][0], path[path.len() - 1][0]);
            let scale = f64::from(self.seconds) / (t1 - t0);
            for (i, r) in path.iter().enumerate() {
                let t = if i + 1 == path.len() { f64::from(self.seconds) } else { (r[0] - t0) * scale };
                let _ = writeln!(flight, "cam {t:.6} {:.3} {:.3} {:.3} {:.3} {:.3}", r[1], r[2], r[3], r[4], r[5]);
            }
        } else {
            let points = std::iter::once(&self.flight_start).chain(&self.flight_via).chain(std::iter::once(&self.flight_end));
            for p in points {
                let _ = writeln!(flight, "wp {:.3} {:.3} {:.3}", p[0], p[1], p[2] + f64::from(VIRAGE_EYE_Z_OFFSET_M));
            }
        }
        // The engine checks the text it will fly.
        FlightRoute::parse(&flight).map_err(|e| format!("{shown}: generated route: {e}"))?;

        // Mid-pass changes, merged by time.
        let mut at: BTreeMap<u64, EnvKeyframe> = BTreeMap::new();
        let mut put = |t_s: f64, hour: Option<u8>, weather: Option<&String>| {
            let key = (t_s * 1000.0).round() as u64;
            let kf = at.entry(key).or_insert(EnvKeyframe { at_s: t_s, time: None, weather: None });
            if let Some(h) = hour {
                kf.time = Some((h, 0));
            }
            if let Some(w) = weather {
                kf.weather = Some(WeatherTarget::Name(w.clone()));
            }
        };
        let half = f64::from(self.seconds) / 2.0;
        if let Some(h) = self.flight_hour_after_half
            && h != self.flight_hour
        {
            put(half, Some(h), None);
        }
        if let Some(w) = &self.flight_weather_after_half
            && Some(w) != self.flight_weather.as_ref()
        {
            put(half, None, Some(w));
        }
        for &(t, h) in &self.flight_hour_changes {
            put(t, Some(h), None);
        }
        Ok(EnginePass {
            file_name: format!("{name}.flight"),
            flight,
            env_changes: at.into_values().collect(),
            notes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::{EnvSchedule, EnvState};
    use crate::track::resolve_track;
    use std::path::PathBuf;

    fn tracks() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tracks")
    }

    #[test]
    fn a_waypoint_zone_becomes_a_route_with_its_half_change() {
        let t = resolve_track(&tracks().join("zones/abismo-key-road.toml")).unwrap();
        let p = t.passes[0].to_engine_pass().unwrap();
        let r = FlightRoute::parse(&p.flight).unwrap();
        assert_eq!(r.duration_s, 60.0);
        assert_eq!(r.time_of_day, Some((12, 0)));
        assert_eq!(r.weather.as_deref(), Some("sunny"));
        assert_eq!(r.waypoints.len(), 2);
        // Eye height above the track's points.
        assert!((r.waypoints[0].z - (17.42 + 0.6)).abs() < 1e-3);
        assert_eq!(p.env_changes.len(), 1);
        assert_eq!(p.env_changes[0].at_s, 30.0);
        assert_eq!(p.env_changes[0].time, Some((22, 0)));
        assert!(EnvSchedule::new(EnvState::default(), p.env_changes.clone(), r.duration_s).is_ok());
        assert_eq!(p.file_name, "abismo-key-road-day-night.flight");
        assert!(r.disable_dof, "depth of field off, as on the shipped routes");
    }

    #[test]
    fn a_pass_flies_with_its_own_field_of_view() {
        let mut pass = resolve_track(&tracks().join("zones/abismo-key-road.toml")).unwrap().passes.remove(0);
        let plain = pass.to_engine_pass().unwrap().flight;
        assert!(plain.contains("\nfov 50.0\n"), "the text of a pass without fov_deg stays as it was");
        // The ends of the range too: the route parser takes what the track may ask for.
        for fov in [10.0, 20.5, 125.0] {
            pass.flight_fov = Some(fov);
            let flight = pass.to_engine_pass().unwrap().flight;
            assert_eq!(FlightRoute::parse(&flight).unwrap().fov_deg, Some(fov as f32));
        }
    }

    #[test]
    fn hour_changes_become_ordered_keyframes() {
        let mut pass = resolve_track(&tracks().join("zones/abismo-key-road.toml")).unwrap().passes.remove(0);
        pass.flight_hour_after_half = None;
        pass.seconds = 120;
        pass.flight_hour_changes = vec![(30.0, 22), (60.0, 12), (90.0, 22)];
        pass.flight_weather_after_half = Some("fog".into());
        let p = pass.to_engine_pass().unwrap();
        let times: Vec<f64> = p.env_changes.iter().map(|k| k.at_s).collect();
        assert_eq!(times, vec![30.0, 60.0, 90.0]);
        // The weather change at half time merges with the 60 s hour change.
        assert_eq!(p.env_changes[1].time, Some((12, 0)));
        assert_eq!(p.env_changes[1].weather, Some(WeatherTarget::Name("fog".into())));
        assert!(EnvSchedule::new(EnvState::default(), p.env_changes, 120.0).is_ok());
    }

    #[test]
    fn what_the_engine_cannot_do_is_refused() {
        let base = resolve_track(&tracks().join("zones/abismo-key-road.toml")).unwrap().passes.remove(0);
        let mut d = base.clone();
        d.densities.insert("pedestrian_density".into(), 0.5);
        assert!(d.to_engine_pass().unwrap_err().contains("pedestrian_density"));
        let mut e = base.clone();
        e.port_environment.insert("VICTORY_X".into(), "1".into());
        assert!(e.to_engine_pass().is_err());
    }

    #[test]
    fn a_recorded_path_becomes_cam_samples_over_the_pass() {
        let pass = resolve_track(&tracks().join("zones/jason-house.toml")).unwrap().passes.remove(0);
        let p = pass.to_engine_pass().unwrap();
        let r = FlightRoute::parse(&p.flight).unwrap();
        let path = pass.flight_path.as_ref().unwrap();
        assert_eq!(r.camera_path.len(), path.len());
        assert_eq!(r.camera_path[0][0], 0.0);
        assert!((r.camera_path.last().unwrap()[0] - r.duration_s).abs() < 1e-9);
        assert!((r.camera_path[0][1] - path[0][1]).abs() < 1e-3, "no eye offset on recorded paths");
        assert!(r.waypoints.len() >= 2);
        assert_eq!(p.env_changes.len(), 1);
    }

    #[test]
    fn the_reference_track_flies_every_pass() {
        let t = resolve_track(&tracks().join("virage-reference.toml")).unwrap();
        let ok: Vec<&str> = t
            .passes
            .iter()
            .filter(|p| p.to_engine_pass().is_ok())
            .map(|p| p.part.as_str())
            .collect();
        assert_eq!(ok.len(), t.passes.len(), "every pass of the reference flies: {ok:?}");
        let first = t.passes[0].to_engine_pass().unwrap();
        assert_eq!(first.notes.len(), 1, "camera_nudge_s is reported");
    }
}
