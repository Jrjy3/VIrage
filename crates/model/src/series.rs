// SPDX-License-Identifier: GPL-3.0-or-later
//! Multi-run series: `series_summary.json` / `series_summary.txt`, and the
//! A/B comparison of two series used by the runner.
//!
//! Aggregates are taken over *valid* runs only; invalid runs are listed with
//! their reason. Run-to-run noise is reported two ways:
//! - `cv_pct`: sample standard deviation / mean * 100,
//! - `spread_pct`: (max - min) / mean * 100.
//!
//! An A/B difference is flagged `beyond_noise` only when it is larger than
//! the bigger `spread_pct` of the two series. When A's mean is zero (e.g. no
//! hitches at all), the relative delta is undefined (`null`) and the
//! difference counts as beyond noise only if the min..max ranges of A and B
//! do not overlap.
//!
//! `warnings` are generated from the run documents (mixed routes, hosts,
//! labels or builds, suspected cold caches, frame generation that differs
//! between runs, runs with elevated background load) and recomputed by the
//! verifier, like `comparability`; `notes` are free-form text from the
//! caller.

use serde_json::{Value, json};

pub const SERIES_SCHEMA: &str = "benchflight.series";
pub const COMPARE_SCHEMA: &str = "benchflight.compare";

/// Aggregated metrics and whether a higher value is better.
pub const METRICS: &[(&str, bool)] = &[
    ("avg_fps", true),
    ("low_1pct_avg_fps", true),
    ("low_0_1pct_avg_fps", true),
    ("p99_fps", true),
    ("p99_9_fps", true),
    ("p50_ms", false),
    ("p95_ms", false),
    ("p99_ms", false),
    ("p99_9_ms", false),
    ("worst_ms", false),
    ("delta_p95_ms", false),
    ("stutter_pct", false),
    ("hitches_50ms", false),
    ("hitches_100ms", false),
    ("hitches_250ms", false),
    ("vram_peak_mb", false),
    ("shared_vram_peak_mb", false),
    ("process_ram_peak_mb", false),
    ("commit_peak_mb", false),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Summary {
    pub n: usize,
    pub mean: f64,
    pub median: f64,
    pub min: f64,
    pub max: f64,
    pub stddev: f64,
    pub cv_pct: f64,
    pub spread_pct: f64,
}

pub fn summarize(values: &[f64]) -> Option<Summary> {
    if values.is_empty() || values.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let n = values.len();
    let mean = values.iter().sum::<f64>() / n as f64;
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let median = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    };
    let stddev = if n > 1 {
        (values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1) as f64).sqrt()
    } else {
        0.0
    };
    let rel = |v: f64| {
        if mean.abs() > f64::EPSILON {
            v / mean.abs() * 100.0
        } else {
            0.0
        }
    };
    Some(Summary {
        n,
        mean,
        median,
        min: sorted[0],
        max: sorted[n - 1],
        stddev,
        cv_pct: rel(stddev),
        spread_pct: rel(sorted[n - 1] - sorted[0]),
    })
}

fn r(v: f64, d: i32) -> f64 {
    let f = 10f64.powi(d);
    (v * f).round() / f
}

fn summary_json(s: &Summary) -> Value {
    json!({
        "n": s.n,
        "mean": r(s.mean, 4),
        "median": r(s.median, 4),
        "min": r(s.min, 4),
        "max": r(s.max, 4),
        "stddev": r(s.stddev, 4),
        "cv_pct": r(s.cv_pct, 3),
        "spread_pct": r(s.spread_pct, 3),
    })
}

/// `FG:Off`, `FG:x2` or `FG:?` (not measured or unavailable).
fn fg_short(doc: &Value) -> String {
    doc.get("frame_generation")
        .and_then(crate::framegen::FrameGenCheck::from_json)
        .map_or_else(|| "FG:?".to_owned(), |f| f.short())
}

/// `CLEAN` / `ELEVATED_BACKGROUND_LOAD`, `None` when not sampled.
fn cleanliness(doc: &Value) -> Option<&str> {
    doc.pointer("/background/system_cleanliness").and_then(Value::as_str)
}

