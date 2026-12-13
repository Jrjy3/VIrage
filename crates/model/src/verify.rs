// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline verification of BenchFlight results (`BenchFlightRunner verify`).
//!
//! What it proves: the JSON metrics (statistics, both low definitions,
//! stutter, hitches, top spikes, cold-cache flag) are exactly what the CSV
//! rows give, the memory peaks are the maxima of the recorded telemetry, the
//! CSV is a complete, monotonic recording of the declared route, the run
//! covered the whole route, the player came back, and no hashed member was
//! edited afterwards without recomputing the hashes.
//!
//! Not provable from the files: warm-up frames (not in the CSV; their spike
//! count is taken from the JSON) and the telemetry samples themselves.
//!
//! What it cannot prove on its own: that nobody re-ran the computation on
//! fabricated frame times. All hashes are public and recomputable (no secret
//! keys - this is open source); trust comes from comparing `mod_sha256` with
//! the official GitHub release hashes and from trusted testers.

use serde_json::Value;

use crate::analysis;
use crate::background;
use crate::framegen::FrameGenCheck;
use crate::report::{self, CSV_HEADER, FrameSample, canonical_report, sha256_hex, validate_run};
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
    fn add(&mut self, name: &'static str, ok: bool, detail: impl Into<String>) {
        self.checks.push(Check {
            name,
            ok: Some(ok),
            detail: detail.into(),
        });
    }

    fn info(&mut self, name: &'static str, detail: impl Into<String>) {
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

/// Inputs of one run check. Missing optional files are reported, not fatal,
/// except the CSV for a run that claims frames.
#[derive(Clone, Debug, Default)]
pub struct RunInputs<'a> {
    pub json: &'a str,
    pub csv: Option<&'a [u8]>,
    pub route: Option<&'a [u8]>,
    /// Official `BenchFlight.asi` hashes (e.g. from the GitHub release).
    pub official_mod_sha256: &'a [String],
    pub restore_tolerance_m: Option<f64>,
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

fn metric_eq(doc: &Value, key: &str, digits: i32, recomputed: f64) -> bool {
    let f = 10f64.powi(digits);
    let want = (recomputed * f).round() / f;
    doc.get(key)
        .and_then(Value::as_f64)
        .is_some_and(|v| (v - want).abs() <= 1e-9 * want.abs().max(1.0))
}

/// No string of the document may name a Windows profile path (the writer
/// redacts them before hashing, so one here was added or edited later).
fn privacy_check(v: &mut Verification, doc: &Value) {
    let found = crate::privacy::profile_paths_in(doc);
    if found.is_empty() {
        v.add("privacy", true, "no profile path in any string");
    } else {
        v.add("privacy", false, format!("profile path with an account name at {}", found.join(", ")));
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
    match validate_run(&doc) {
        Ok(()) => v.add("schema", true, "benchflight.run v1"),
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
            "custom route (not shipped with this BenchFlight version)".to_owned(),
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

    check_settings(&mut v, &doc);

    // ---- CSV ----
    let frames_claimed = doc.get("frames").and_then(Value::as_u64).unwrap_or(0);
    let Some(csv) = inp.csv else {
        v.add("csv", frames_claimed == 0, "run_NN.csv missing");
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

    // Statistics recomputed from the CSV.
    let dts: Vec<f64> = frames.iter().map(|f| f.dt_ms).collect();
    match stats::compute(&dts) {
        Some(s) => {
            let checks: [(&str, i32, f64); 17] = [
                ("duration_s", 4, s.duration_s),
                ("avg_fps", 3, s.avg_fps),
                ("native_engine_fps", 3, s.avg_fps),
                ("avg_ms", 4, s.avg_ms),
                ("best_ms", 4, s.best_ms),
                ("p50_ms", 4, s.p50_ms),
                ("p95_ms", 4, s.p95_ms),
                ("p99_ms", 4, s.p99_ms),
                ("p99_9_ms", 4, s.p99_9_ms),
                ("worst_ms", 4, s.worst_ms),
                ("low_1pct_avg_fps", 3, s.low_1pct_avg_fps),
                ("low_0_1pct_avg_fps", 3, s.low_0_1pct_avg_fps),
                ("p99_fps", 3, s.p99_fps),
                ("p99_9_fps", 3, s.p99_9_fps),
                ("delta_p95_ms", 4, s.delta_p95_ms),
                ("stutter_pct", 4, s.stutter_pct),
                ("frames", 0, s.frames as f64),
            ];
            let counts: [(&str, usize); 4] = [
                ("stutter_frames", s.stutter_frames),
                ("hitches_50ms", s.hitches_50ms),
                ("hitches_100ms", s.hitches_100ms),
                ("hitches_250ms", s.hitches_250ms),
            ];
            let mut bad: Vec<String> = checks
                .iter()
                .filter(|(k, d, x)| !metric_eq(&doc, k, *d, *x))
                .map(|(k, _, x)| format!("{k}: json {} vs csv {x:.4}", doc[*k]))
                .collect();
            bad.extend(
                counts
                    .iter()
                    .filter(|(k, n)| doc[*k].as_u64() != Some(*n as u64))
                    .map(|(k, n)| format!("{k}: json {} vs csv {n}", doc[*k])),
            );
            v.add(
                "stats_recomputed",
                bad.is_empty(),
                if bad.is_empty() {
                    format!("all {} metrics match the CSV", checks.len() + counts.len())
                } else {
                    bad.join("; ")
                },
            );
        }
        None => v.add(
            "stats_recomputed",
            frames_claimed == 0 && doc["avg_fps"].is_null(),
            "no frames",
        ),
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
                .map(|(k, p)| format!("{k}: json {} vs series {p:?}", doc[*k]))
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

    // Route coverage: positions on the spline, moving forward, reaching the end.
    let valid = doc["valid"] == Value::Bool(true);
    if let Some(r) = &route {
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

    // A valid run covers the declared duration and returns the player.
    if valid {
        let dur = doc["duration_s"].as_f64().unwrap_or(0.0);
        v.add(
            "duration",
            frames_claimed > 0 && dur > 0.0,
            format!("{dur:.3} s measured"),
        );
        if doc.pointer("/route/mode").and_then(Value::as_str) == Some("player_flight") {
            let tol = inp.restore_tolerance_m.unwrap_or(RESTORE_TOLERANCE_M);
            let err = doc["restore_error_m"].as_f64();
            let ok = err.is_some_and(|e| e <= tol)
                && doc.pointer("/restore/player") == Some(&Value::Bool(true));
            v.add(
                "restore",
                ok,
                format!("restore_error_m {err:?} (tolerance {tol} m)"),
            );
        }
    }
    v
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

/// Recomputes `series_summary.json` from its run documents and checks the
/// stored aggregates, the per-run report hashes and the summary hash.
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
    let planned = sum["runs_planned"].as_u64().unwrap_or(0) as u32;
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
    for (file, doc) in runs {
        let ok = doc
            .pointer("/integrity/report_sha256")
            .and_then(Value::as_str)
            == Some(report::report_sha256(doc).as_str());
        v.add("run_report_sha256", ok, file.clone());
    }
    // A measured run that names its prewarm run: that prewarm document is
    // part of the series, with the referenced hash, validity and settings.
    for (file, doc) in runs {
        let Some(p) = doc.pointer("/settings/prewarm").and_then(PrewarmRef::from_json) else {
            continue;
        };
        let found = runs.iter().any(|(_, d)| {
            d.get("is_warmup_run") == Some(&Value::Bool(true))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::report::tests::sample_report;
    use crate::report::{RunReport, finish_run};
    use crate::route::FlightRoute;

    /// A complete, honest run of a shipped route, as the `.asi` writes it.
    fn honest_run(route_file: usize) -> (String, Vec<u8>, &'static str) {
        let (_, text) = SHIPPED_ROUTES[route_file];
        let r = FlightRoute::parse(text).unwrap();
        let sp = ArcSpline::build(&r.waypoints).unwrap();
        let v = r.speed_mps(sp.total_len());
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
            let s = (v * route_t.min(r.duration_s)).min(sp.total_len());
            frames.push(FrameSample {
                elapsed_ms: t,
                dt_ms: dt,
                pos: sp.sample_pos(s),
                sys_pause: if stall { 2 } else { 0 },
                live: !stall,
            });
            i += 1;
        }
        let mut rep: RunReport = sample_report(1, 60.0, true);
        rep.telemetry.samples.truncate(10);
        rep.route.name = r.name.clone();
        rep.route.mode = if r.player_flight {
            "player_flight".into()
        } else {
            "camera".into()
        };
        rep.route.duration_s = r.duration_s;
        rep.route.sha256 = sha256_hex(text.as_bytes());
        rep.route_time_s = route_t;
        rep.integrity.route_sha256 = rep.route.sha256.clone();
        // Measured like the .asi does: one present per title frame, and a
        // clean machine.
        let n = frames.len() as u64;
        rep.frame_generation = FrameGenCheck::measured(n - 2, 1, n);
        rep.background = Some(crate::background::tests::sample_load(2.1, Some(400.0)));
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
            assert!(
                v.checks
                    .iter()
                    .any(|c| c.name == "route_complete" && c.ok == Some(true))
            );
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
        assert!(text.starts_with("# benchflight_csv: 1\n# frame_generation: FG:Off (presented "), "{}", &text[..200]);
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
        // An edited header line breaks the CSV hash and the header check.
        let edited = text.replacen("# system_cleanliness: CLEAN", "# system_cleanliness: CLEAN!", 1);
        fails(&json, edited.as_bytes(), Some(route.as_bytes()), "csv_sha256");
        fails(&json, edited.as_bytes(), Some(route.as_bytes()), "csv_meta");
        // The header lines are skipped by the row parser and read back.
        assert_eq!(parse_csv(&text).unwrap().len() as u64, rows);
        let meta = parse_csv_meta(&text);
        assert_eq!(meta.len(), 5);
        assert_eq!(meta[0], ("benchflight_csv".to_owned(), "1".to_owned()));
        assert_eq!(meta[3], ("settings_seal".to_owned(), "CUSTOM / UNRANKED".to_owned()));
        let label = base.pointer("/settings/label").and_then(Value::as_str).unwrap();
        assert!(label.starts_with("1440p | Render 1706x960 | Base:X | "), "{label}");
        assert_eq!(meta[4], ("settings_fingerprint".to_owned(), label.to_owned()));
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
        assert_eq!(sum["notes"][0], serde_json::json!(r"cannot read D:\Users\<user>\x"));
        assert!(verify_series(&sum.to_string(), &runs).passed());
        let mut edited = sum.clone();
        edited["label"] = serde_json::json!(r"C:\Users\Bob\Desktop");
        edited["integrity"]["summary_sha256"] = serde_json::json!(series::summary_sha256(&edited));
        let v = verify_series(&edited.to_string(), &runs);
        assert_eq!(
            v.failures().iter().map(|c| c.name).collect::<Vec<_>>(),
            vec!["privacy"],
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
            r"route file C:\Users\<user>\mods\routes\x.flight not found"
        );
        assert_eq!(doc["invalid_reason"], serde_json::json!("cannot open c:/users/<user>/out"));
        assert!(crate::privacy::profile_paths_in(&doc).is_empty());
        let txt = rep.to_txt(&Config::default());
        assert!(txt.contains(r"C:\Users\<user>\mods") && !txt.contains("Alice") && !txt.contains("alice"), "{txt}");
        // Added after writing: rejected even with a recomputed report hash.
        let (json, csv, route) = honest_run(0);
        let mut doc: Value = serde_json::from_str(&json).unwrap();
        doc["system"]["host_exe"] = serde_json::json!(r"C:\Users\Alice\Games\GTA6.exe");
        doc["integrity"]["report_sha256"] = serde_json::json!(report::report_sha256(&doc));
        fails(&doc.to_string(), &csv, Some(route.as_bytes()), "privacy");
    }
}
