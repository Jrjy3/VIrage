// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline verification of VIrage (and legacy BenchFlight) results (`VIrage-App verify`).
//!
//! What it proves: the JSON metrics (statistics, both low definitions,
//! stutter, hitches, top spikes, cold-cache flag, route time, flown
//! distance) are exactly what the CSV rows give, the memory peaks are the
//! maxima of the recorded telemetry, the CSV is a complete, monotonic
//! recording of the declared route, the route members are those of the
//! route file, the run covered the whole route, the player came back, the
//! INI rules on streaming waits held, the constant members are those of the
//! BenchFlight version that wrote the document, no string holds an absolute
//! path, and no hashed member was edited afterwards without recomputing the
//! hashes. Every run document names its CSV (`csv_sha256`): without the
//! CSV a run does not pass.
//!
//! Not provable from the files: warm-up frames (not in the CSV; their spike
//! count is taken from the JSON) and the telemetry samples themselves.
//!
//! What it cannot prove on its own: that nobody re-ran the computation on
//! fabricated frame times. All hashes are public and recomputable (no secret
//! keys - this is open source); trust comes from comparing `mod_sha256` with
//! the official GitHub release hashes and from trusted testers.

use serde_json::Value;

use serde_json::json;

use crate::analysis;
use crate::background;
use crate::folder;
use crate::framegen::FrameGenCheck;
use crate::report::{self, CSV_HEADER, FrameSample, RouteInfo, canonical_report, sha256_hex, validate_run};
use crate::route::{ArcSpline, FlightRoute, SHIPPED_ROUTES};
use crate::series;
use crate::settings::{PrewarmRef, RunFacts, SettingsRecord};
use crate::stats;

/// Default tolerance for `restore_error_m` (same as Legend's player flight).
pub const RESTORE_TOLERANCE_M: f64 = 0.1;
/// Recorded camera positions must lie this close to the route spline.
const ROUTE_TOLERANCE_M: f32 = 0.25;

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: &'static str,
    /// `None` = informational only.
    pub ok: Option<bool>,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Verification {
    pub checks: Vec<Check>,
}

impl Verification {
    pub fn add(&mut self, name: &'static str, ok: bool, detail: impl Into<String>) {
        self.checks.push(Check {
            name,
            ok: Some(ok),
            detail: detail.into(),
        });
    }

    pub fn info(&mut self, name: &'static str, detail: impl Into<String>) {
        self.checks.push(Check {
            name,
            ok: None,
            detail: detail.into(),
        });
    }

    pub fn passed(&self) -> bool {
        self.checks.iter().all(|c| c.ok != Some(false))
    }

    pub fn failures(&self) -> Vec<&Check> {
        self.checks.iter().filter(|c| c.ok == Some(false)).collect()
    }

    pub fn to_text(&self) -> String {
        let mut t = String::new();
        for c in &self.checks {
            let tag = match c.ok {
                Some(true) => "PASS",
                Some(false) => "FAIL",
                None => "INFO",
            };
            t += &format!("[{tag}] {:<20} {}\n", c.name, c.detail);
        }
        t += if self.passed() {
            "RESULT: PASS\n"
        } else {
            "RESULT: FAIL\n"
        };
        t
    }
}

/// Inputs of one run check. A missing route file or release hash list is
/// reported, not fatal; a missing CSV fails the run (every document names
/// its CSV by hash).
#[derive(Clone, Debug, Default)]
pub struct RunInputs<'a> {
    pub json: &'a str,
    pub csv: Option<&'a [u8]>,
    pub route: Option<&'a [u8]>,
    /// Official `VIrage.asi` hashes (e.g. from the GitHub release).
    pub official_mod_sha256: &'a [String],
    pub restore_tolerance_m: Option<f64>,
    /// Optional folder holding post-run verification snapshots named in `snapshots.items`.
    pub snapshot_dir: Option<&'a std::path::Path>,
}

/// The `# key: value` lines before the column header of a `run_NN.csv`.
pub fn parse_csv_meta(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map_while(|l| l.strip_prefix("# "))
        .map(|l| match l.split_once(": ") {
            Some((k, v)) => (k.to_owned(), v.to_owned()),
            None => (l.to_owned(), String::new()),
        })
        .collect()
}

/// Parses a `run_NN.csv` strictly (meta lines, header, column count,
/// numbers).
pub fn parse_csv(text: &str) -> Result<Vec<FrameSample>, String> {
    let mut lines = text.lines().skip_while(|l| l.starts_with('#'));
    if lines.next() != Some(CSV_HEADER) {
        return Err("unexpected CSV header".into());
    }
    let mut out = Vec::new();
    for (i, line) in lines.enumerate() {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() != 9 {
            return Err(format!("row {i}: expected 9 columns"));
        }
        let num = |k: usize| {
            f[k].parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or(format!("row {i}: bad number"))
        };
        if f[0].parse::<usize>().ok() != Some(i) {
            return Err(format!("row {i}: frame_idx not consecutive"));
        }
        // inst_fps: a number here; that it is 1000 / dt_ms as the writer
        // prints it is a check of its own (`csv_inst_fps`).
        num(3)?;
        let sys_pause = f[7]
            .parse::<u8>()
            .map_err(|_| format!("row {i}: bad sys_pause"))?;
        let live = match f[8] {
            "1" => true,
            "0" => false,
            _ => return Err(format!("row {i}: bad live flag")),
        };
        out.push(FrameSample {
            elapsed_ms: num(1)?,
            dt_ms: num(2)?,
            pos: crate::math::Vec3::new(num(4)? as f32, num(5)? as f32, num(6)? as f32),
            sys_pause,
            live,
        });
    }
    Ok(out)
}

/// Structural equality with numbers compared to 1e-9 (relative).
pub(crate) fn json_close(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap_or(f64::NAN), y.as_f64().unwrap_or(f64::NAN));
            (x - y).abs() <= 1e-9 * x.abs().max(1.0)
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| json_close(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| json_close(v, w)))
        }
        _ => a == b,
    }
}

/// Frame-statistics members of a run document and their decimals (`0` = a
/// count). All of them are null when the run has no measured frame.
const STAT_MEMBERS: [(&str, i32); 20] = [
    ("duration_s", 4),
    ("avg_fps", 3),
    ("native_engine_fps", 3),
    ("avg_ms", 4),
    ("best_ms", 4),
    ("p50_ms", 4),
    ("p95_ms", 4),
    ("p99_ms", 4),
    ("p99_9_ms", 4),
    ("worst_ms", 4),
    ("low_1pct_avg_fps", 3),
    ("low_0_1pct_avg_fps", 3),
    ("p99_fps", 3),
    ("p99_9_fps", 3),
    ("delta_p95_ms", 4),
    ("stutter_pct", 4),
    ("stutter_frames", 0),
    ("hitches_50ms", 0),
    ("hitches_100ms", 0),
    ("hitches_250ms", 0),
];

fn stat_value(s: &stats::FrameStats, key: &str) -> f64 {
    match key {
        "duration_s" => s.duration_s,
        "avg_fps" | "native_engine_fps" => s.avg_fps,
        "avg_ms" => s.avg_ms,
        "best_ms" => s.best_ms,
        "p50_ms" => s.p50_ms,
        "p95_ms" => s.p95_ms,
        "p99_ms" => s.p99_ms,
        "p99_9_ms" => s.p99_9_ms,
        "worst_ms" => s.worst_ms,
        "low_1pct_avg_fps" => s.low_1pct_avg_fps,
        "low_0_1pct_avg_fps" => s.low_0_1pct_avg_fps,
        "p99_fps" => s.p99_fps,
        "p99_9_fps" => s.p99_9_fps,
        "delta_p95_ms" => s.delta_p95_ms,
        "stutter_pct" => s.stutter_pct,
        "stutter_frames" => s.stutter_frames as f64,
        "hitches_50ms" => s.hitches_50ms as f64,
        "hitches_100ms" => s.hitches_100ms as f64,
        "hitches_250ms" => s.hitches_250ms as f64,
        _ => f64::NAN,
    }
}

fn metric_eq(doc: &Value, key: &str, digits: i32, recomputed: f64) -> bool {
    let f = 10f64.powi(digits);
    let want = (recomputed * f).round() / f;
    doc.get(key)
        .and_then(Value::as_f64)
        .is_some_and(|v| (v - want).abs() <= 1e-9 * want.abs().max(1.0))
}

/// No string of the document may hold an absolute path (the writer keeps
/// only the last part of each before hashing, so one here was added or
/// edited later); a profile path, which names an account, is named as such.
fn privacy_check(v: &mut Verification, doc: &Value) {
    let profile = crate::privacy::profile_paths_in(doc);
    let absolute = crate::privacy::absolute_paths_in(doc);
    if !profile.is_empty() {
        v.add("privacy", false, format!("profile path with an account name at {}", profile.join(", ")));
    } else if !absolute.is_empty() {
        v.add("privacy", false, format!("absolute path at {}", absolute.join(", ")));
    } else {
        v.add("privacy", true, "no absolute path in any string");
    }
}