/// What makes the measured runs comparable with each other: one frame
/// generation state and a clean machine in every run.
fn comparability(runs: &[&(String, Value)]) -> Value {
    let mut fg: Vec<String> = runs.iter().map(|(_, d)| fg_short(d)).collect();
    fg.sort();
    fg.dedup();
    let elevated: Vec<u64> = runs
        .iter()
        .filter(|(_, d)| cleanliness(d) == Some(crate::background::ELEVATED))
        .map(|(_, d)| d.pointer("/run/index").and_then(Value::as_u64).unwrap_or(0))
        .collect();
    let sampled = runs.iter().filter(|(_, d)| cleanliness(d).is_some()).count();
    let clean = if !elevated.is_empty() {
        crate::background::ELEVATED
    } else if sampled == 0 {
        "NOT_SAMPLED"
    } else if sampled < runs.len() {
        "INCOMPLETE"
    } else {
        crate::background::CLEAN
    };
    json!({
        "frame_generation": match fg.as_slice() {
            [] => "FG:?".to_owned(),
            [one] => one.clone(),
            _ => "MIXED".to_owned(),
        },
        "system_cleanliness": clean,
        "background_sampled_runs": sampled,
        "elevated_runs": elevated,
    })
}

fn s(doc: &Value, ptr: &str) -> String {
    doc.pointer(ptr)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Builds `series_summary.json` from `(file name, run document)` pairs.
/// A prewarm run (`"is_warmup_run": true`) is listed under `prewarm` and is
/// never part of the runs, aggregates or warnings.
pub fn series_summary(runs: &[(String, Value)], runs_planned: u32, notes: Vec<String>) -> Value {
    let is_prewarm = |d: &Value| d.get("is_warmup_run") == Some(&Value::Bool(true));
    let prewarm = runs.iter().find(|(_, d)| is_prewarm(d)).map(|(file, d)| {
        json!({
            "file": file,
            "valid": d.get("valid"),
            "invalid_reason": d.get("invalid_reason"),
            "avg_fps": d.get("avg_fps"),
            "hitches_250ms": d.get("hitches_250ms"),
            "suspected_cold_cache": d.get("suspected_cold_cache"),
            "report_sha256": d.pointer("/integrity/report_sha256"),
        })
    });
    let mut sorted: Vec<&(String, Value)> = runs.iter().filter(|(_, d)| !is_prewarm(d)).collect();
    sorted.sort_by_key(|(_, d)| {
        d.pointer("/run/index")
            .and_then(Value::as_u64)
            .unwrap_or(u64::MAX)
    });
    let valid: Vec<&Value> = sorted
        .iter()
        .map(|(_, d)| d)
        .filter(|d| d.get("valid") == Some(&Value::Bool(true)))
        .collect();
    let first = sorted.first().map(|(_, d)| d);
    let mut warnings: Vec<String> = Vec::new();
    for (what, ptr) in [
        ("route file (sha256)", "/route/sha256"),
        ("host executable", "/system/host_exe"),
        ("label", "/run/label"),
        ("title build", "/build/title_build"),
    ] {
        let mut seen: Vec<String> = sorted.iter().map(|(_, d)| s(d, ptr)).collect();
        seen.dedup();
        seen.sort();
        seen.dedup();
        if seen.len() > 1 {
            warnings.push(format!("runs differ in {what}: {}", seen.join(", ")));
        }
    }
    let mut fg: Vec<String> = sorted.iter().map(|(_, d)| fg_short(d)).collect();
    fg.sort();
    fg.dedup();
    if fg.len() > 1 {
        warnings.push(format!("runs differ in frame generation: {}", fg.join(", ")));
    }
    for (_, d) in &sorted {
        if cleanliness(d) == Some(crate::background::ELEVATED) {
            warnings.push(format!(
                "run {}: {}; other processes loaded the machine during the measurement",
                d.pointer("/run/index").and_then(Value::as_u64).unwrap_or(0),
                d.get("background").map_or_else(|| "n/a".to_owned(), crate::background::verdict_from_json),
            ));
        }
    }
    for (_, d) in &sorted {
        if d.get("suspected_cold_cache") == Some(&Value::Bool(true)) {
            warnings.push(format!(
                "run {}: suspected cold cache ({} early + {} warm-up compile spikes > 250 ms); repeat or discard this run",
                d.pointer("/run/index").and_then(Value::as_u64).unwrap_or(0),
                d.pointer("/cold_cache/early_spikes").and_then(Value::as_u64).unwrap_or(0),
                d.pointer("/cold_cache/warmup_spikes").and_then(Value::as_u64).unwrap_or(0),
            ));
        }
    }
    let mut metrics = serde_json::Map::new();
    for (name, _) in METRICS {
        let vals: Vec<f64> = valid
            .iter()
            .filter_map(|d| d.get(*name).and_then(Value::as_f64))
            .collect();
        metrics.insert(
            (*name).to_owned(),
            summarize(&vals)
                .filter(|_| vals.len() == valid.len())
                .map_or(Value::Null, |x| summary_json(&x)),
        );
    }
    let rows: Vec<Value> = sorted
        .iter()
        .map(|(file, d)| {
            json!({
                "index": d.pointer("/run/index"),
                "file": file,
                "valid": d.get("valid"),
                "invalid_reason": d.get("invalid_reason"),
                "avg_fps": d.get("avg_fps"),
                "low_1pct_avg_fps": d.get("low_1pct_avg_fps"),
                "p99_fps": d.get("p99_fps"),
                "p99_ms": d.get("p99_ms"),
                "stutter_pct": d.get("stutter_pct"),
                "hitches_250ms": d.get("hitches_250ms"),
                "vram_peak_mb": d.get("vram_peak_mb"),
                "suspected_cold_cache": d.get("suspected_cold_cache"),
                "streaming_pauses": d.get("streaming_pauses"),
                "restore_error_m": d.get("restore_error_m"),
                "frame_generation": fg_short(d),
                "system_cleanliness": cleanliness(d),
            })
        })
        .collect();
    let completed = sorted.len();
    let hashes: Vec<Value> = sorted
        .iter()
        .map(|(file, d)| json!({ "file": file, "report_sha256": d.pointer("/integrity/report_sha256") }))
        .collect();
    let mut doc = json!({
        "schema": SERIES_SCHEMA,
        "schema_version": 1,
        "mod": { "name": "BenchFlight", "version": crate::MOD_VERSION },
        "series_id": first.map_or(String::new(), |d| s(d, "/run/series_id")),
        "label": first.map_or(String::new(), |d| s(d, "/run/label")),
        "route": {
            "name": first.map_or(String::new(), |d| s(d, "/route/name")),
            "sha256": first.map_or(String::new(), |d| s(d, "/route/sha256")),
            "mode": first.map_or(String::new(), |d| s(d, "/route/mode")),
        },
        "host_exe": first.map_or(String::new(), |d| s(d, "/system/host_exe")),
        "runs_planned": runs_planned,
        "runs_completed": completed,
        "runs_valid": valid.len(),
        "runs": rows,
        "prewarm": prewarm,
        "metrics": metrics,
        "comparability": comparability(&sorted),
        "warnings": warnings,
        "notes": notes,
        "integrity": { "runs": hashes, "summary_sha256": "" },
    });
    crate::privacy::redact_json(&mut doc);
    doc["integrity"]["summary_sha256"] = json!(summary_sha256(&doc));
    doc
}

/// SHA-256 over the whole summary (compact, sorted keys) with
/// `integrity.summary_sha256` blanked. Public and recomputable.
pub fn summary_sha256(sum: &Value) -> String {
    let mut c = sum.clone();
    if let Some(i) = c.get_mut("integrity").and_then(Value::as_object_mut) {
        i.insert("summary_sha256".into(), json!(""));
    }
    crate::report::sha256_hex(
        format!("benchflight.series.v1\n{}", crate::report::canonical_json(&c)).as_bytes(),
    )
}

fn fmt_opt(v: Option<f64>, d: usize) -> String {
    v.map_or("-".to_owned(), |v| format!("{v:.d$}"))
}

/// `series_summary.txt` (ASCII, copy-paste friendly).
pub fn series_txt(sum: &Value) -> String {
    let mut t = format!(
        "BenchFlight {} series | {} | {} | host {}{}\nRuns: {} valid of {} completed ({} planned)\n",
        crate::MOD_VERSION,
        s(sum, "/route/name"),
        s(sum, "/series_id"),
        s(sum, "/host_exe"),
        if s(sum, "/label").is_empty() {
            String::new()
        } else {
            format!(" | label {}", s(sum, "/label"))
        },
        sum["runs_valid"],
        sum["runs_completed"],
        sum["runs_planned"],
    );
    if let Some(p) = sum.get("prewarm").filter(|p| !p.is_null()) {
        t += &format!(
            "Prewarm run (not measured): {}, avg {} fps, {} hitches > 250 ms\n",
            if p["valid"] == Value::Bool(true) { "completed" } else { "INVALID" },
            fmt_opt(p["avg_fps"].as_f64(), 1),
            p["hitches_250ms"].as_u64().map_or("-".into(), |v| v.to_string()),
        );
    }
    let c = &sum["comparability"];
    if c.is_object() {
        t += &format!(
            "Comparability: frame generation {} | background {}{}\n",
            c["frame_generation"].as_str().unwrap_or("?"),
            c["system_cleanliness"].as_str().unwrap_or("?"),
            match c["elevated_runs"].as_array().map(Vec::as_slice) {
                Some([]) | None => String::new(),
                Some(runs) => format!(
                    " (runs {})",
                    runs.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(", ")
                ),
            }
        );
    }
    t += "\nRun  Valid  Avg FPS  1%avg  P99fps  P99 ms  Stut%  >250  VRAM MB  Cold  Stream  FG     Background  Note\n";
    for row in sum["runs"].as_array().into_iter().flatten() {
        t += &format!(
            "{:>3}  {:<5}  {:>7}  {:>5}  {:>6}  {:>6}  {:>5}  {:>4}  {:>7}  {:<4}  {:>6}  {:<6} {:<11} {}\n",
            row["index"].as_u64().unwrap_or(0),
            if row["valid"] == Value::Bool(true) {
                "yes"
            } else {
                "NO"
            },
            fmt_opt(row["avg_fps"].as_f64(), 1),
            fmt_opt(row["low_1pct_avg_fps"].as_f64(), 1),
            fmt_opt(row["p99_fps"].as_f64(), 1),
            fmt_opt(row["p99_ms"].as_f64(), 2),
            fmt_opt(row["stutter_pct"].as_f64(), 2),
            row["hitches_250ms"]
                .as_u64()
                .map_or("-".into(), |v| v.to_string()),
            fmt_opt(row["vram_peak_mb"].as_f64(), 0),
            if row["suspected_cold_cache"] == Value::Bool(true) {
                "YES"
            } else {
                "no"
            },
            row["streaming_pauses"]
                .as_u64()
                .map_or("-".into(), |v| v.to_string()),
            row["frame_generation"].as_str().unwrap_or("FG:?"),
            match row["system_cleanliness"].as_str() {
                Some(crate::background::ELEVATED) => "ELEVATED",
                Some(v) => v,
                None => "n/a",
            },
            row["invalid_reason"].as_str().unwrap_or(""),
        );
    }
    t += "\nMetric               Mean      Median    Min       Max       CV %    Spread %\n";
    for (name, _) in METRICS {
        let m = &sum["metrics"][*name];
        if m.is_null() {
            t += &format!("{name:<19}  -\n");
            continue;
        }
        t += &format!(
            "{name:<19}  {:<8.2}  {:<8.2}  {:<8.2}  {:<8.2}  {:<6.2}  {:.2}\n",
            m["mean"].as_f64().unwrap_or(0.0),
            m["median"].as_f64().unwrap_or(0.0),
            m["min"].as_f64().unwrap_or(0.0),
            m["max"].as_f64().unwrap_or(0.0),
            m["cv_pct"].as_f64().unwrap_or(0.0),
            m["spread_pct"].as_f64().unwrap_or(0.0),
        );
    }
    for w in sum["warnings"].as_array().into_iter().flatten() {
        t += &format!("Warning: {}\n", w.as_str().unwrap_or(""));
    }
    for n in sum["notes"].as_array().into_iter().flatten() {
        t += &format!("Note: {}\n", n.as_str().unwrap_or(""));
    }
    t
}

/// Compares series B against baseline A (both `series_summary` documents).
pub fn compare(a: &Value, b: &Value) -> Value {
    let mut metrics = serde_json::Map::new();
    for (name, higher_better) in METRICS {
        let (ma, mb) = (&a["metrics"][*name], &b["metrics"][*name]);
        let (Some(am), Some(bm)) = (ma["mean"].as_f64(), mb["mean"].as_f64()) else {
            metrics.insert((*name).to_owned(), Value::Null);
            continue;
        };
        let noise = ma["spread_pct"]
            .as_f64()
            .unwrap_or(0.0)
            .max(mb["spread_pct"].as_f64().unwrap_or(0.0));
        let (delta_pct, beyond) = if am.abs() > f64::EPSILON {
            let d = (bm - am) / am.abs() * 100.0;
            (Some(r(d, 3)), d.abs() > noise)
        } else if (bm - am).abs() <= f64::EPSILON {
            (Some(0.0), false)
        } else {
            // Relative change from zero is undefined: the ranges must separate.
            let f = |m: &Value, k: &str| m[k].as_f64().unwrap_or(0.0);
            (None, f(mb, "min") > f(ma, "max") || f(mb, "max") < f(ma, "min"))
        };
        metrics.insert(
            (*name).to_owned(),
            json!({
                "a_mean": r(am, 4),
                "b_mean": r(bm, 4),
                "delta": r(bm - am, 4),
                "delta_pct": delta_pct,
                "b_better": if *higher_better { bm > am } else { bm < am },
                "noise_pct": r(noise, 3),
                "beyond_noise": beyond,
            }),
        );
    }
    let side = |x: &Value| {
        json!({
            "series_id": x["series_id"],
            "label": x["label"],
            "host_exe": x["host_exe"],
            "runs_valid": x["runs_valid"],
        })
    };
    let mut notes = Vec::new();
    if a.pointer("/route/sha256") != b.pointer("/route/sha256") {
        notes.push("A and B used different route files: results are not comparable".to_owned());
    }
    for (side, x) in [("A", a), ("B", b)] {
        let cold: Vec<String> = x["runs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["suspected_cold_cache"] == Value::Bool(true))
            .map(|r| r["index"].to_string())
            .collect();
        if !cold.is_empty() {
            notes.push(format!(
                "{side} has runs with a suspected cold cache ({}): compare warm runs only",
                cold.join(", ")
            ));
        }
    }
    json!({
        "schema": COMPARE_SCHEMA,
        "schema_version": 1,
        "route": a["route"]["name"],
        "a": side(a),
        "b": side(b),
        "metrics": metrics,
        "notes": notes,
    })
}

pub fn compare_txt(c: &Value) -> String {
    let name = |side: &str| {
        let l = c[side]["label"].as_str().unwrap_or("");
        if l.is_empty() {
            c[side]["host_exe"].as_str().unwrap_or("?").to_owned()
        } else {
            l.to_owned()
        }
    };
    let mut t = format!(
        "BenchFlight A/B | route {} | A = {} | B = {}\nMetric               A          B          Delta %   Verdict\n",
        c["route"].as_str().unwrap_or("?"),
        name("a"),
        name("b"),
    );
    for (metric, _) in METRICS {
        let m = &c["metrics"][*metric];
        if m.is_null() {
            t += &format!("{metric:<19}  -\n");
            continue;
        }
        let verdict = match (m["beyond_noise"].as_bool(), m["b_better"].as_bool()) {
            (Some(false), _) => "within noise",
            (Some(true), Some(true)) => "B better",
            _ => "B worse",
        };
        t += &format!(
            "{metric:<19}  {:<9.2}  {:<9.2}  {:>8}   {verdict}\n",
            m["a_mean"].as_f64().unwrap_or(0.0),
            m["b_mean"].as_f64().unwrap_or(0.0),
            m["delta_pct"]
                .as_f64()
                .map_or("n/a".to_owned(), |d| format!("{d:+.2}")),
        );
    }
    for n in c["notes"].as_array().into_iter().flatten() {
        t += &format!("Note: {}\n", n.as_str().unwrap_or(""));
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::report::tests::sample_report;

    /// Measured runs 1..; `fg[i]` = presented frames per title frame
    /// (1 = off, 2 = x2), `cpu[i]` = other processes' CPU % (`None` = the
    /// background was not sampled).
    fn comparable_docs(fg: &[u64], cpu: &[Option<f64>]) -> Vec<(String, Value)> {
        let c = Config::default();
        fg.iter()
            .zip(cpu)
            .enumerate()
            .map(|(i, (m, cpu))| {
                let idx = i as u32 + 1;
                let mut rep = sample_report(idx, 60.0, true);
                rep.frame_generation = crate::framegen::FrameGenCheck::measured(3600 * m, 1, 3600);
                rep.background = cpu.map(|c| crate::background::tests::sample_load(c, Some(400.0)));
                (format!("run_{idx:02}.json"), rep.to_json(&c))
            })
            .collect()
    }

    #[test]
    fn frame_generation_and_background_decide_comparability() {
        let clean = series_summary(&comparable_docs(&[1, 1, 1], &[Some(1.0), Some(2.0), Some(0.5)]), 3, Vec::new());
        assert_eq!(
            clean["comparability"],
            json!({ "frame_generation": "FG:Off", "system_cleanliness": "CLEAN", "background_sampled_runs": 3, "elevated_runs": [] })
        );
        assert_eq!(clean["warnings"], json!([]));
        assert_eq!(clean["runs"][1]["frame_generation"], json!("FG:Off"));
        assert_eq!(clean["runs"][1]["system_cleanliness"], json!("CLEAN"));
        let txt = series_txt(&clean);
        assert!(txt.contains("Comparability: frame generation FG:Off | background CLEAN\n"), "{txt}");

        // Frame generation switched on in run 3, run 2 under background load.
        let mixed = series_summary(&comparable_docs(&[1, 1, 2], &[Some(1.0), Some(9.5), Some(0.5)]), 3, Vec::new());
        let c = &mixed["comparability"];
        assert_eq!((c["frame_generation"].as_str(), c["system_cleanliness"].as_str()), (Some("MIXED"), Some("ELEVATED_BACKGROUND_LOAD")));
        assert_eq!(c["elevated_runs"], json!([2]));
        let w: Vec<&str> = mixed["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(w.contains(&"runs differ in frame generation: FG:Off, FG:x2"), "{w:?}");
        assert!(w.iter().any(|w| w.starts_with("run 2: ELEVATED_BACKGROUND_LOAD (")), "{w:?}");
        assert_eq!(mixed["runs"][2]["frame_generation"], json!("FG:x2"));
        let txt = series_txt(&mixed);
        assert!(txt.contains("background ELEVATED_BACKGROUND_LOAD (runs 2)"), "{txt}");
        assert!(txt.contains("FG:x2"), "{txt}");

        // Background sampled in some runs only, or in none.
        let partial = series_summary(&comparable_docs(&[1, 1], &[Some(1.0), None]), 2, Vec::new());
        assert_eq!(partial["comparability"]["system_cleanliness"], json!("INCOMPLETE"));
        assert_eq!(partial["runs"][1]["system_cleanliness"], Value::Null);
        let none = series_summary(&comparable_docs(&[1], &[None]), 1, Vec::new());
        assert_eq!(none["comparability"]["system_cleanliness"], json!("NOT_SAMPLED"));
    }

    fn docs(fps: &[f64], invalid_at: Option<usize>) -> Vec<(String, Value)> {
        let c = Config::default();
        fps.iter()
            .enumerate()
            .map(|(i, f)| {
                let idx = i as u32 + 1;
                let doc = sample_report(idx, *f, invalid_at != Some(i)).to_json(&c);
                (format!("run_{idx:02}.json"), doc)
            })
            .collect()
    }

    #[test]
    fn summary_statistics() {
        let s = summarize(&[10.0, 12.0, 11.0, 13.0]).unwrap();
        assert_eq!(
            (s.n, s.min, s.max, s.median, s.mean),
            (4, 10.0, 13.0, 11.5, 11.5)
        );
        assert!((s.stddev - 1.290_994_448_7).abs() < 1e-9);
        assert!((s.cv_pct - 11.226_038_68).abs() < 1e-6);
        assert!((s.spread_pct - 3.0 / 11.5 * 100.0).abs() < 1e-9);
        let one = summarize(&[5.0]).unwrap();
        assert_eq!((one.stddev, one.cv_pct, one.spread_pct), (0.0, 0.0, 0.0));
        assert_eq!(summarize(&[]), None);
        assert_eq!(summarize(&[1.0, f64::NAN]), None);
    }

    #[test]
    fn series_aggregates_valid_runs_and_lists_invalid_ones() {
        let runs = docs(&[60.0, 62.0, 30.0, 61.0], Some(2));
        let sum = series_summary(&runs, 5, vec!["series aborted by user".into()]);
        assert_eq!(sum["schema"], json!(SERIES_SCHEMA));
        assert_eq!(
            (sum["runs_valid"].as_u64(), sum["runs_completed"].as_u64()),
            (Some(3), Some(4))
        );
        assert_eq!(sum["runs_planned"], json!(5));
        assert_eq!(sum["runs"].as_array().unwrap().len(), 4);
        let fps = &sum["metrics"]["avg_fps"];
        assert_eq!(fps["n"], json!(3));
        assert!(
            fps["min"].as_f64().unwrap() > 50.0,
            "invalid run excluded: {fps}"
        );
        assert!(fps["spread_pct"].as_f64().unwrap() > 0.0);
        assert_eq!(sum["notes"].as_array().unwrap().len(), 1);
        let txt = series_txt(&sum);
        assert!(txt.is_ascii() && txt.contains("avg_fps") && txt.contains("NO"));
        assert_eq!(txt.lines().filter(|l| l.starts_with("  ")).count(), 4);
    }

    #[test]
    fn series_notes_mixed_routes_and_sorts_by_index() {
        let mut runs = docs(&[60.0, 61.0], None);
        runs.swap(0, 1);
        runs[1].1["route"]["sha256"] = json!("b".repeat(64));
        let sum = series_summary(&runs, 2, vec![]);
        assert_eq!(sum["runs"][0]["index"], json!(1));
        assert!(sum["warnings"][0].as_str().unwrap().contains("route file"));
        assert!(sum["notes"].as_array().unwrap().is_empty());
        let empty = series_summary(&[], 3, vec![]);
        assert_eq!(empty["runs_valid"], json!(0));
        assert!(empty["metrics"]["avg_fps"].is_null());
    }

    #[test]
    fn ab_comparison_separates_signal_from_noise() {
        let a = series_summary(&docs(&[60.0, 61.0, 60.5], None), 3, vec![]);
        let b = series_summary(&docs(&[70.0, 70.5, 69.5], None), 3, vec![]);
        let same = series_summary(&docs(&[60.2, 60.9, 60.4], None), 3, vec![]);
        let c = compare(&a, &b);
        assert_eq!(c["schema"], json!(COMPARE_SCHEMA));
        let fps = &c["metrics"]["avg_fps"];
        assert!(fps["delta_pct"].as_f64().unwrap() > 10.0);
        assert_eq!(
            (fps["b_better"].as_bool(), fps["beyond_noise"].as_bool()),
            (Some(true), Some(true))
        );
        let p99 = &c["metrics"]["p99_ms"];
        assert_eq!(p99["b_better"], json!(true), "lower frame time is better");
        let n = compare(&a, &same);
        assert_eq!(n["metrics"]["avg_fps"]["beyond_noise"], json!(false));
        let txt = compare_txt(&c);
        assert!(txt.contains("B better") && compare_txt(&n).contains("within noise"));
        let mut other = b.clone();
        other["route"]["sha256"] = json!("c".repeat(64));
        assert_eq!(compare(&a, &other)["notes"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn new_metrics_are_aggregated_and_cold_runs_are_flagged() {
        let mut runs = docs(&[60.0, 61.0, 62.0], None);
        runs[0].1["suspected_cold_cache"] = json!(true);
        runs[0].1["cold_cache"]["early_spikes"] = json!(2);
        let sum = series_summary(&runs, 3, vec![]);
        for k in ["stutter_pct", "hitches_250ms", "p99_fps", "low_1pct_avg_fps", "vram_peak_mb", "commit_peak_mb"] {
            assert_eq!(sum["metrics"][k]["n"], json!(3), "{k}");
        }
        assert_eq!(sum["metrics"]["vram_peak_mb"]["max"], json!(5190.8));
        let w = sum["warnings"].as_array().unwrap();
        assert_eq!(w.len(), 1);
        assert!(w[0].as_str().unwrap().starts_with("run 1: suspected cold cache (2 early"));
        assert_eq!(sum["runs"][0]["suspected_cold_cache"], json!(true));
        let txt = series_txt(&sum);
        assert!(txt.contains("Warning: run 1: suspected cold cache") && txt.contains("YES"));
        // The A/B comparison tells the reader to compare warm runs only.
        let b = series_summary(&docs(&[60.0, 61.0, 62.0], None), 3, vec![]);
        let c = compare(&sum, &b);
        assert!(c["notes"][0].as_str().unwrap().starts_with("A has runs with a suspected cold cache (1)"));
    }

    #[test]
    fn prewarm_run_is_listed_but_never_aggregated() {
        let c = Config::default();
        let mut runs = docs(&[60.0, 61.0], None);
        let mut pre = sample_report(0, 30.0, true);
        pre.is_warmup_run = true;
        pre.warmup.push(400.0, 0); // a cold prewarm run, as intended
        runs.insert(0, ("prewarm.json".into(), pre.to_json(&c)));
        let sum = series_summary(&runs, 2, vec![]);
        assert_eq!((sum["runs_valid"].as_u64(), sum["runs_completed"].as_u64()), (Some(2), Some(2)));
        assert_eq!(sum["metrics"]["avg_fps"]["n"], json!(2));
        assert!(sum["metrics"]["avg_fps"]["min"].as_f64().unwrap() > 50.0, "30 fps prewarm excluded");
        assert_eq!(sum["prewarm"]["file"], json!("prewarm.json"));
        assert_eq!(sum["prewarm"]["suspected_cold_cache"], json!(true));
        assert!(sum["warnings"].as_array().unwrap().is_empty(), "a cold prewarm is expected");
        assert_eq!(sum["integrity"]["runs"].as_array().unwrap().len(), 2);
        assert!(series_txt(&sum).contains("Prewarm run (not measured): completed, avg 29.9 fps"));
        assert!(series_summary(&docs(&[60.0], None), 1, vec![])["prewarm"].is_null());
    }

    #[test]
    fn comparison_from_zero_uses_separated_ranges() {
        let a = series_summary(&docs(&[60.0, 61.0, 60.5], None), 3, vec![]);
        let mut runs_b = docs(&[60.0, 61.0, 60.5], None);
        for (_, d) in &mut runs_b {
            d["hitches_250ms"] = json!(2);
        }
        let b = series_summary(&runs_b, 3, vec![]);
        let c = compare(&a, &b);
        let h = &c["metrics"]["hitches_250ms"];
        assert_eq!(h["delta_pct"], Value::Null);
        assert_eq!(h["delta"], json!(2.0));
        assert_eq!((h["beyond_noise"].as_bool(), h["b_better"].as_bool()), (Some(true), Some(false)));
        // Overlapping ranges (0..2 vs 0..0) are not beyond noise.
        runs_b[0].1["hitches_250ms"] = json!(0);
        runs_b[1].1["hitches_250ms"] = json!(0);
        let b2 = series_summary(&runs_b, 3, vec![]);
        let c2 = compare(&b2, &a);
        // A's mean is not zero: the relative rule applies (-100 % within a 300 % spread).
        assert_eq!(c2["metrics"]["hitches_250ms"]["delta_pct"], json!(-100.0));
        assert_eq!(c2["metrics"]["hitches_250ms"]["beyond_noise"], json!(false));
        let c3 = compare(&a, &b2);
        assert_eq!(c3["metrics"]["hitches_250ms"]["beyond_noise"], json!(false), "0..0 vs 0..2 overlap");
        // Zero against zero: no change.
        let z = compare(&a, &a);
        assert_eq!(z["metrics"]["hitches_250ms"]["delta_pct"], json!(0.0));
        assert!(compare_txt(&c).contains("n/a"));
    }
}