pub fn verify_run(inp: &RunInputs<'_>) -> Verification {
    let mut v = Verification::default();
    let doc: Value = match serde_json::from_str(inp.json) {
        Ok(d) => d,
        Err(e) => {
            v.add("json", false, format!("not JSON: {e}"));
            return v;
        }
    };
    let schema = doc.get("schema").and_then(Value::as_str).unwrap_or("?");
    match validate_run(&doc) {
        Ok(()) => v.add(
            "schema",
            true,
            if schema == report::LEGACY_RUN_SCHEMA {
                format!("{schema} v{} (legacy schema)", report::SCHEMA_VERSION)
            } else {
                format!("{schema} v{}", report::SCHEMA_VERSION)
            },
        ),
        Err(e) => v.add("schema", false, e.join("; ")),
    }
    privacy_check(&mut v, &doc);
    let stored = doc
        .pointer("/integrity/report_sha256")
        .and_then(Value::as_str)
        .unwrap_or("");
    let recomputed = sha256_hex(canonical_report(&doc).as_bytes());
    v.add(
        "report_sha256",
        stored == recomputed,
        if stored == recomputed {
            "matches the hashed members".to_owned()
        } else {
            format!("stored {stored}, recomputed {recomputed}")
        },
    );
    let int = |k: &str| {
        doc.pointer(&format!("/integrity/{k}"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };

    // ---- mod binary ----
    let mod_hash = int("mod_sha256");
    if inp.official_mod_sha256.is_empty() {
        v.info(
            "mod_sha256",
            format!("{mod_hash} (compare with the official release hashes)"),
        );
    } else {
        let ok = inp
            .official_mod_sha256
            .iter()
            .any(|h| h.eq_ignore_ascii_case(&mod_hash));
        v.add(
            "mod_sha256",
            ok,
            if ok {
                "official release build"
            } else {
                "not an official release build"
            },
        );
    }
    v.info("port_binary_sha256", int("port_binary_sha256"));

    // ---- route file ----
    let route_hash = int("route_sha256");
    if doc.pointer("/route/sha256").and_then(Value::as_str) != Some(route_hash.as_str()) {
        v.add(
            "route_sha256",
            false,
            "route.sha256 differs from integrity.route_sha256",
        );
    }
    let shipped = SHIPPED_ROUTES
        .iter()
        .find(|(_, t)| sha256_hex(t.as_bytes()) == route_hash);
    v.info(
        "route_official",
        shipped.map_or(
            "custom route (not shipped with this VIrage version)".to_owned(),
            |(n, _)| format!("shipped route {n}"),
        ),
    );
    let route_text = inp
        .route
        .map(<[u8]>::to_vec)
        .or_else(|| shipped.map(|(_, t)| t.as_bytes().to_vec()));
    let route = match &route_text {
        Some(bytes) => {
            let h = sha256_hex(bytes);
            v.add(
                "route_sha256",
                h == route_hash,
                if h == route_hash {
                    "route file matches".into()
                } else {
                    format!("route file hash {h}")
                },
            );
            std::str::from_utf8(bytes)
                .ok()
                .and_then(|t| FlightRoute::parse(t).ok())
        }
        None => {
            v.info(
                "route_sha256",
                "route file not available: path check skipped",
            );
            None
        }
    };

    if let Some(r) = &route {
        if r.static_camera {
            check_route_members(&mut v, &doc, r, 0.0);
        } else if let Ok(sp) = ArcSpline::build(&r.waypoints) {
            check_route_members(&mut v, &doc, r, sp.total_len());
        }
    }

    check_settings(&mut v, &doc);
    check_constants(&mut v, &doc);
    let rt = &doc["route"];
    let flown = report::flown_m(
        rt["speed_kmh"].as_f64().unwrap_or(f64::NAN),
        doc["route_time_s"].as_f64().unwrap_or(f64::NAN),
        rt["duration_s"].as_f64().unwrap_or(f64::NAN),
        rt["length_m"].as_f64().unwrap_or(f64::NAN),
    );
    v.add(
        "flown_m",
        json_close(&doc["flown_m"], &json!(flown)),
        format!("{} m stored, {flown} m from speed, route time and length", doc["flown_m"]),
    );

    // ---- CSV ----
    let frames_claimed = doc.get("frames").and_then(Value::as_u64).unwrap_or(0);
    let Some(csv) = inp.csv else {
        v.add("csv", false, "run_NN.csv missing: the document names it by csv_sha256, and nothing it claims can be recomputed without it");
        return v;
    };
    let h = sha256_hex(csv);
    v.add(
        "csv_sha256",
        h == int("csv_sha256"),
        if h == int("csv_sha256") {
            "csv bytes match".into()
        } else {
            format!("csv hash {h}")
        },
    );
    let frames = match std::str::from_utf8(csv)
        .map_err(|e| e.to_string())
        .and_then(parse_csv)
    {
        Ok(f) => f,
        Err(e) => {
            v.add("csv_format", false, e);
            return v;
        }
    };
    v.add(
        "frame_count",
        frames.len() as u64 == frames_claimed,
        format!("{} rows, json frames {frames_claimed}", frames.len()),
    );
    // The CSV header lines say the same as the hashed JSON members.
    let text = std::str::from_utf8(csv).unwrap_or_default();
    let (want, got) = (report::csv_meta(&doc), parse_csv_meta(text));
    v.add(
        "csv_meta",
        want == got,
        if want == got {
            format!("{} header lines match the JSON", got.len())
        } else {
            let diff: Vec<String> = want
                .iter()
                .filter(|w| !got.contains(w))
                .map(|(k, val)| format!("{k}: json says '{val}', csv says '{}'", got.iter().find(|(g, _)| g == k).map_or("(missing)", |(_, x)| x.as_str())))
                .collect();
            if diff.is_empty() { "extra header lines in the CSV".to_owned() } else { diff.join("; ") }
        },
    );
    let wrong_fps: Vec<usize> = text
        .lines()
        .skip_while(|l| l.starts_with('#'))
        .skip(1)
        .enumerate()
        .filter(|(i, l)| l.split(',').nth(3) != Some(report::inst_fps_text(frames[*i].dt_ms).as_str()))
        .map(|(i, _)| i)
        .collect();
    v.add(
        "csv_inst_fps",
        wrong_fps.is_empty(),
        if wrong_fps.is_empty() {
            "every inst_fps is 1000 / dt_ms".to_owned()
        } else {
            format!("{} rows with an inst_fps that is not 1000 / dt_ms (first: row {})", wrong_fps.len(), wrong_fps[0])
        },
    );
    check_frame_generation(&mut v, &doc, frames.len() as u64);
    match doc.get("background") {
        None | Some(Value::Null) => v.info("background", "not sampled"),
        Some(b) => {
            let bad = background::check_json(b);
            v.add(
                "background",
                bad.is_empty(),
                if bad.is_empty() {
                    format!(
                        "{} samples, aggregates and verdict recomputed: {}",
                        b.get("samples").and_then(Value::as_u64).unwrap_or(0),
                        background::verdict_from_json(b)
                    )
                } else {
                    bad.join("; ")
                },
            );
        }
    }

    // Plausibility: positive frame times, strictly increasing, gap-free clock.
    let mut problems = Vec::new();
    let mut elapsed = 0.0f64;
    for (i, f) in frames.iter().enumerate() {
        if f.dt_ms <= 0.0 {
            problems.push(format!("row {i}: dt_ms <= 0"));
        }
        if i > 0 && f.elapsed_ms <= frames[i - 1].elapsed_ms {
            problems.push(format!("row {i}: elapsed_ms not strictly increasing"));
        }
        elapsed += f.dt_ms;
        if (f.elapsed_ms - elapsed).abs() > 0.01 + 1e-6 * elapsed {
            problems.push(format!(
                "row {i}: elapsed_ms {} but sum(dt) {elapsed:.4}",
                f.elapsed_ms
            ));
        }
        if f.sys_pause != 0 && f.live {
            problems.push(format!("row {i}: live while paused"));
        }
        if problems.len() >= 5 {
            break;
        }
    }
    v.add(
        "csv_plausible",
        problems.is_empty(),
        if problems.is_empty() {
            "monotonic, gap-free, positive dt".into()
        } else {
            problems.join("; ")
        },
    );
    check_qpc_window(&mut v, &doc, &frames);
    check_passes(&mut v, &doc);
    check_upscalers(&mut v, &doc);
    check_snapshots(&mut v, &doc, inp.snapshot_dir);

    // Statistics recomputed from the CSV.
    let dts: Vec<f64> = frames.iter().map(|f| f.dt_ms).collect();
    match stats::compute(&dts) {
        Some(s) => {
            let members = STAT_MEMBERS.iter().map(|&(k, d)| (k, d, stat_value(&s, k)));
            let bad: Vec<String> = members
                .chain(std::iter::once(("frames", 0, s.frames as f64)))
                .filter(|&(k, d, x)| {
                    if d == 0 {
                        doc[k].as_u64() != Some(x as u64)
                    } else {
                        !metric_eq(&doc, k, d, x)
                    }
                })
                .map(|(k, _, x)| format!("{k}: json {} vs csv {x:.4}", doc[k]))
                .collect();
            v.add(
                "stats_recomputed",
                bad.is_empty(),
                if bad.is_empty() {
                    format!("all {} metrics match the CSV", STAT_MEMBERS.len() + 1)
                } else {
                    bad.join("; ")
                },
            );
        }
        None => {
            let set: Vec<&str> = STAT_MEMBERS.iter().map(|&(k, _)| k).filter(|k| !doc[*k].is_null()).collect();
            v.add(
                "stats_recomputed",
                frames_claimed == 0 && set.is_empty(),
                if set.is_empty() {
                    "no frames, no metrics".to_owned()
                } else {
                    format!("no frames in the CSV, yet {} set", set.join(", "))
                },
            );
        }
    }
    let spikes = report::spikes_json(&analysis::top_spikes(&frames));
    v.add(
        "top_spikes",
        json_close(&spikes, &doc["top_spikes"]),
        format!("{} spikes recomputed from the CSV", spikes.as_array().map_or(0, Vec::len)),
    );
    let early = analysis::early_compile_spikes(&frames);
    let warm = doc
        .pointer("/cold_cache/warmup_spikes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let expected = analysis::suspected_cold_cache(early, u32::try_from(warm).unwrap_or(u32::MAX));
    v.add(
        "cold_cache",
        doc.pointer("/cold_cache/early_spikes").and_then(Value::as_u64) == Some(early as u64)
            && doc["suspected_cold_cache"].as_bool() == Some(expected),
        format!(
            "csv: {early} early compile spikes; json warm-up spikes {warm} (warm-up frames are not in the CSV); suspected {expected}"
        ),
    );
    match report::telemetry_rows(&doc) {
        Some(rows) if rows.is_empty() => v.info("telemetry", "no telemetry samples"),
        Some(rows) => {
            let peaks = report::telemetry_peaks(&rows);
            let keys = ["vram_peak_mb", "shared_vram_peak_mb", "process_ram_peak_mb", "commit_peak_mb"];
            let mut bad: Vec<String> = keys
                .iter()
                .zip(peaks)
                .filter(|(k, p)| !json_close(&doc[**k], &p.map_or(Value::Null, |p| serde_json::json!(p))))
                .map(|(k, p)| {
                    let series = p.map_or_else(|| "none".to_owned(), |p| format!("{p}"));
                    format!("{k}: json {} vs series {series}", doc[*k])
                })
                .collect();
            let dur = doc["duration_s"].as_f64().unwrap_or(0.0);
            let times: Vec<f64> = rows.iter().map(|r| r[0].unwrap_or(f64::NAN)).collect();
            if !times.windows(2).all(|w| w[1] > w[0])
                || times.iter().any(|t| !(*t >= 0.0 && *t <= dur + 1.0))
            {
                bad.push("sample times not increasing within the measurement".into());
            }
            v.add(
                "telemetry",
                bad.is_empty(),
                if bad.is_empty() {
                    format!(
                        "{} samples ({}), peaks match the series",
                        rows.len(),
                        doc.pointer("/telemetry/source").and_then(Value::as_str).unwrap_or("?")
                    )
                } else {
                    bad.join("; ")
                },
            );
        }
        None => v.add("telemetry", false, "telemetry.series malformed"),
    }
    let st = analysis::streaming_info(&frames);
    let ok = doc["streaming_pauses"].as_u64() == Some(u64::from(st.pauses))
        && doc["streaming_pause_frames"].as_u64() == Some(st.frames)
        && metric_eq(&doc, "streaming_pause_ms", 3, st.total_ms)
        && metric_eq(&doc, "longest_streaming_pause_ms", 3, st.longest_ms);
    v.add(
        "streaming_pauses",
        ok,
        format!(
            "csv: {} pauses / {} frames / {:.3} ms (longest {:.3} ms)",
            st.pauses, st.frames, st.total_ms, st.longest_ms
        ),
    );
    check_config_rules(&mut v, &doc, &st);

    // Route time: the engine advanced the flight by every recorded frame
    // outside a streaming wait (a run ended by a full frame buffer also by
    // the frame it could not store); a valid run flew the whole duration.
    let valid = doc["valid"] == Value::Bool(true);
    let route_time = doc["route_time_s"].as_f64().unwrap_or(f64::NAN);
    let from_csv = analysis::route_time_s(&frames);
    let buffer_full = doc["invalid_reason"].as_str() == Some(crate::reasons::FRAME_BUFFER_FULL);
    let same = metric_eq(&doc, "route_time_s", 4, from_csv) || (buffer_full && route_time + 1e-9 >= report::round(from_csv, 4));
    let duration = route
        .as_ref()
        .map(|r| r.duration_s)
        .or_else(|| doc.pointer("/route/duration_s").and_then(Value::as_f64))
        .unwrap_or(f64::INFINITY);
    let complete = !valid || route_time + 1e-6 >= duration;
    v.add(
        "route_time",
        same && complete,
        format!(
            "{route_time} s stored, {from_csv:.4} s from the CSV rows outside streaming waits{}",
            if valid { format!("; the route lasts {duration} s") } else { String::new() }
        ),
    );

    // Route coverage: positions on the spline (or fixed static spot), moving
    // forward, reaching the end.
    if let Some(r) = &route {
        if !r.camera_path.is_empty() {
            check_recorded_path(&mut v, r, &frames, valid, doc["route_time_s"].as_f64().unwrap_or(0.0));
        } else if r.static_camera {
            match r.waypoints.first().copied() {
                Some(anchor) => {
                    let worst = frames
                        .iter()
                        .map(|f| f.pos.dist(anchor))
                        .fold(0.0f32, f32::max);
                    v.add(
                        "route_path",
                        worst <= ROUTE_TOLERANCE_M,
                        format!("static camera max drift {worst:.3} m"),
                    );
                    let route_time = doc["route_time_s"].as_f64().unwrap_or(0.0);
                    if valid {
                        v.add(
                            "route_complete",
                            route_time + 1e-6 >= r.duration_s,
                            format!(
                                "static camera held for {route_time:.3} s of {:.1} s",
                                r.duration_s
                            ),
                        );
                    }
                }
                None => v.add("route_path", false, "static_camera route has no position"),
            }
        } else {
            match ArcSpline::build(&r.waypoints) {
                Ok(sp) => {
                    let mut s_prev = 0.0f64;
                    let mut worst = 0.0f32;
                    let mut backwards = 0usize;
                    for f in &frames {
                        let (s, d) = sp.nearest(f.pos, s_prev, 60.0);
                        worst = worst.max(d);
                        if s + 0.05 < s_prev {
                            backwards += 1;
                        }
                        s_prev = s_prev.max(s);
                    }
                    v.add(
                        "route_path",
                        worst <= ROUTE_TOLERANCE_M && backwards == 0,
                        format!("max off-route {worst:.3} m, backward steps {backwards}"),
                    );
                    let route_time = doc["route_time_s"].as_f64().unwrap_or(0.0);
                    let expected = (r.speed_mps(sp.total_len()) * route_time.min(r.duration_s))
                        .min(sp.total_len());
                    if valid {
                        let reached = (s_prev - expected).abs() <= 1.0;
                        v.add("route_complete", reached && route_time + 1e-6 >= r.duration_s,
                            format!("flew {s_prev:.1} m of {expected:.1} m, route time {route_time:.3} s of {:.1} s", r.duration_s));
                    }
                }
                Err(e) => v.add("route_path", false, e),
            }
        }
    }

    // A valid run covers the declared duration and returns the player.
    if valid {
        let dur = doc["duration_s"].as_f64().unwrap_or(0.0);
        v.add(
            "duration",
            frames_claimed > 0 && dur > 0.0,
            format!("{dur:.3} s measured"),
        );
        // The route file decides whether the player flew (a document that
        // says `camera` for a player flight already failed `route_members`).
        let player_flight = route.as_ref().map_or_else(
            || doc.pointer("/route/mode").and_then(Value::as_str) == Some("player_flight"),
            |r| r.player_flight,
        );
        if player_flight {
            let tol = inp.restore_tolerance_m.unwrap_or(RESTORE_TOLERANCE_M);
            let err = doc["restore_error_m"].as_f64();
            let ok = err.is_some_and(|e| e <= tol)
                && doc.pointer("/restore/player") == Some(&Value::Bool(true));
            let shown = err.map_or_else(|| "missing".to_owned(), |e| format!("{e:.3} m"));
            v.add("restore", ok, format!("restore_error_m {shown} (tolerance {tol} m)"));
        }
    }
    v
}

/// The route members of the document against the route file: those that
/// follow from the file itself, and the environment that the `config`
/// member and the file give (the weather may be absent: the title did not
/// take it).
fn check_route_members(v: &mut Verification, doc: &Value, r: &FlightRoute, length_m: f64) {
    let want = RouteInfo::of_route(r, length_m).to_json();
    let route = &doc["route"];
    let mut bad: Vec<String> = ["name", "mode", "warmup_s", "duration_s", "speed_kmh", "length_m", "waypoints"]
        .iter()
        .filter(|k| !json_close(&want[**k], &route[**k]))
        .map(|k| format!("route.{k} is {} but the route file gives {}", route[*k], want[*k]))
        .collect();
    let cfg = &doc["config"];
    let time = match cfg["time_of_day"].as_str() {
        Some("route") => Some(r.time_of_day.map_or(Value::Null, |(h, m)| json!(format!("{h:02}:{m:02}")))),
        Some("keep") => Some(Value::Null),
        Some(t) if crate::route::parse_hhmm(t).is_some() => Some(json!(t)),
        _ => None,
    };
    let dof = match &cfg["disable_dof"] {
        Value::String(s) if s == "route" => Some(r.disable_dof),
        Value::String(s) if s == "keep" => Some(false),
        Value::Bool(b) => Some(*b),
        _ => None,
    };
    let weather = match cfg["weather"].as_str() {
        Some("route") => Some(r.weather.clone()),
        Some("keep") => Some(None),
        Some(w) => Some(Some(w.to_owned())),
        None => None,
    };
    match (time, dof, weather) {
        (Some(time), Some(dof), Some(weather)) => {
            if route["time_of_day"] != time {
                bad.push(format!("route.time_of_day is {} but config and route file give {time}", route["time_of_day"]));
            }
            if route["disable_dof"] != json!(dof) {
                bad.push(format!("route.disable_dof is {} but config and route file give {dof}", route["disable_dof"]));
            }
            if !route["weather"].is_null() && route["weather"] != json!(weather) {
                bad.push(format!("route.weather is {} but config and route file give {}", route["weather"], json!(weather)));
            }
        }
        _ => bad.push("config.time_of_day, config.disable_dof or config.weather malformed".into()),
    }
    v.add(
        "route_members",
        bad.is_empty(),
        if bad.is_empty() {
            format!("{} ({}, {} waypoints) as in the route file", r.name, want["mode"].as_str().unwrap_or("?"), r.waypoints.len())
        } else {
            bad.join("; ")
        },
    );
}

/// Whether the run document contains the member described by definition key `k`.
///
/// Most keys match a top-level member of the same name, while grouped/nested
/// definitions map to the concrete member paths they describe.
fn definition_member_present(key: &str, doc: &Value) -> bool {
    match key {
        "percentiles" => doc.get("p50_ms").is_some(),
        "hitches" => doc.get("hitches_50ms").is_some(),
        "measurement_start_utc" => doc.pointer("/run/measurement_start_utc").is_some(),
        "capture_qpc_window" => [
            "/run/qpc_hz",
            "/run/capture_start_qpc_ticks",
            "/run/capture_end_qpc_ticks",
            "/run/capture_start_qpc_ns",
            "/run/capture_end_qpc_ns",
        ]
        .iter()
        .any(|ptr| doc.pointer(ptr).is_some()),
        other => doc.get(other).is_some(),
    }
}

/// The document carries this version's definitions: every definition in it
/// has this version's text, and it lacks only the definitions of members it
/// does not have either (members added later in the same version, such as
/// `overlay` or `capture_qpc_window`: an older document has neither). The
/// `background` text is the one for the document's own columns.
fn definitions_match(stored: &Value, want: &Value, doc: &Value) -> bool {
    let (Some(s), Some(w)) = (stored.as_object(), want.as_object()) else {
        return false;
    };
    // `None`: no background load at all, so any version may have written it.
    let columns = doc.pointer("/background/columns").and_then(Value::as_array).map(Vec::len);
    let same = |k: &String, text: &Value| {
        if k != "background" {
            return w.get(k) == Some(text);
        }
        background::COLUMN_COUNTS
            .iter()
            .filter(|&&n| columns.is_none_or(|c| c == n))
            .any(|&n| *text == json!(report::background_definition(n)))
    };
    s.iter().all(|(k, text)| same(k, text))
        && w.keys()
            .all(|k| s.contains_key(k) || !definition_member_present(k, doc))
}

/// Members that are the same in every document of one BenchFlight version
/// (how frames are measured, the definitions, the thresholds): compared
/// when the document comes from this version.
fn check_constants(v: &mut Verification, doc: &Value) {
    let version = doc.pointer("/mod/version").and_then(Value::as_str).unwrap_or("?");
    let mod_name = doc.pointer("/mod/name").and_then(Value::as_str).unwrap_or("?");
    if version != env!("CARGO_PKG_VERSION") {
        v.info(
            "constants",
            format!("written by {mod_name} {version}, this verifier is {}: measurement, definitions and thresholds not compared", env!("CARGO_PKG_VERSION")),
        );
        return;
    }
    let mut bad: Vec<&str> = Vec::new();
    if !definitions_match(&doc["definitions"], &report::definitions_json(), doc) {
        bad.push("definitions");
    }
    bad.extend([
        ("measurement", &doc["measurement"], report::measurement_json()),
        ("cold_cache.spike_ms", &doc["cold_cache"]["spike_ms"], json!(analysis::COMPILE_SPIKE_MS)),
        ("cold_cache.early_window_s", &doc["cold_cache"]["early_window_s"], json!(analysis::EARLY_WINDOW_MS / 1000.0)),
        ("cold_cache.warmup_settle_s", &doc["cold_cache"]["warmup_settle_s"], json!(analysis::WARMUP_SETTLE_MS / 1000.0)),
        ("telemetry.interval_s", &doc["telemetry"]["interval_s"], json!(report::TELEMETRY_INTERVAL_S)),
        ("telemetry.columns", &doc["telemetry"]["columns"], json!(report::TELEMETRY_COLUMNS)),
        ("warmup.excluded_from_stats", &doc["warmup"]["excluded_from_stats"], json!(true)),
        ("schema", &doc["schema"], json!(report::RUN_SCHEMA)),
        ("mod.name", &doc["mod"]["name"], json!(report::MOD_NAME)),
    ]
    .into_iter()
    .filter(|(_, stored, want)| !json_close(stored, want))
    .map(|(name, _, _)| name));
    v.add(
        "constants",
        bad.is_empty(),
        if bad.is_empty() {
            format!("measurement, definitions and thresholds of {} {version}", report::MOD_NAME)
        } else {
            format!("{} differ from {} {version}", bad.join(", "), report::MOD_NAME)
        },
    );
}

/// The INI rules on streaming waits held: in strict mode the first
/// streaming frame ends the run before it is recorded, and with a limit no
/// recorded wait is longer (the frame that exceeds it is not recorded).
fn check_config_rules(v: &mut Verification, doc: &Value, st: &report::StreamingInfo) {
    let strict = doc.pointer("/config/strict_sys_pause").and_then(Value::as_bool);
    let limit = doc.pointer("/config/max_streaming_pause_ms").and_then(Value::as_f64);
    let mut bad = Vec::new();
    match (strict, limit) {
        (Some(strict), Some(limit)) => {
            if strict && st.frames > 0 {
                bad.push(format!("strict_sys_pause is on, yet {} rows are streaming waits", st.frames));
            }
            if limit > 0.0 && st.longest_ms > limit {
                bad.push(format!("a streaming wait of {:.3} ms is recorded, the limit is {limit} ms", st.longest_ms));
            }
        }
        _ => bad.push("config.strict_sys_pause or config.max_streaming_pause_ms malformed".to_owned()),
    }
    v.add(
        "config_rules",
        bad.is_empty(),
        if bad.is_empty() {
            format!(
                "strict_sys_pause {}, max_streaming_pause_ms {}: no recorded wait breaks them",
                doc["config"]["strict_sys_pause"], doc["config"]["max_streaming_pause_ms"]
            )
        } else {
            bad.join("; ")
        },
    );
}

/// When the document records a QPC measurement window under `run.*` and the
/// CSV has measured frames, verify exact `qpc_to_ns` conversion and agreement
/// with the CSV's final `elapsed_ms`.
fn check_qpc_window(v: &mut Verification, doc: &Value, frames: &[FrameSample]) {
    if frames.is_empty() || !doc.pointer("/run/qpc_hz").is_some_and(|x| !x.is_null()) {
        return;
    }
    let Some(last) = frames.last() else {
        return;
    };
    let (Some(hz), Some(start), Some(end), Some(start_ns), Some(end_ns)) = (
        doc.pointer("/run/qpc_hz").and_then(Value::as_u64),
        doc.pointer("/run/capture_start_qpc_ticks").and_then(Value::as_u64),
        doc.pointer("/run/capture_end_qpc_ticks").and_then(Value::as_u64),
        doc.pointer("/run/capture_start_qpc_ns").and_then(Value::as_u64),
        doc.pointer("/run/capture_end_qpc_ns").and_then(Value::as_u64),
    ) else {
        v.add("qpc_window", false, "incomplete or non-integer QPC window fields under run");
        return;
    };
    if hz == 0 || start > end {
        v.add(
            "qpc_window",
            false,
            format!("invalid QPC window (qpc_hz={hz}, start_ticks={start}, end_ticks={end})"),
        );
        return;
    }
    if report::qpc_to_ns(start, hz) != Some(start_ns) || report::qpc_to_ns(end, hz) != Some(end_ns) {
        v.add(
            "qpc_window",
            false,
            "capture_start_qpc_ns or capture_end_qpc_ns differs from qpc_to_ns(ticks, qpc_hz)",
        );
        return;
    }
    let span_ms = (end - start) as f64 * 1000.0 / hz as f64;
    let elapsed_ms = last.elapsed_ms;
    let diff_ms = (span_ms - elapsed_ms).abs();
    let tol_ms = 0.1 + 1e-5 * elapsed_ms;
    v.add(
        "qpc_window",
        diff_ms <= tol_ms,
        format!(
            "QPC span {span_ms:.3} ms vs CSV elapsed_ms {elapsed_ms:.3} ms (diff {diff_ms:.4} ms, tolerance {tol_ms:.4} ms)"
        ),
    );
}

/// When the document carries an optional `passes` array, verify monotonic pass
/// indexing, exact per-pass `qpc_to_ns` conversion, and containment inside the
/// outer run QPC window when present.
fn check_passes(v: &mut Verification, doc: &Value) {
    let Some(passes) = doc.get("passes").and_then(Value::as_array) else {
        return;
    };
    if passes.is_empty() {
        return;
    }
    let outer_hz = doc.pointer("/run/qpc_hz").and_then(Value::as_u64);
    let outer_start = doc.pointer("/run/capture_start_qpc_ns").and_then(Value::as_u64);
    let outer_end = doc.pointer("/run/capture_end_qpc_ns").and_then(Value::as_u64);
    let mut bad = Vec::new();
    let mut prev_end_ns: Option<u64> = None;
    for (i, p) in passes.iter().enumerate() {
        if p.get("index").and_then(Value::as_u64) != Some(i as u64) {
            bad.push(format!("pass {i}: expected index {i}"));
        }
        let pq = [
            p.get("qpc_hz"),
            p.get("capture_start_qpc_ticks"),
            p.get("capture_end_qpc_ticks"),
            p.get("capture_start_qpc_ns"),
            p.get("capture_end_qpc_ns"),
        ];
        if pq.iter().any(|f| f.is_some_and(|v| !v.is_null())) {
            let frames = p.get("frames").and_then(Value::as_u64).unwrap_or(0);
            match (
                pq[0].and_then(Value::as_u64),
                pq[1].and_then(Value::as_u64),
                pq[2].and_then(Value::as_u64),
                pq[3].and_then(Value::as_u64),
                pq[4].and_then(Value::as_u64),
            ) {
                (Some(hz), Some(st), Some(en), Some(sns), Some(ens))
                    if hz > 0
                        && outer_hz.is_none_or(|ohz| hz == ohz)
                        && (st < en || (frames == 0 && st == en))
                        && (sns < ens || (frames == 0 && sns == ens))
                        && report::qpc_to_ns(st, hz) == Some(sns)
                        && report::qpc_to_ns(en, hz) == Some(ens) =>
                {
                    if let (Some(os), Some(oe)) = (outer_start, outer_end)
                        && (sns < os || ens > oe)
                    {
                        bad.push(format!(
                            "pass {i}: QPC window [{sns}, {ens}) lies outside run window [{os}, {oe})"
                        ));
                    }
                    if let Some(prev) = prev_end_ns
                        && sns < prev
                    {
                        bad.push(format!(
                            "pass {i}: QPC start {sns} overlaps previous pass end {prev}"
                        ));
                    }
                    prev_end_ns = Some(ens);
                }
                _ => bad.push(format!("pass {i}: invalid QPC window")),
            }
        }
    }
    v.add(
        "passes",
        bad.is_empty(),
        if bad.is_empty() {
            format!("{} pass(es) verified", passes.len())
        } else {
            bad.join("; ")
        },
    );
}

fn check_upscalers(v: &mut Verification, doc: &Value) {
    let Some(up) = doc.get("upscalers").filter(|x| !x.is_null()) else {
        return;
    };
    match report::UpscalerRecord::from_json(up) {
        Some(rec) => v.info("upscalers", format!("runtimes loaded, not proof of use: {} ({})", rec.short(), rec.method)),
        None => v.add("upscalers", false, "upscalers member malformed"),
    }
}

fn check_snapshots(v: &mut Verification, doc: &Value, dir: Option<&std::path::Path>) {
    let Some(sn) = doc.get("snapshots").filter(|x| !x.is_null()) else {
        return;
    };
    let Some(rec) = report::SnapshotsRecord::from_json(sn) else {
        v.add("snapshots", false, "snapshots member malformed");
        return;
    };
    if rec.items.is_empty() {
        v.info("snapshots", format!("{} (0 images)", rec.status));
        return;
    }
    let Some(dir) = dir else {
        v.info(
            "snapshots",
            format!("{} image(s) listed (folder not provided: SHA-256 check skipped)", rec.items.len()),
        );
        return;
    };
    // Cap snapshot file reads at 16 MiB and refuse symlinks / non-regular files
    // (matching `collectors.rs`) so verification cannot be used as a hash oracle
    // or OOM vector.
    const MAX_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024;
    let mut bad = Vec::new();
    for item in &rec.items {
        if !crate::report::valid_snapshot_filename(&item.file) {
            bad.push(format!("unsafe snapshot filename '{}'", item.file));
            continue;
        }
        let path = dir.join(&item.file);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            bad.push(format!("{} missing", item.file));
            continue;
        };
        if !meta.file_type().is_file() {
            bad.push(format!("{} is not a regular file", item.file));
            continue;
        }
        if meta.len() > MAX_SNAPSHOT_BYTES {
            bad.push(format!("{} exceeds 16 MiB snapshot limit", item.file));
            continue;
        }
        match std::fs::read(&path) {
            Ok(bytes) => {
                let got = sha256_hex(&bytes);
                if !got.eq_ignore_ascii_case(&item.sha256) {
                    bad.push(format!("{} hash mismatch ({got})", item.file));
                }
            }
            Err(_) => bad.push(format!("{} unreadable", item.file)),
        }
    }
    v.add(
        "snapshots",
        bad.is_empty(),
        if bad.is_empty() {
            format!("all {} verification snapshot(s) match SHA-256", rec.items.len())
        } else {
            bad.join("; ")
        },
    );
}

/// `frame_generation`: the title frames are the CSV rows, and ratio,
/// multiplier and verdict follow from the stored counts.
fn check_frame_generation(v: &mut Verification, doc: &Value, rows: u64) {
    let Some(fg) = doc.get("frame_generation").and_then(FrameGenCheck::from_json) else {
        v.add("frame_generation", false, "frame_generation member malformed");
        return;
    };
    let recomputed = fg.to_json();
    if !json_close(&recomputed, &doc["frame_generation"]) {
        v.add("frame_generation", false, "stored ratio / multiplier / verdict differ from the stored counts");
        return;
    }
    match fg.title_frames {
        Some(n) if n != rows => {
            v.add("frame_generation", false, format!("title_frames {n} but the CSV has {rows} rows"));
        }
        _ if fg.ok() => v.add("frame_generation", true, fg.describe()),
        _ => v.info("frame_generation", fg.describe()),
    }
}

/// `settings`: fingerprint, label, changes, compliance and seal follow
/// from the stored snapshots, the prewarm reference, `config.preset` and the
/// run's validity and frame-generation check.
fn check_settings(v: &mut Verification, doc: &Value) {
    let stored = &doc["settings"];
    let again = SettingsRecord::from_json(stored).and_then(|rec| Ok(rec.to_json(&RunFacts::from_doc(doc)?)));
    match again {
        Err(e) => v.add("settings", false, e),
        Ok(again) if again == *stored => {
            let seal = again["seal"].as_str().unwrap_or("?");
            match again["label"].as_str() {
                Some(label) => v.add("settings", true, format!("{seal} | {label}")),
                None => v.info("settings", format!("{seal} | {}", again["status"].as_str().unwrap_or("?"))),
            }
        }
        Ok(again) => {
            let keys: Vec<&String> = again
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, val)| stored.get(k.as_str()) != Some(*val))
                .map(|(k, _)| k)
                .collect();
            let keys: Vec<&str> = keys.iter().map(|k| k.as_str()).collect();
            v.add("settings", false, format!("settings.{} differ from the values recomputed from the snapshots", keys.join(", settings.")));
        }
    }
}

/// Recomputes `series_summary.json` from its run documents and checks every
/// member against it (aggregates, warnings, comparability, the run list
/// and every other member; `runs_planned` is what the run documents say in
/// `run.of`), the per-run report hashes and the summary hash. `mod.version`
/// is the writer's and is not compared.
pub fn verify_series(summary_json: &str, runs: &[(String, Value)]) -> Verification {
    let mut v = Verification::default();
    let sum: Value = match serde_json::from_str(summary_json) {
        Ok(s) => s,
        Err(e) => {
            v.add("json", false, format!("not JSON: {e}"));
            return v;
        }
    };
    let stored = sum
        .pointer("/integrity/summary_sha256")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    privacy_check(&mut v, &sum);
    let recomputed = series::summary_sha256(&sum);
    v.add(
        "summary_sha256",
        stored == recomputed,
        if stored == recomputed {
            "matches".into()
        } else {
            format!("recomputed {recomputed}")
        },
    );
    let notes: Vec<String> = sum["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_str().map(str::to_owned))
        .collect();
    // Every run of a series states the planned measured runs (`run.of`).
    let stored_planned = sum["runs_planned"].as_u64();
    let ofs: Vec<Option<u64>> = runs.iter().map(|(_, d)| d.pointer("/run/of").and_then(Value::as_u64)).collect();
    match ofs.first() {
        None => v.info("runs_planned", "no run documents"),
        Some(&first) => {
            let agree = first.is_some() && ofs.iter().all(|o| *o == first);
            v.add(
                "runs_planned",
                agree && stored_planned == first,
                if agree {
                    format!("{} in every run document, {} in the summary", first.unwrap_or(0), sum["runs_planned"])
                } else {
                    "the run documents disagree on run.of".to_owned()
                },
            );
        }
    }
    let planned = u32::try_from(stored_planned.unwrap_or(0)).unwrap_or(u32::MAX);
    let again = series::series_summary(runs, planned, notes);
    v.add(
        "metrics_recomputed",
        json_close(&again["metrics"], &sum["metrics"]),
        "aggregates from the run documents",
    );
    v.add(
        "warnings_recomputed",
        again["warnings"] == sum["warnings"],
        "mixed-run, frame-generation, background, game-settings and cold-cache warnings",
    );
    v.add(
        "comparability_recomputed",
        again["comparability"] == sum["comparability"],
        format!(
            "frame generation {}, background {}, {}",
            sum["comparability"]["frame_generation"].as_str().unwrap_or("?"),
            sum["comparability"]["system_cleanliness"].as_str().unwrap_or("?"),
            sum["comparability"]["settings"].as_str().unwrap_or("settings ?")
        ),
    );
    v.add(
        "runs_listed",
        json_close(&again["runs"], &sum["runs"]),
        format!("{} run documents", runs.len()),
    );
    // Every other member: counts, prewarm, series ID, label, host, route,
    // notes, the hash list. `runs_planned` has its check above, `mod` is
    // the writer's (its version or legacy name may differ from this verifier's),
    // and `schema` accepts both `virage.series` and legacy `benchflight.series`.
    let checked = ["schema", "metrics", "warnings", "comparability", "runs", "runs_planned", "mod", "integrity"];
    let mut keys: Vec<&String> = again.as_object().into_iter().flatten().map(|(k, _)| k).collect();
    keys.extend(sum.as_object().into_iter().flatten().map(|(k, _)| k));
    keys.sort();
    keys.dedup();
    let mut differ: Vec<String> = keys
        .into_iter()
        .filter(|k| !checked.contains(&k.as_str()))
        .filter(|k| again.get(k.as_str()).is_none() || sum.get(k.as_str()).is_none() || !json_close(&again[k.as_str()], &sum[k.as_str()]))
        .cloned()
        .collect();
    let schema = sum.get("schema").and_then(Value::as_str);
    match schema {
        Some(series::SERIES_SCHEMA) => {}
        Some(series::LEGACY_SERIES_SCHEMA) => {
            v.info("schema", "benchflight.series v1 (legacy schema)");
        }
        _ => differ.push("schema".into()),
    }
    let integrity_keys = sum["integrity"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>());
    if integrity_keys != Some(vec!["runs".to_owned(), "summary_sha256".to_owned()]) || !json_close(&again["integrity"]["runs"], &sum["integrity"]["runs"]) {
        differ.push("integrity.runs".into());
    }
    let mod_name = sum.pointer("/mod/name").and_then(Value::as_str);
    let mod_ver_ok = sum.pointer("/mod/version").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let mod_name_ok = match (schema, mod_name) {
        (Some(s), Some(m)) if series::is_series_schema(s) => series::series_schema_matches_mod_name(s, m),
        (_, Some(m)) => report::is_mod_name(m),
        _ => false,
    };
    if !mod_name_ok || !mod_ver_ok {
        differ.push("mod".into());
    }
    v.add(
        "summary_recomputed",
        differ.is_empty(),
        if differ.is_empty() {
            "every other member follows from the run documents".to_owned()
        } else {
            format!("{} differ from the values recomputed from the run documents", differ.join(", "))
        },
    );
    for (file, doc) in runs {
        let ok = doc
            .pointer("/integrity/report_sha256")
            .and_then(Value::as_str)
            == Some(report::report_sha256(doc).as_str());
        v.add("run_report_sha256", ok, file.clone());
    }
    v
}

/// The checks that bind the run documents of one folder into one series,
/// whatever its summary says (they run with and without one):
///
/// - every file name matches its document (`prewarm.json` holds the
///   prewarm run, `run_NN.json` run NN);
/// - no run is there twice (the same report, CSV with frames or
///   measurement start, or the same run number);
/// - every run belongs to the same series (`run.series_id`);
/// - the measured runs are numbered from 1 without a gap and not beyond
///   `run.of`; fewer than `run.of` is named (a cancelled or unfinished
///   series) but does not fail;
/// - `series_summary.json` exists once every planned run is there;
/// - every prewarm run a measured run names is in the folder, with the
///   named hash, validity and settings.
///
/// A series whose last runs were deleted and whose summary was rebuilt
/// still looks like a cancelled one; the page and the summary name how
/// many of the planned runs are there.
pub fn verify_membership(runs: &[(String, Value)], summary_present: bool) -> Verification {
    let mut v = Verification::default();
    let is_prewarm = |d: &Value| d.get("is_warmup_run") == Some(&Value::Bool(true));
    let index = |d: &Value| d.pointer("/run/index").and_then(Value::as_u64);
    let text = |d: &Value, ptr: &str| d.pointer(ptr).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);

    let wrong: Vec<String> = runs
        .iter()
        .filter(|(f, d)| {
            let expected = if is_prewarm(d) { Some(0) } else { index(d).filter(|i| *i > 0) };
            folder::run_number(f).map(u64::from) != expected
        })
        .map(|(f, d)| match (is_prewarm(d), index(d)) {
            (true, _) => format!("{f} holds the prewarm run"),
            (false, Some(i)) => format!("{f} holds run {i}"),
            (false, None) => format!("{f} holds a run without a number"),
        })
        .collect();
    v.add(
        "file_names",
        wrong.is_empty(),
        if wrong.is_empty() { "every file name matches its document".to_owned() } else { wrong.join("; ") },
    );

    let mut twice: Vec<String> = Vec::new();
    for (what, ptr) in [
        ("report", "/integrity/report_sha256"),
        ("CSV", "/integrity/csv_sha256"),
        ("measurement start", "/run/measurement_start_utc"),
    ] {
        let mut seen: Vec<(String, &str)> = Vec::new();
        for (f, d) in runs {
            // Runs without frames (skipped runs) share the CSV of an empty
            // run: only CSVs with frames must differ.
            if what == "CSV" && d.get("frames").and_then(Value::as_u64).unwrap_or(0) == 0 {
                continue;
            }
            let Some(value) = text(d, ptr) else { continue };
            match seen.iter().find(|(x, _)| *x == value) {
                Some((_, first)) => twice.push(format!("{f} has the same {what} as {first}")),
                None => seen.push((value, f)),
            }
        }
    }
    let mut numbers: Vec<(u64, &str)> = Vec::new();
    for (f, d) in runs.iter().filter(|(_, d)| !is_prewarm(d)) {
        let Some(i) = index(d) else { continue };
        match numbers.iter().find(|(n, _)| *n == i) {
            Some((_, first)) => twice.push(format!("{f} is run {i} like {first}")),
            None => numbers.push((i, f)),
        }
    }
    if runs.iter().filter(|(_, d)| is_prewarm(d)).count() > 1 {
        twice.push("more than one prewarm run".to_owned());
    }
    v.add(
        "no_duplicates",
        twice.is_empty(),
        if twice.is_empty() { "no run is in the folder twice".to_owned() } else { twice.join("; ") },
    );

    let mut ids: Vec<String> = runs.iter().map(|(_, d)| text(d, "/run/series_id").unwrap_or_else(|| "(none)".into())).collect();
    ids.sort();
    ids.dedup();
    v.add(
        "one_series",
        ids.len() <= 1,
        if ids.len() <= 1 { ids.first().cloned().unwrap_or_default() } else { format!("the runs come from {} series: {}", ids.len(), ids.join(", ")) },
    );

    let mut idx: Vec<u64> = numbers.iter().map(|(n, _)| *n).collect();
    idx.sort_unstable();
    // Every document of a series names the same planned count, the prewarm
    // run's included (a fresh-process prewarm gets VIRAGE_SERIES_RUNS too).
    let mut ofs: Vec<u64> = runs.iter().filter_map(|(_, d)| d.pointer("/run/of").and_then(Value::as_u64)).collect();
    ofs.sort_unstable();
    ofs.dedup();
    let planned = ofs.last().copied().unwrap_or(0);
    let last = idx.last().copied().unwrap_or(0);
    let missing: Vec<String> = (1..=last).filter(|i| !idx.contains(i)).map(|i| i.to_string()).collect();
    let beyond: Vec<String> = idx.iter().filter(|i| **i > planned).map(u64::to_string).collect();
    let mut problems = Vec::new();
    if ofs.len() > 1 {
        let list: Vec<String> = ofs.iter().map(u64::to_string).collect();
        problems.push(format!("the run documents disagree on the planned runs (run.of {})", list.join(", ")));
    }
    if !missing.is_empty() {
        problems.push(format!("run(s) {} missing before run {last}", missing.join(", ")));
    }
    if !beyond.is_empty() {
        problems.push(format!("run(s) {} beyond the {planned} planned", beyond.join(", ")));
    }
    let present = idx.len() as u64;
    let complete = planned > 0 && present >= planned;
    if problems.is_empty() {
        let detail = format!("{present} of {planned} planned measured run(s) present");
        if complete {
            v.add("run_numbers", true, detail);
        } else {
            v.info("run_numbers", format!("{detail}: a cancelled or unfinished series"));
        }
    } else {
        v.add("run_numbers", false, problems.join("; "));
    }

    if !summary_present {
        if complete {
            v.add("summary_present", false, format!("series_summary.json is missing although all {planned} planned runs are present"));
        } else {
            v.info("summary_present", "no series_summary.json (a cancelled or unfinished series): the summary is not checked");
        }
    }

    // A measured run that names its prewarm run: that prewarm document is
    // part of the series, with the referenced hash, validity and settings.
    for (file, doc) in runs {
        let Some(p) = doc.pointer("/settings/prewarm").and_then(PrewarmRef::from_json) else {
            continue;
        };
        let found = runs.iter().any(|(_, d)| {
            is_prewarm(d)
                && d.pointer("/integrity/report_sha256").and_then(Value::as_str) == Some(p.report_sha256.as_str())
                && d.pointer("/settings/fingerprint").and_then(Value::as_str) == p.fingerprint.as_deref()
                && (d.get("valid") == Some(&Value::Bool(true))) == p.valid
        });
        v.add(
            "prewarm_reference",
            found,
            format!(
                "{file} follows {} ({}){}",
                p.file,
                p.source,
                if found { "" } else { ": no such prewarm document in the series" }
            ),
        );
    }
    v
}

/// Route coverage of a recorded camera path (#70): each measured frame is
/// compared with the path at the route time the engine had reached for it
/// (the CSV's frame times summed outside streaming waits, as in
/// `analysis::route_time_s`), so loops, revisits and long hitches cannot
/// mislead the check, and a run cannot linger and then rush. A valid run
/// reaches the end of the pass.
fn check_recorded_path(v: &mut Verification, r: &FlightRoute, frames: &[FrameSample], valid: bool, route_time: f64) {
    use crate::analysis::STREAMING_BIT;
    use crate::scenario::{PoseSource, RecordedCameraPath};
    let path = match RecordedCameraPath::from_samples(&r.camera_path) {
        Ok(p) => p,
        Err(e) => {
            v.add("route_path", false, format!("cam: {e}"));
            return;
        }
    };
    let mut t = 0.0f64;
    let mut worst = 0.0f32;
    for f in frames {
        if f.sys_pause & STREAMING_BIT == 0 {
            t += f.dt_ms / 1000.0;
        }
        let expected = path.sample(t.min(path.duration_s())).pos;
        worst = worst.max(f.pos.dist(expected));
    }
    v.add(
        "route_path",
        worst <= ROUTE_TOLERANCE_M,
        format!("recorded path: max off-path {worst:.3} m"),
    );
    if valid {
        // The same 1 ms tolerance as the route parser on the last `cam` time.
        v.add(
            "route_complete",
            route_time + 1e-3 >= r.duration_s,
            format!("recorded path: route time {route_time:.3} s of {:.1} s", r.duration_s),
        );
    }
}

#[cfg(test)]
mod recorded_path_tests {
    use super::*;
    use crate::math::Vec3;
    use crate::scenario::{PoseSource, RecordedCameraPath};

    /// Out 2 m, back to the start, then out 4 m: a path that revisits itself.
    fn route() -> FlightRoute {
        FlightRoute::parse(
            "name revisit\nduration_s 4\ncam 0 0 0 1 0 0\ncam 1 2 0 1 0 0\ncam 2 0 0 1 0 0\ncam 4 4 0 1 0 0\n",
        )
        .unwrap()
    }

    fn frames(r: &FlightRoute, dts: &[f64]) -> Vec<FrameSample> {
        let path = RecordedCameraPath::from_samples(&r.camera_path).unwrap();
        let mut t = 0.0;
        dts.iter()
            .map(|&dt| {
                t += dt / 1000.0;
                FrameSample { elapsed_ms: t * 1000.0, dt_ms: dt, pos: path.sample(t.min(4.0)).pos, sys_pause: 0, live: true }
            })
            .collect()
    }

    fn check(r: &FlightRoute, f: &[FrameSample]) -> Verification {
        let mut v = Verification::default();
        check_recorded_path(&mut v, r, f, true, crate::analysis::route_time_s(f));
        v
    }

    #[test]
    fn a_path_that_revisits_itself_passes() {
        let r = route();
        let v = check(&r, &frames(&r, &[1000.0 / 30.0; 120]));
        assert!(v.failures().is_empty(), "{:?}", v.failures());
    }

    #[test]
    fn a_long_hitch_passes() {
        let r = route();
        let mut dts = vec![100.0; 10];
        dts.push(2100.0);
        dts.extend([100.0; 9]);
        let v = check(&r, &frames(&r, &dts));
        assert!(v.failures().is_empty(), "{:?}", v.failures());
    }

    #[test]
    fn lingering_then_rushing_fails() {
        let r = route();
        let honest = frames(&r, &[100.0; 40]);
        // Same frame times, but the camera stays at the start, then jumps to the end.
        let forged: Vec<FrameSample> = honest
            .iter()
            .enumerate()
            .map(|(i, f)| FrameSample { pos: if i < 39 { Vec3::new(0.0, 0.0, 1.0) } else { f.pos }, ..*f })
            .collect();
        assert!(!check(&r, &forged).failures().is_empty());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::Config;
    use crate::report::tests::sample_report;
    use crate::report::{RunReport, finish_run};
    use crate::route::FlightRoute;

    /// A finished series as the mod names its files: prewarm + runs 1..=3,
    /// every run with its own CSV and measurement start.
    fn series_files() -> Vec<(String, Value)> {
        let c = Config::default();
        (0..=3u32)
            .map(|i| {
                let mut r = sample_report(i, 60.0 + f64::from(i), true);
                r.is_warmup_run = i == 0;
                r.integrity.csv_sha256 = format!("{:064x}", 0xC5F0 + i);
                r.measurement_start_utc = Some(format!("2026-12-13T10:1{i}:00.000Z"));
                let name = if i == 0 { "prewarm.json".to_owned() } else { format!("run_{i:02}.json") };
                (name, r.to_json(&c))
            })
            .collect()
    }

    fn failed_checks(v: &Verification) -> Vec<&'static str> {
        let mut f: Vec<&str> = v.failures().iter().map(|c| c.name).collect();
        f.dedup();
        f
    }

    fn detail<'a>(v: &'a Verification, name: &str) -> &'a str {
        v.checks.iter().find(|c| c.name == name).map_or("", |c| c.detail.as_str())
    }

    #[test]
    fn a_document_without_a_later_member_keeps_its_definitions_valid() {
        let doc = sample_report(1, 60.0, true).to_json(&Config::default());
        let want = report::definitions_json();
        assert!(definitions_match(&doc["definitions"], &want, &doc));
        // Written before `overlay` existed: neither the member nor its definition.
        let mut older = doc.clone();
        older.as_object_mut().unwrap().remove("overlay");
        older["definitions"].as_object_mut().unwrap().remove("overlay");
        assert!(definitions_match(&older["definitions"], &want, &older));
        // The member without its definition, an edited text or a definition
        // this version does not have: not this version's definitions.
        let mut missing = doc.clone();
        missing["definitions"].as_object_mut().unwrap().remove("overlay");
        let mut edited = doc.clone();
        assert!(doc["definitions"]["low_1pct_avg_fps"].is_string() && doc["low_1pct_avg_fps"].is_number());
        edited["definitions"]["low_1pct_avg_fps"] = json!("the slow frames, roughly");
        let mut extra = doc.clone();
        extra["definitions"]["bonus_fps"] = json!("x");
        let mut gone = doc.clone();
        gone["definitions"].as_object_mut().unwrap().remove("low_1pct_avg_fps");
        for d in [missing, edited, extra, gone] {
            assert!(!definitions_match(&d["definitions"], &want, &d));
        }
    }

    #[test]
    fn copied_missing_renamed_and_foreign_run_files_break_the_series() {
        let good = series_files();
        let v = verify_membership(&good, true);
        assert!(v.passed(), "{}", v.to_text());
        assert_eq!(detail(&v, "run_numbers"), "3 of 3 planned measured run(s) present");

        // Audit C01b: run_01 and run_03 replaced by byte copies of run_02.
        let mut copies = good.clone();
        copies[1].1 = good[2].1.clone();
        copies[3].1 = good[2].1.clone();
        let v = verify_membership(&copies, false);
        assert_eq!(failed_checks(&v), ["file_names", "no_duplicates", "run_numbers"], "{}", v.to_text());
        assert_eq!(detail(&v, "run_numbers"), "run(s) 1 missing before run 2");
        assert!(detail(&v, "file_names").contains("run_01.json holds run 2"), "{}", v.to_text());
        assert!(detail(&v, "no_duplicates").contains("run_02.json has the same report as run_01.json"), "{}", v.to_text());

        // Audit C06b: run_02 and the summary deleted.
        let gap: Vec<_> = good.iter().filter(|(f, _)| f != "run_02.json").cloned().collect();
        let v = verify_membership(&gap, false);
        assert_eq!(failed_checks(&v), ["run_numbers"], "{}", v.to_text());
        assert_eq!(detail(&v, "run_numbers"), "run(s) 2 missing before run 3");

        // Audit C07: the prewarm and run_01 files swapped.
        let mut swapped = good.clone();
        swapped.swap(0, 1);
        (swapped[0].0, swapped[1].0) = ("prewarm.json".into(), "run_01.json".into());
        let v = verify_membership(&swapped, true);
        assert_eq!(failed_checks(&v), ["file_names"], "{}", v.to_text());

        // Audit C05: run_02 from another series.
        let mut foreign = good.clone();
        foreign[2].1["run"]["series_id"] = json!("20261212-090000Z_city_60s");
        let v = verify_membership(&foreign, true);
        assert_eq!(failed_checks(&v), ["one_series"], "{}", v.to_text());

        // The report audit's 40 runs: run_04.. made of run_01 with its number
        // changed (and every public hash recomputed) still repeat its CSV and
        // its measurement start, and lie beyond run.of.
        let mut many = good.clone();
        for i in 4..=40u64 {
            let mut d = good[1].1.clone();
            d["run"]["index"] = json!(i);
            many.push((format!("run_{i:02}.json"), d));
        }
        let v = verify_membership(&many, true);
        assert_eq!(failed_checks(&v), ["no_duplicates", "run_numbers"], "{}", v.to_text());
        assert!(detail(&v, "run_numbers").starts_with("run(s) 4, 5, 6"), "{}", v.to_text());

        // A prewarm run flown in a process of its own without
        // VIRAGE_SERIES_RUNS: the planned count is named, not a
        // phantom "beyond" error.
        let mut prewarm_of = good.clone();
        prewarm_of[0].1["run"]["of"] = json!(0);
        let v = verify_membership(&prewarm_of, true);
        assert_eq!(failed_checks(&v), ["run_numbers"], "{}", v.to_text());
        assert_eq!(detail(&v, "run_numbers"), "the run documents disagree on the planned runs (run.of 0, 3)");

        // The same measurement start twice, with different CSVs.
        let mut start = good.clone();
        start[3].1["run"]["measurement_start_utc"] = good[2].1["run"]["measurement_start_utc"].clone();
        assert_eq!(failed_checks(&verify_membership(&start, true)), ["no_duplicates"]);

        // A finished series without its summary.
        let v = verify_membership(&good, false);
        assert_eq!(failed_checks(&v), ["summary_present"], "{}", v.to_text());

        // A cancelled or unfinished series (runs 1 and 2 of 3, no summary yet)
        // is named but passes.
        let cancelled: Vec<_> = good.iter().filter(|(f, _)| f != "run_03.json").cloned().collect();
        let v = verify_membership(&cancelled, false);
        assert!(v.passed(), "{}", v.to_text());
        let infos: Vec<&str> = v.checks.iter().filter(|c| c.ok.is_none()).map(|c| c.name).collect();
        assert_eq!(infos, ["run_numbers", "summary_present"]);
        assert_eq!(detail(&v, "run_numbers"), "2 of 3 planned measured run(s) present: a cancelled or unfinished series");

        // Two skipped runs share the CSV of an empty run: not a duplicate.
        let mut skipped = good.clone();
        for i in [2, 3] {
            skipped[i].1["frames"] = json!(0);
            skipped[i].1["integrity"]["csv_sha256"] = json!("e".repeat(64));
            skipped[i].1["run"]["measurement_start_utc"] = Value::Null;
        }
        assert!(verify_membership(&skipped, true).passed());
    }

    /// The route member as the `.asi` writes it: the route file's members,
    /// its hash, and the environment the INI and the route give.
    pub(crate) fn flown_route(r: &FlightRoute, length_m: f64, text: &str, c: &Config) -> report::RouteInfo {
        report::RouteInfo {
            file: format!("{}.flight", r.name),
            sha256: sha256_hex(text.as_bytes()),
            time_of_day: c.time_of_day.resolve(r.time_of_day),
            weather: c.weather.resolve(r.weather.clone()),
            disable_dof: c.disable_dof.resolve(Some(r.disable_dof)).unwrap_or(false),
            ..report::RouteInfo::of_route(r, length_m)
        }
    }

    /// A complete, honest run of a shipped route, as the `.asi` writes it.
    pub(crate) fn honest_run(route_file: usize) -> (String, Vec<u8>, &'static str) {
        let (_, text) = SHIPPED_ROUTES[route_file];
        let r = FlightRoute::parse(text).unwrap();
        let sp = (!r.static_camera).then(|| ArcSpline::build(&r.waypoints).unwrap());
        let length_m = sp.as_ref().map_or(0.0, ArcSpline::total_len);
        let v = r.speed_mps(length_m);
        let mut frames = Vec::new();
        let (mut t, mut route_t, mut i) = (0.0f64, 0.0f64, 0u64);
        while route_t < r.duration_s {
            let raw = if i % 97 == 0 { 25.0 } else { 16.6667 };
            let dt = (raw * 1e4f64).round() / 1e4;
            let stall = i == 500;
            if !stall {
                route_t += dt / 1000.0;
            }
            t += dt;
            let pos = match &sp {
                Some(sp) => {
                    let s = (v * route_t.min(r.duration_s)).min(length_m);
                    sp.sample_pos(s)
                }
                None => r.waypoints[0],
            };
            frames.push(FrameSample {
                elapsed_ms: t,
                dt_ms: dt,
                pos,
                sys_pause: if stall { 2 } else { 0 },
                live: !stall,
            });
            i += 1;
        }
        let mut rep: RunReport = sample_report(1, 60.0, true);
        rep.telemetry.samples.truncate(10);
        rep.route = flown_route(&r, length_m, text, &Config::default());
        rep.route_time_s = route_t;
        rep.integrity.route_sha256 = rep.route.sha256.clone();
        // Measured like the .asi does: one present per title frame, and a
        // clean machine.
        let n = frames.len() as u64;
        rep.frame_generation = FrameGenCheck::measured(n - 2, 1, n);
        rep.background = Some(crate::background::tests::sample_load(2.1, Some(400.0)));
        rep.story_intro = Some(report::StoryIntro::NotRunning);
        let (csv, doc) = finish_run(&mut rep, &frames, &Config::default()).unwrap();
        assert_eq!((rep.streaming.pauses, rep.streaming.frames), (1, 1), "from the CSV rows");
        let json = serde_json::to_string_pretty(&doc).unwrap();
        (json, csv.into_bytes(), text)
    }

    #[test]
    fn honest_runs_pass_every_check() {
        for (idx, (file, _)) in SHIPPED_ROUTES.iter().enumerate() {
            let (json, csv, route) = honest_run(idx);
            let v = verify_run(&RunInputs {
                json: &json,
                csv: Some(&csv),
                route: Some(route.as_bytes()),
                ..Default::default()
            });
            assert!(v.passed(), "{file}\n{}", v.to_text());
            for name in ["route_complete", "route_members", "route_time", "csv_inst_fps", "constants", "config_rules", "flown_m", "privacy"] {
                assert!(
                    v.checks.iter().any(|c| c.name == name && c.ok == Some(true)),
                    "{file}: {name}\n{}",
                    v.to_text()
                );
            }
            // Plain numbers for the reader, never Rust's `Some(..)` (seen in
            // the first live run's verifier output).
            assert!(!v.to_text().contains("Some(") && !v.to_text().contains("None"), "{}", v.to_text());
            if let Some(r) = v.checks.iter().find(|c| c.name == "restore") {
                assert!(r.detail.starts_with("restore_error_m ") && r.detail.contains(" m (tolerance"), "{}", r.detail);
            }
            // The shipped route is found by hash even without the file.
            let v = verify_run(&RunInputs {
                json: &json,
                csv: Some(&csv),
                ..Default::default()
            });
            assert!(v.passed(), "{}", v.to_text());
        }
    }

    fn fails(json: &str, csv: &[u8], route: Option<&[u8]>, check: &str) {
        let v = verify_run(&RunInputs {
            json,
            csv: Some(csv),
            route,
            ..Default::default()
        });
        assert!(
            v.failures().iter().any(|c| c.name == check),
            "expected {check} to fail:\n{}",
            v.to_text()
        );
    }

    #[test]
    fn edited_metrics_are_caught_by_hash_and_by_recomputation() {
        let (json, csv, route) = honest_run(0);
        let mut doc: Value = serde_json::from_str(&json).unwrap();
        doc["avg_fps"] = serde_json::json!(doc["avg_fps"].as_f64().unwrap() + 5.0);
        let edited = doc.to_string();
        fails(&edited, &csv, Some(route.as_bytes()), "report_sha256");
        // Even with a recomputed report hash the CSV disagrees.
        doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
        fails(
            &doc.to_string(),
            &csv,
            Some(route.as_bytes()),
            "stats_recomputed",
        );
    }

    #[test]
    fn edited_new_metrics_are_caught_even_with_a_recomputed_hash() {
        let (json, csv, route) = honest_run(0);
        let base: Value = serde_json::from_str(&json).unwrap();
        for (ptr, val, check) in [
            ("/stutter_pct", serde_json::json!(5.0), "stats_recomputed"),
            ("/hitches_50ms", serde_json::json!(7), "stats_recomputed"),
            ("/p99_fps", serde_json::json!(144.0), "stats_recomputed"),
            ("/low_1pct_avg_fps", serde_json::json!(59.0), "stats_recomputed"),
            ("/top_spikes/0/x", serde_json::json!(1.0), "top_spikes"),
            ("/top_spikes/1/t_s", serde_json::json!(0.5), "top_spikes"),
            ("/cold_cache/early_spikes", serde_json::json!(3), "cold_cache"),
            ("/vram_peak_mb", serde_json::json!(1.0), "telemetry"),
            ("/telemetry/series/2/0", serde_json::json!(0.1), "telemetry"),
            ("/streaming_pauses", serde_json::json!(0), "streaming_pauses"),
            ("/longest_streaming_pause_ms", serde_json::json!(1.0), "streaming_pauses"),
        ] {
            let mut doc = base.clone();
            *doc.pointer_mut(ptr).unwrap() = val;
            doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
            fails(&doc.to_string(), &csv, Some(route.as_bytes()), check);
        }
        // Claiming a warm cache is fine only if the CSV agrees; the reverse too.
        let mut doc = base.clone();
        doc["suspected_cold_cache"] = serde_json::json!(true);
        doc["cold_cache"]["suspected"] = serde_json::json!(true);
        doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
        fails(&doc.to_string(), &csv, Some(route.as_bytes()), "cold_cache");
        // Removing the worst spike from the CSV changes stats and spikes.
        let text = String::from_utf8(csv.clone()).unwrap();
        let mut rows: Vec<String> = text.lines().map(str::to_owned).collect();
        let header = rows.iter().position(|l| l == CSV_HEADER).unwrap();
        let spike_row = header + 1 + base["top_spikes"][0]["frame_idx"].as_u64().unwrap() as usize;
        rows[spike_row] = rows[spike_row].replacen(",25.0000,", ",16.6667,", 1);
        let edited = rows.join("\n") + "\n";
        fails(&json, edited.as_bytes(), Some(route.as_bytes()), "top_spikes");
    }

    #[test]
    fn frame_generation_background_and_csv_header_are_checked() {
        let (json, csv, route) = honest_run(0);
        let v = verify_run(&RunInputs {
            json: &json,
            csv: Some(&csv),
            route: Some(route.as_bytes()),
            ..Default::default()
        });
        for name in ["frame_generation", "background", "csv_meta"] {
            assert!(
                v.checks.iter().any(|c| c.name == name && c.ok == Some(true)),
                "{name}:\n{}",
                v.to_text()
            );
        }
        let text = String::from_utf8(csv.clone()).unwrap();
        assert!(text.starts_with("# virage_csv: 1\n# frame_generation: FG:Off (presented "), "{}", &text[..200]);
        assert!(text.contains("\n# system_cleanliness: CLEAN\n"));
        let base: Value = serde_json::from_str(&json).unwrap();
        // Hashed members edited and the report hash recomputed: caught by
        // recomputation from the stored counts / series and by the CSV header.
        for (ptr, val, check) in [
            ("/frame_generation/fg_detected", serde_json::json!(true), "frame_generation"),
            ("/frame_generation/multiplier_est", serde_json::json!(2), "frame_generation"),
            ("/frame_generation/title_frames", serde_json::json!(1800), "frame_generation"),
            ("/background/cpu_other_processes_avg_pct", serde_json::json!(0.1), "background"),
            ("/background/system_cleanliness", serde_json::json!("ELEVATED_BACKGROUND_LOAD"), "background"),
        ] {
            let mut doc = base.clone();
            *doc.pointer_mut(ptr).unwrap() = val;
            doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
            fails(&doc.to_string(), &csv, Some(route.as_bytes()), check);
        }
        // A consistent rewrite of the FG member (2x claimed) disagrees with
        // the CSV header line written at the time.
        let mut doc = base.clone();
        let rows = doc["frames"].as_u64().unwrap();
        doc["frame_generation"] = FrameGenCheck::measured(rows * 2, 1, rows).to_json();
        doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
        fails(&doc.to_string(), &csv, Some(route.as_bytes()), "csv_meta");
        // The story introduction (audit MJ-2): a run claimed as flown during
        // it, or with the member removed as in a document from before it was
        // recorded, disagrees with the CSV header line written at the time.
        for edit in [Some(serde_json::json!("running")), Some(Value::Null), None] {
            let mut doc = base.clone();
            match &edit {
                Some(v) => doc["story_intro"] = v.clone(),
                None => {
                    doc.as_object_mut().unwrap().remove("story_intro");
                }
            }
            doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
            fails(&doc.to_string(), &csv, Some(route.as_bytes()), "csv_meta");
        }
        // An edited header line breaks the CSV hash and the header check.
        let edited = text.replacen("# system_cleanliness: CLEAN", "# system_cleanliness: CLEAN!", 1);
        fails(&json, edited.as_bytes(), Some(route.as_bytes()), "csv_sha256");
        fails(&json, edited.as_bytes(), Some(route.as_bytes()), "csv_meta");
        // The header lines are skipped by the row parser and read back.
        assert_eq!(parse_csv(&text).unwrap().len() as u64, rows);
        let meta = parse_csv_meta(&text);
        assert_eq!(meta.len(), 6);
        assert_eq!(meta[5], ("story_intro".to_owned(), "not_running".to_owned()));
        assert_eq!(meta[0], ("virage_csv".to_owned(), "1".to_owned()));
        assert_eq!(meta[3], ("settings_seal".to_owned(), "CUSTOM / UNRANKED".to_owned()));
        let label = base.pointer("/settings/label").and_then(Value::as_str).unwrap();
        assert!(label.starts_with("1440p | Render 1706x960 | Base:X | "), "{label}");
        assert_eq!(meta[4], ("settings_label".to_owned(), label.to_owned()));
    }

    #[test]
    fn settings_record_is_recomputed() {
        let (json, csv, route) = honest_run(0);
        let v = verify_run(&RunInputs {
            json: &json,
            csv: Some(&csv),
            route: Some(route.as_bytes()),
            ..Default::default()
        });
        let check = v.checks.iter().find(|c| c.name == "settings").unwrap();
        assert_eq!(check.ok, Some(true), "{}", v.to_text());
        assert!(check.detail.starts_with("CUSTOM / UNRANKED | 1440p | Render 1706x960 | Base:X | "), "{}", check.detail);
        let base: Value = serde_json::from_str(&json).unwrap();
        let rehash = |mut doc: Value| {
            doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
            doc.to_string()
        };
        // A seal claimed without the preset.
        let mut doc = base.clone();
        doc["settings"]["seal"] = serde_json::json!("VALIDATED \u{b7} 1440P-HIGH");
        fails(&rehash(doc), &csv, Some(route.as_bytes()), "settings");
        // The preset switched afterwards: the stored seal is not the one the
        // run earns under it (no prewarm run, so non-compliant).
        let mut doc = base.clone();
        doc["config"]["preset"] = serde_json::json!("1440p-high");
        fails(&rehash(doc), &csv, Some(route.as_bytes()), "settings");
        // A read setting edited: fingerprint and label no longer match it.
        let mut doc = base.clone();
        doc["settings"]["start"]["graphics"]["hairQuality"] = serde_json::json!("Ultra");
        fails(&rehash(doc), &csv, Some(route.as_bytes()), "settings");
        // Edited and every derived member recomputed: the JSON is
        // consistent again, the CSV header written at the time is not.
        let mut doc = base.clone();
        for side in ["start", "end"] {
            doc["settings"][side]["graphics"]["hairQuality"] = serde_json::json!("Ultra");
        }
        let rec = SettingsRecord::from_json(&doc["settings"]).unwrap();
        doc["settings"] = rec.to_json(&RunFacts::from_doc(&doc).unwrap());
        let doc = rehash(doc);
        let v = verify_run(&RunInputs {
            json: &doc,
            csv: Some(&csv),
            route: Some(route.as_bytes()),
            ..Default::default()
        });
        assert!(v.checks.iter().any(|c| c.name == "settings" && c.ok == Some(true)), "{}", v.to_text());
        fails(&doc, &csv, Some(route.as_bytes()), "csv_meta");
        // An unknown method or a missing snapshot is refused.
        let mut doc = base.clone();
        doc["settings"]["method"] = serde_json::json!("guess");
        fails(&rehash(doc), &csv, Some(route.as_bytes()), "settings");
        let mut doc = base;
        doc["settings"]["start"] = Value::Null;
        fails(&rehash(doc), &csv, Some(route.as_bytes()), "settings");
    }

    #[test]
    fn edited_or_truncated_csv_is_caught() {
        let (json, csv, route) = honest_run(0);
        let text = String::from_utf8(csv.clone()).unwrap();
        // Faster frame times: hash and statistics no longer match.
        let faster = text.replacen(",16.6667,", ",10.0000,", 50);
        fails(
            &json,
            faster.as_bytes(),
            Some(route.as_bytes()),
            "csv_sha256",
        );
        fails(
            &json,
            faster.as_bytes(),
            Some(route.as_bytes()),
            "stats_recomputed",
        );
        // Truncated run: rows missing.
        let cut: String = text.lines().take(1000).map(|l| format!("{l}\n")).collect();
        fails(&json, cut.as_bytes(), Some(route.as_bytes()), "frame_count");
        // Broken clock.
        let mut rows: Vec<String> = text.lines().map(str::to_owned).collect();
        rows[10] = rows[10].replacen(",16.6667,", ",-1.0000,", 1);
        fails(
            &json,
            rows.join("\n").as_bytes(),
            Some(route.as_bytes()),
            "csv_plausible",
        );
        assert!(parse_csv("a,b\n").is_err());
        assert!(parse_csv("frame_idx,elapsed_ms,dt_ms,inst_fps,pos_x,pos_y,pos_z,sys_pause,live\n5,1,1,1,0,0,0,0,1\n").is_err());
    }

    #[test]
    fn wrong_route_and_missing_restore_are_caught() {
        let (json, csv, route) = honest_run(0);
        // Another route file: hash mismatch and positions off the path.
        let other = SHIPPED_ROUTES[1].1;
        fails(&json, &csv, Some(other.as_bytes()), "route_sha256");
        fails(&json, &csv, Some(other.as_bytes()), "route_path");
        let mut doc: Value = serde_json::from_str(&json).unwrap();
        doc["restore_error_m"] = serde_json::json!(3.5);
        doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
        fails(&doc.to_string(), &csv, Some(route.as_bytes()), "restore");
        // Claimed complete although route time ran short.
        let mut doc: Value = serde_json::from_str(&json).unwrap();
        doc["route_time_s"] = serde_json::json!(30.0);
        doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
        fails(
            &doc.to_string(),
            &csv,
            Some(route.as_bytes()),
            "route_complete",
        );
        let v = verify_run(&RunInputs {
            json: "{",
            ..Default::default()
        });
        assert!(!v.passed());
        let official = vec!["0".repeat(64)];
        let v = verify_run(&RunInputs {
            json: &json,
            csv: Some(&csv),
            official_mod_sha256: &official,
            ..Default::default()
        });
        assert!(v.failures().iter().any(|c| c.name == "mod_sha256"));
    }

    #[test]
    fn series_summary_verification() {
        let c = Config::default();
        let runs: Vec<(String, Value)> = (1..=3)
            .map(|i| {
                (
                    format!("run_{i:02}.json"),
                    sample_report(i, 60.0 + f64::from(i), true).to_json(&c),
                )
            })
            .collect();
        let sum = series::series_summary(&runs, 3, vec!["note".into()]);
        let text = serde_json::to_string_pretty(&sum).unwrap();
        let v = verify_series(&text, &runs);
        assert!(v.passed(), "{}", v.to_text());
        let mut edited = sum.clone();
        edited["metrics"]["avg_fps"]["mean"] = serde_json::json!(99.0);
        let v = verify_series(&edited.to_string(), &runs);
        assert_eq!(v.failures().len(), 2, "{}", v.to_text());
        let mut runs2 = runs.clone();
        runs2[0].1["avg_fps"] = serde_json::json!(1.0);
        let v = verify_series(&text, &runs2);
        assert!(v.failures().iter().any(|c| c.name == "run_report_sha256"));
        // A comparability verdict edited to look clean is recomputed.
        let mut edited = sum.clone();
        edited["comparability"]["system_cleanliness"] = serde_json::json!("CLEAN");
        edited["comparability"]["frame_generation"] = serde_json::json!("FG:Off");
        edited["integrity"]["summary_sha256"] = serde_json::json!(series::summary_sha256(&edited));
        let v = verify_series(&edited.to_string(), &runs);
        let failed: Vec<&str> = v.failures().iter().map(|c| c.name).collect();
        assert_eq!(failed, vec!["comparability_recomputed"], "{}", v.to_text());
        // Notes are redacted by the writer; a path added later is rejected.
        let sum = series::series_summary(&runs, 3, vec![r"cannot read D:\Users\Bob\x".into()]);
        assert_eq!(sum["notes"][0], serde_json::json!(r"cannot read <path>\x"));
        assert!(verify_series(&sum.to_string(), &runs).passed());
        let mut edited = sum.clone();
        edited["label"] = serde_json::json!(r"C:\Users\Bob\Desktop");
        edited["integrity"]["summary_sha256"] = serde_json::json!(series::summary_sha256(&edited));
        let v = verify_series(&edited.to_string(), &runs);
        assert_eq!(
            v.failures().iter().map(|c| c.name).collect::<Vec<_>>(),
            vec!["privacy", "summary_recomputed"],
            "{}",
            v.to_text()
        );
    }

    #[test]
    fn profile_paths_are_redacted_by_the_writer_and_rejected_when_added() {
        let mut rep: RunReport = sample_report(1, 60.0, true);
        rep.notes.push(r"route file C:\Users\Alice\mods\routes\x.flight not found".into());
        rep.invalid_reason = Some(r"cannot open c:/users/alice/out".into());
        let doc = rep.to_json(&Config::default());
        assert_eq!(
            doc["notes"].as_array().unwrap().last().unwrap(),
            r"route file <path>\x.flight not found"
        );
        assert_eq!(doc["invalid_reason"], serde_json::json!("cannot open <path>/out"));
        assert!(crate::privacy::profile_paths_in(&doc).is_empty());
        assert!(crate::privacy::absolute_paths_in(&doc).is_empty());
        let txt = rep.to_txt(&Config::default());
        assert!(txt.contains(r"route file <path>\x.flight") && !txt.contains("Alice") && !txt.contains("alice"), "{txt}");
        // Added after writing: rejected even with a recomputed report hash.
        let (json, csv, route) = honest_run(0);
        let mut doc: Value = serde_json::from_str(&json).unwrap();
        doc["system"]["host_exe"] = serde_json::json!(r"C:\Users\Alice\Games\GTA6.exe");
        doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
        fails(&doc.to_string(), &csv, Some(route.as_bytes()), "privacy");
    }

    #[test]
    fn qpc_window_check_passes_for_honest_run_and_catches_tampering() {
        let (json, csv, route) = honest_run(0);
        let base: Value = serde_json::from_str(&json).unwrap();
        let frames = parse_csv(std::str::from_utf8(&csv).unwrap()).unwrap();
        let last_elapsed_ms = frames.last().unwrap().elapsed_ms;

        // Without a QPC window (all null), no `qpc_window` check is emitted.
        let v_none = verify_run(&RunInputs {
            json: &json,
            csv: Some(&csv),
            route: Some(route.as_bytes()),
            ..Default::default()
        });
        assert!(v_none.passed(), "{}", v_none.to_text());
        assert!(v_none.checks.iter().all(|c| c.name != "qpc_window"));

        // Older document without `/run/*qpc*` or `definitions.capture_qpc_window` still passes.
        let mut older = base.clone();
        for k in [
            "qpc_hz",
            "capture_start_qpc_ticks",
            "capture_end_qpc_ticks",
            "capture_start_qpc_ns",
            "capture_end_qpc_ns",
        ] {
            older["run"].as_object_mut().unwrap().remove(k);
        }
        older["definitions"].as_object_mut().unwrap().remove("capture_qpc_window");
        older["integrity"]["report_sha256"] = json!(report::report_sha256(&older));
        let v_older = verify_run(&RunInputs {
            json: &older.to_string(),
            csv: Some(&csv),
            route: Some(route.as_bytes()),
            ..Default::default()
        });
        assert!(v_older.passed(), "{}", v_older.to_text());

        // Populate a consistent QPC window above 2^53 ns.
        let hz: u64 = 10_000_000;
        let start_ticks: u64 = 90_071_992_547_413;
        let span_ticks: u64 = (last_elapsed_ms * (hz as f64) / 1000.0).round() as u64;
        let end_ticks: u64 = start_ticks + span_ticks;
        let start_ns = report::qpc_to_ns(start_ticks, hz).unwrap();
        let end_ns = report::qpc_to_ns(end_ticks, hz).unwrap();
        assert!(start_ns > (1u64 << 53));

        let mut with_qpc = base;
        with_qpc["run"]["qpc_hz"] = json!(hz);
        with_qpc["run"]["capture_start_qpc_ticks"] = json!(start_ticks);
        with_qpc["run"]["capture_end_qpc_ticks"] = json!(end_ticks);
        with_qpc["run"]["capture_start_qpc_ns"] = json!(start_ns);
        with_qpc["run"]["capture_end_qpc_ns"] = json!(end_ns);
        with_qpc["integrity"]["report_sha256"] = json!(report::report_sha256(&with_qpc));

        let v_ok = verify_run(&RunInputs {
            json: &with_qpc.to_string(),
            csv: Some(&csv),
            route: Some(route.as_bytes()),
            ..Default::default()
        });
        assert!(v_ok.passed(), "{}", v_ok.to_text());
        assert!(v_ok.checks.iter().any(|c| c.name == "qpc_window" && c.ok == Some(true)));
        assert!(!v_ok.to_text().contains("Some(") && !v_ok.to_text().contains("None"));

        // Tamper 1: 1 ns off in capture_end_qpc_ns (rehashed).
        let mut bad_ns = with_qpc.clone();
        bad_ns["run"]["capture_end_qpc_ns"] = json!(end_ns + 1);
        bad_ns["integrity"]["report_sha256"] = json!(report::report_sha256(&bad_ns));
        fails(&bad_ns.to_string(), &csv, Some(route.as_bytes()), "qpc_window");

        // Tamper 2: internally consistent QPC math, but span shifted by +5 ms vs CSV elapsed_ms.
        let shifted_end = end_ticks + 50_000;
        let mut bad_span = with_qpc.clone();
        bad_span["run"]["capture_end_qpc_ticks"] = json!(shifted_end);
        bad_span["run"]["capture_end_qpc_ns"] = json!(report::qpc_to_ns(shifted_end, hz).unwrap());
        bad_span["integrity"]["report_sha256"] = json!(report::report_sha256(&bad_span));
        let v_span = verify_run(&RunInputs {
            json: &bad_span.to_string(),
            csv: Some(&csv),
            route: Some(route.as_bytes()),
            ..Default::default()
        });
        assert_eq!(failed_checks(&v_span), ["qpc_window"], "{}", v_span.to_text());

        // Tamper 3: start_ticks > end_ticks.
        let mut reversed = with_qpc.clone();
        reversed["run"]["capture_start_qpc_ticks"] = json!(end_ticks + 1);
        reversed["run"]["capture_start_qpc_ns"] = json!(report::qpc_to_ns(end_ticks + 1, hz).unwrap());
        reversed["integrity"]["report_sha256"] = json!(report::report_sha256(&reversed));
        fails(&reversed.to_string(), &csv, Some(route.as_bytes()), "qpc_window");

        // Tamper 4: partial null when qpc_hz is set.
        let mut partial = with_qpc;
        partial["run"]["capture_end_qpc_ticks"] = Value::Null;
        partial["integrity"]["report_sha256"] = json!(report::report_sha256(&partial));
        fails(&partial.to_string(), &csv, Some(route.as_bytes()), "qpc_window");
    }

    #[test]
    fn an_older_document_keeps_its_own_background_text() {
        let (json_text, _csv, _route) = honest_run(0);
        let doc: Value = serde_json::from_str(&json_text).unwrap();
        let want = report::definitions_json();
        let docs = background::COLUMN_COUNTS.map(|n| {
            let mut d = doc.clone();
            crate::background::tests::with_columns(&mut d["background"], n);
            d["definitions"]["background"] = json!(report::background_definition(n));
            d
        });
        assert_eq!(docs[0], doc);
        // Each text describes its own rule only.
        for (i, text) in docs.iter().enumerate() {
            for (j, d) in docs.iter().enumerate() {
                assert_eq!(definitions_match(&text["definitions"], &want, d), i == j, "text {i}, document {j}");
            }
            // Without any background load any version may have written it.
            let mut none = text.clone();
            none["background"] = Value::Null;
            assert!(definitions_match(&none["definitions"], &want, &none));
            none["definitions"]["background"] = json!("some load");
            assert!(!definitions_match(&none["definitions"], &want, &none));
        }
    }

    #[test]
    fn definitions_match_checks_nested_and_grouped_members() {
        let (json_text, _csv, _route) = honest_run(0);
        let doc: Value = serde_json::from_str(&json_text).unwrap();
        let want = report::definitions_json();
        // Every definition key of the current version maps to an actual member
        // present in a fresh run document.
        for key in want.as_object().unwrap().keys() {
            assert!(
                definition_member_present(key, &doc),
                "definition key `{key}` did not match any member in a fresh run document"
            );
        }
        assert!(definitions_match(&doc["definitions"], &want, &doc));

        // Removing a nested definition (`capture_qpc_window`, `measurement_start_utc`)
        // or a grouped one (`percentiles`, `hitches`) must fail when present in `doc`.
        for key in ["capture_qpc_window", "measurement_start_utc", "percentiles", "hitches"] {
            let mut stripped = doc["definitions"].clone();
            stripped.as_object_mut().unwrap().remove(key);
            assert!(
                !definitions_match(&stripped, &want, &doc),
                "removing `{key}` from definitions must be detected"
            );
        }

        // Backward compatibility: if an older document lacks the nested QPC fields
        // AND the `capture_qpc_window` definition, `definitions_match` still accepts it.
        let mut legacy = doc.clone();
        let run_obj = legacy["run"].as_object_mut().unwrap();
        for f in [
            "qpc_hz",
            "capture_start_qpc_ticks",
            "capture_end_qpc_ticks",
            "capture_start_qpc_ns",
            "capture_end_qpc_ns",
        ] {
            run_obj.remove(f);
        }
        legacy["definitions"].as_object_mut().unwrap().remove("capture_qpc_window");
        assert!(definitions_match(&legacy["definitions"], &want, &legacy));
    }

    #[test]
    fn multi_pass_summaries_validate_and_reject_out_of_bounds_qpc_windows() {
        use crate::report::{PassSummary, QpcWindow, finish_run};
        let (_, text) = SHIPPED_ROUTES[0];
        let r = FlightRoute::parse(text).unwrap();
        let sp = ArcSpline::build(&r.waypoints).unwrap();
        let mut rep = sample_report(1, 60.0, true);
        let frames = crate::report::tests::sample_frames(60.0, false);
        let hz = 10_000_000u64;
        let start = 100_000_000u64;
        let span_ticks = (frames.last().unwrap().elapsed_ms * hz as f64 / 1000.0).round() as u64;
        rep.route = flown_route(&r, sp.total_len(), text, &Config::default());
        rep.route_time_s = frames.last().unwrap().elapsed_ms / 1000.0;
        rep.integrity.route_sha256 = rep.route.sha256.clone();
        rep.qpc_window = Some(QpcWindow {
            qpc_hz: hz,
            start_ticks: start,
            end_ticks: start + span_ticks,
        });
        rep.passes = vec![
            PassSummary {
                index: 0,
                name: "zone-1".into(),
                frames: 30,
                duration_s: 0.5,
                avg_fps: Some(60.0),
                p50_ms: Some(16.67),
                p95_ms: Some(16.67),
                p99_ms: Some(16.67),
                low_1pct_avg_fps: Some(60.0),
                qpc_window: Some(QpcWindow {
                    qpc_hz: hz,
                    start_ticks: start,
                    end_ticks: start + span_ticks / 2,
                }),
            },
            PassSummary {
                index: 1,
                name: "zone-2".into(),
                frames: 30,
                duration_s: 0.5,
                avg_fps: Some(60.0),
                p50_ms: Some(16.67),
                p95_ms: Some(16.67),
                p99_ms: Some(16.67),
                low_1pct_avg_fps: Some(60.0),
                qpc_window: Some(QpcWindow {
                    qpc_hz: hz,
                    start_ticks: start + span_ticks / 2,
                    end_ticks: start + span_ticks,
                }),
            },
        ];
        let (csv, doc) = finish_run(&mut rep, &frames, &Config::default()).unwrap();
        validate_run(&doc).unwrap();
        let json = serde_json::to_string(&doc).unwrap();
        let ok = verify_run(&RunInputs {
            json: &json,
            csv: Some(csv.as_bytes()),
            route: None,
            ..RunInputs::default()
        });
        assert!(ok.checks.iter().any(|c| c.name == "passes" && c.ok == Some(true)), "{}", ok.to_text());

        // Pass window extending outside run window must fail `passes`.
        let mut bad_doc = doc.clone();
        bad_doc["passes"][1]["capture_end_qpc_ticks"] = json!(start + span_ticks + 10_000);
        bad_doc["passes"][1]["capture_end_qpc_ns"] =
            json!(report::qpc_to_ns(start + span_ticks + 10_000, hz).unwrap());
        let bad_json = serde_json::to_string(&bad_doc).unwrap();
        let bad = verify_run(&RunInputs {
            json: &bad_json,
            csv: Some(csv.as_bytes()),
            route: None,
            ..RunInputs::default()
        });
        assert!(bad.checks.iter().any(|c| c.name == "passes" && c.ok == Some(false)), "{}", bad.to_text());

        // Partial pass QPC window (`qpc_hz: null` with non-null ticks/ns) must fail `passes`.
        let mut partial_doc = doc.clone();
        partial_doc["passes"][0]["qpc_hz"] = Value::Null;
        let partial_json = serde_json::to_string(&partial_doc).unwrap();
        let partial = verify_run(&RunInputs {
            json: &partial_json,
            csv: Some(csv.as_bytes()),
            route: None,
            ..RunInputs::default()
        });
        assert!(partial.checks.iter().any(|c| c.name == "passes" && c.ok == Some(false)), "{}", partial.to_text());

        // Empty `[t, t)` window on a non-empty pass (`frames > 0`) must fail `passes`.
        let mut empty_doc = doc.clone();
        empty_doc["passes"][0]["capture_end_qpc_ticks"] = empty_doc["passes"][0]["capture_start_qpc_ticks"].clone();
        empty_doc["passes"][0]["capture_end_qpc_ns"] = empty_doc["passes"][0]["capture_start_qpc_ns"].clone();
        let empty_json = serde_json::to_string(&empty_doc).unwrap();
        let empty = verify_run(&RunInputs {
            json: &empty_json,
            csv: Some(csv.as_bytes()),
            route: None,
            ..RunInputs::default()
        });
        assert!(empty.checks.iter().any(|c| c.name == "passes" && c.ok == Some(false)), "{}", empty.to_text());

        // Mismatched `pass.qpc_hz != run.qpc_hz` must fail `passes`.
        let mut hz_doc = doc.clone();
        let other_hz = hz / 2;
        hz_doc["passes"][0]["qpc_hz"] = json!(other_hz);
        hz_doc["passes"][0]["capture_start_qpc_ns"] = json!(report::qpc_to_ns(start, other_hz).unwrap());
        hz_doc["passes"][0]["capture_end_qpc_ns"] = json!(report::qpc_to_ns(start + span_ticks / 2, other_hz).unwrap());
        let hz_json = serde_json::to_string(&hz_doc).unwrap();
        let hz_chk = verify_run(&RunInputs {
            json: &hz_json,
            csv: Some(csv.as_bytes()),
            route: None,
            ..RunInputs::default()
        });
        assert!(hz_chk.checks.iter().any(|c| c.name == "passes" && c.ok == Some(false)), "{}", hz_chk.to_text());
    }

    #[test]
    fn check_snapshots_rejects_non_regular_file_entries() {
        let dir = std::env::temp_dir().join(format!("bf-snap-nonfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("run_01_snap_01.png")).unwrap();

        let (raw_json, csv, route) = honest_run(0);
        let mut doc: Value = serde_json::from_str(&raw_json).unwrap();
        doc["snapshots"] = json!({
            "enabled": true,
            "status": "ok",
            "items": [{
                "pose_index": 0,
                "t_s": 0.0,
                "file": "run_01_snap_01.png",
                "width": 32,
                "height": 18,
                "sha256": "0".repeat(64)
            }]
        });
        doc["integrity"]["report_sha256"] = json!(report::report_sha256(&doc));
        let json = serde_json::to_string(&doc).unwrap();
        let chk = verify_run(&RunInputs {
            json: &json,
            csv: Some(&csv),
            route: Some(route.as_bytes()),
            snapshot_dir: Some(&dir),
            ..RunInputs::default()
        });
        assert!(
            chk.checks.iter().any(|c| c.name == "snapshots" && c.ok == Some(false) && c.detail.contains("not a regular file")),
            "{}",
            chk.to_text()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Rewrites an honest run document + CSV into a genuine BenchFlight 0.1.0
    /// legacy artifact (`schema: "benchflight.run"`, `mod.name: "BenchFlight"`,
    /// `mod.version: "0.1.0"`, `# benchflight_csv: 1`, `benchflight.run.v1\n` hash).
    fn legacy_benchflight_0_1_run(idx: u32) -> (Value, Vec<u8>, &'static str) {
        let (raw_json, raw_csv, route) = honest_run(0);
        let mut doc: Value = serde_json::from_str(&raw_json).unwrap();
        let csv_text = String::from_utf8(raw_csv)
            .unwrap()
            .replacen("# virage_csv: 1\n", "# benchflight_csv: 1\n", 1);
        let csv_bytes = csv_text.into_bytes();
        doc["schema"] = json!(report::LEGACY_RUN_SCHEMA);
        doc["mod"] = json!({ "name": report::LEGACY_MOD_NAME, "version": "0.1.0" });
        doc["run"]["index"] = json!(idx);
        doc["run"]["of"] = json!(2);
        doc["run"]["measurement_start_utc"] = json!(format!("2026-12-13T12:0{idx}:00.000Z"));
        if let Some(bg) = doc.get_mut("background").and_then(Value::as_object_mut) {
            bg.insert("excluded".into(), json!("the title's process (with BenchFlight inside it)"));
        }
        doc["integrity"]["csv_sha256"] = json!(sha256_hex(&csv_bytes));
        // Hash explicitly with the legacy `benchflight.run.v1\n` domain prefix.
        assert!(report::canonical_report(&doc).starts_with("benchflight.run.v1\n"));
        doc["integrity"]["report_sha256"] = json!(report::report_sha256(&doc));
        (doc, csv_bytes, route)
    }

    #[test]
    fn legacy_benchflight_0_1_run_series_compare_and_report_verify_cleanly() {
        let (doc1, csv1, route) = legacy_benchflight_0_1_run(1);
        let (doc2, csv2, _) = legacy_benchflight_0_1_run(2);

        // 1. Verifier accepts legacy `benchflight.run` v1 + `BenchFlight 0.1.0` + `# benchflight_csv: 1`.
        for (doc, csv) in [(&doc1, &csv1), (&doc2, &csv2)] {
            let text = serde_json::to_string_pretty(doc).unwrap();
            let v = verify_run(&RunInputs {
                json: &text,
                csv: Some(csv),
                route: Some(route.as_bytes()),
                ..Default::default()
            });
            assert!(v.passed(), "{}", v.to_text());
            assert!(
                v.checks.iter().any(|c| c.name == "schema" && c.ok == Some(true) && c.detail.contains("legacy schema")),
                "{}",
                v.to_text()
            );
            assert!(
                v.checks.iter().any(|c| c.name == "constants" && c.ok.is_none() && c.detail.contains("BenchFlight 0.1.0")),
                "{}",
                v.to_text()
            );
        }

        // Cross-schema tamper: flipping schema without re-hashing fails `report_sha256`.
        let mut flipped = doc1.clone();
        flipped["schema"] = json!(report::RUN_SCHEMA);
        let vf = verify_run(&RunInputs {
            json: &flipped.to_string(),
            csv: Some(&csv1),
            route: Some(route.as_bytes()),
            ..Default::default()
        });
        assert!(vf.failures().iter().any(|c| c.name == "report_sha256"), "{}", vf.to_text());

        // Mismatched `(schema, mod.name)` cross-products must fail even when re-hashed.
        for (bad_schema, bad_name, bad_ver) in [
            (report::LEGACY_RUN_SCHEMA, report::MOD_NAME, env!("CARGO_PKG_VERSION")),
            (report::RUN_SCHEMA, report::LEGACY_MOD_NAME, "0.1.0"),
            (report::RUN_SCHEMA, report::LEGACY_MOD_NAME, env!("CARGO_PKG_VERSION")),
        ] {
            let mut mixed = doc1.clone();
            mixed["schema"] = json!(bad_schema);
            mixed["mod"] = json!({ "name": bad_name, "version": bad_ver });
            mixed["integrity"]["report_sha256"] = json!(report::report_sha256(&mixed));
            assert!(validate_run(&mixed).is_err(), "{bad_schema} + {bad_name} {bad_ver}");
            let vm = verify_run(&RunInputs {
                json: &mixed.to_string(),
                csv: Some(&csv1),
                route: Some(route.as_bytes()),
                ..Default::default()
            });
            assert!(
                vm.failures().iter().any(|c| c.name == "schema"),
                "{bad_schema} + {bad_name} {bad_ver}:\n{}",
                vm.to_text()
            );
        }

        // 2. Legacy `benchflight.series` summary (`benchflight.series.v1\n` hash) passes `verify_series`.
        let legacy_runs = vec![
            ("run_01.json".to_owned(), doc1.clone()),
            ("run_02.json".to_owned(), doc2.clone()),
        ];
        let mut legacy_sum = series::series_summary(&legacy_runs, 2, Vec::new());
        legacy_sum["schema"] = json!(series::LEGACY_SERIES_SCHEMA);
        legacy_sum["mod"] = json!({ "name": report::LEGACY_MOD_NAME, "version": "0.1.0" });
        legacy_sum["integrity"]["summary_sha256"] = json!(series::summary_sha256(&legacy_sum));
        let vs = verify_series(&serde_json::to_string_pretty(&legacy_sum).unwrap(), &legacy_runs);
        assert!(vs.passed(), "{}", vs.to_text());
        assert!(
            vs.checks.iter().any(|c| c.name == "schema" && c.ok.is_none() && c.detail.contains("legacy schema")),
            "{}",
            vs.to_text()
        );

        // Cross-schema tamper on `series_summary.json` fails `summary_sha256`, and
        // mismatched `(schema, mod.name)` cross-products fail `summary_recomputed`.
        let mut flipped_sum = legacy_sum.clone();
        flipped_sum["schema"] = json!(series::SERIES_SCHEMA);
        let vs_flip = verify_series(&flipped_sum.to_string(), &legacy_runs);
        assert!(vs_flip.failures().iter().any(|c| c.name == "summary_sha256"), "{}", vs_flip.to_text());
        for (bad_schema, bad_name) in [
            (series::LEGACY_SERIES_SCHEMA, report::MOD_NAME),
            (series::SERIES_SCHEMA, report::LEGACY_MOD_NAME),
        ] {
            let mut mixed_sum = legacy_sum.clone();
            mixed_sum["schema"] = json!(bad_schema);
            mixed_sum["mod"]["name"] = json!(bad_name);
            mixed_sum["integrity"]["summary_sha256"] = json!(series::summary_sha256(&mixed_sum));
            let vs_mix = verify_series(&mixed_sum.to_string(), &legacy_runs);
            assert!(
                vs_mix.failures().iter().any(|c| c.name == "summary_recomputed"),
                "{bad_schema} + {bad_name}:\n{}",
                vs_mix.to_text()
            );
        }

        // 3. New VIrage 1.0.0 runs compare cleanly against legacy BenchFlight 0.1.0 runs and render report.html.
        let (v1_json, v1_csv, _) = honest_run(0);
        let v1_doc: Value = serde_json::from_str(&v1_json).unwrap();
        assert_eq!(v1_doc["schema"], json!("virage.run"));
        assert_eq!(v1_doc["mod"]["name"], json!("VIrage"));
        assert_eq!(v1_doc["mod"]["version"], json!("1.0.0"));
        assert!(report::canonical_report(&v1_doc).starts_with("virage.run.v1\n"));

        let new_runs = vec![
            ("run_01.json".to_owned(), v1_doc.clone()),
            ("run_02.json".to_owned(), v1_doc.clone()),
        ];
        let new_sum = series::series_summary(&new_runs, 2, Vec::new());
        assert_eq!(new_sum["schema"], json!("virage.series"));
        assert_eq!(new_sum["mod"]["name"], json!("VIrage"));
        assert_eq!(new_sum["mod"]["version"], json!("1.0.0"));
        assert!(series::is_series_schema(series::SERIES_SCHEMA) && series::is_series_schema(series::LEGACY_SERIES_SCHEMA));
        assert!(series::is_compare_schema(series::COMPARE_SCHEMA) && series::is_compare_schema(series::LEGACY_COMPARE_SCHEMA));
        let cmp = series::compare(&legacy_sum, &new_sum);
        assert_eq!(cmp["schema"], json!("virage.compare"));
        assert_eq!(cmp["comparable"], json!(true));

        let report_runs = vec![
            crate::html::ReportRun {
                group: "BenchFlight-0.1".into(),
                file: "run_01.json".into(),
                doc: doc1,
                frames: parse_csv(std::str::from_utf8(&csv1).unwrap()).unwrap(),
                verified: Some(true),
                collectors: Vec::new(),
            },
            crate::html::ReportRun {
                group: "VIrage-1.0".into(),
                file: "run_01.json".into(),
                doc: v1_doc,
                frames: parse_csv(std::str::from_utf8(&v1_csv).unwrap()).unwrap(),
                verified: Some(true),
                collectors: Vec::new(),
            },
        ];
        let html = crate::html::render_checked(
            &report_runs,
            &[
                crate::html::SideCheck { group: "BenchFlight-0.1".into(), problems: Vec::new() },
                crate::html::SideCheck { group: "VIrage-1.0".into(), problems: Vec::new() },
            ],
            "2026-12-23T09:00:00Z",
        )
        .unwrap();
        assert!(html.contains("BenchFlight-0.1") && html.contains("VIrage-1.0"));
        let open = r#"<script type="application/json" id="bf-data">"#;
        let start = html.find(open).unwrap() + open.len();
        let end = start + html[start..].find("</script>").unwrap();
        let embedded: Value = serde_json::from_str(&html[start..end]).unwrap();
        assert_eq!(
            embedded["groups"][1]["settings_vs_a"]["verdict"],
            json!(crate::settings::FAIR_MATCH),
            "settings cfg# must match across BenchFlight 0.1 and VIrage 1.0"
        );
    }

    #[test]
    fn virage_0_7_runner_document_is_rejected_cleanly_by_run_verifier() {
        // A VIrage 0.7 launch document (`runs/<id>/run.json`, schema 2, DXGI Present
        // capture) is not a v1 native-engine run document and must fail schema checks
        // cleanly without panicking (docs/results.md).
        let v07_doc = json!({
            "schema": 2,
            "id": "20261214T120000Z-victory-jason-house",
            "status": "complete",
            "requested_seconds": 60,
            "frame_source": "virage.dll DXGI Present/Present1 vtable, dominant swap chain",
            "save_mode": "direct",
            "track": { "name": "jason-house", "sha256": "a".repeat(64) },
            "passes": [
                { "index": 1, "name": "jason-house", "status": "complete", "summary": { "fps_mean": 58.2 } }
            ]
        });
        let text = serde_json::to_string_pretty(&v07_doc).unwrap();
        let v = verify_run(&RunInputs {
            json: &text,
            ..Default::default()
        });
        assert!(!v.passed());
        let schema_check = v.checks.iter().find(|c| c.name == "schema").unwrap();
        assert_eq!(schema_check.ok, Some(false));
        assert!(
            schema_check.detail.contains("virage.run (or legacy benchflight.run)"),
            "{}",
            schema_check.detail
        );
    }
}
