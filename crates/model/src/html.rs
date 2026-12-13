// SPDX-License-Identifier: GPL-3.0-or-later
//! One-file offline HTML report (`report.html`): interactive frame-time
//! graph (overlay or side by side), percentile curve, memory telemetry,
//! worst spikes and the A/B comparison of up to eight sides (ports).
//!
//! The page is `assets/report_template.html` with the data embedded as JSON
//! in a non-executed `<script type="application/json">` block. A
//! Content-Security-Policy forbids every network request, so the file works
//! offline and can be shared as is. All comparisons are computed here with
//! [`series::series_summary`] / [`series::compare`] (the same code as
//! `series_summary.json`); the page only displays them.

use serde_json::{Value, json};

use crate::analysis::STREAMING_BIT;
use crate::report::{FrameSample, round};
use crate::series;

const TEMPLATE: &str = include_str!("../assets/report_template.html");
const DATA_MARKER: &str = "@@BENCHFLIGHT_DATA@@";
/// Sides that can be compared (one categorical colour each).
pub const MAX_GROUPS: usize = 8;

/// Metrics copied per run into the page (`m` object).
const RUN_METRICS: &[&str] = &[
    "avg_fps",
    "low_1pct_avg_fps",
    "low_0_1pct_avg_fps",
    "p99_fps",
    "p99_9_fps",
    "p50_ms",
    "p95_ms",
    "p99_ms",
    "p99_9_ms",
    "worst_ms",
    "delta_p95_ms",
    "stutter_pct",
    "hitches_50ms",
    "hitches_100ms",
    "hitches_250ms",
    "vram_peak_mb",
    "shared_vram_peak_mb",
    "process_ram_peak_mb",
    "commit_peak_mb",
    "streaming_pauses",
    "restore_error_m",
];

/// One run shown in the report.
#[derive(Clone, Debug)]
pub struct ReportRun {
    /// Side of the comparison (e.g. a port name). Runs with the same group
    /// form one series; the first group is "A", the baseline.
    pub group: String,
    /// File name shown in the run table.
    pub file: String,
    /// The `run_NN.json` document.
    pub doc: Value,
    /// Rows of the run's CSV (empty if the CSV is not available).
    pub frames: Vec<FrameSample>,
    /// Outcome of `verify::verify_run`, `None` if not checked.
    pub verified: Option<bool>,
}

/// The files of one run as read back from its series folder.
#[derive(Clone, Copy, Debug)]
pub struct RunFiles<'a> {
    /// `run_NN.json` or `prewarm.json`.
    pub file: &'a str,
    pub json: &'a str,
    pub csv: Option<&'a [u8]>,
    pub route: Option<&'a [u8]>,
}

/// A report row from the files of one run: the document, the rows of its
/// CSV and the verifier's verdict over exactly these bytes. A missing or
/// unreadable CSV leaves the rows empty (the run then appears in the tables
/// only) and fails the verifier.
pub fn report_run(group: &str, f: &RunFiles<'_>) -> Result<ReportRun, String> {
    let doc: Value = serde_json::from_str(f.json).map_err(|e| format!("{}: not JSON: {e}", f.file))?;
    let frames = f
        .csv
        .and_then(|b| std::str::from_utf8(b).ok())
        .and_then(|t| crate::verify::parse_csv(t).ok())
        .unwrap_or_default();
    let check = crate::verify::verify_run(&crate::verify::RunInputs {
        json: f.json,
        csv: f.csv,
        route: f.route,
        ..crate::verify::RunInputs::default()
    });
    Ok(ReportRun {
        group: group.to_owned(),
        file: f.file.to_owned(),
        doc,
        frames,
        verified: Some(check.passed()),
    })
}

/// JSON text that cannot end the surrounding `<script>` element: `<`, `>`,
/// `&` and the JavaScript line separators are written as `\u` escapes
/// (they can only occur inside JSON strings, where the escape is valid).
fn script_safe_json(v: &Value) -> String {
    v.to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn run_json(r: &ReportRun, group: usize) -> Value {
    let d = &r.doc;
    let s = |ptr: &str| d.pointer(ptr).and_then(Value::as_str).unwrap_or("").to_owned();
    let metrics: serde_json::Map<String, Value> = RUN_METRICS
        .iter()
        .map(|k| ((*k).to_owned(), d.get(*k).cloned().unwrap_or(Value::Null)))
        .collect();
    let f = &r.frames;
    let t: Vec<f64> = f.iter().map(|x| round(x.elapsed_ms / 1000.0, 6)).collect();
    let dt: Vec<f64> = f.iter().map(|x| round(x.dt_ms, 4)).collect();
    let px: Vec<f64> = f.iter().map(|x| round(f64::from(x.pos.x), 1)).collect();
    let py: Vec<f64> = f.iter().map(|x| round(f64::from(x.pos.y), 1)).collect();
    let pz: Vec<f64> = f.iter().map(|x| round(f64::from(x.pos.z), 1)).collect();
    let streaming: Vec<usize> = f
        .iter()
        .enumerate()
        .filter(|(_, x)| x.sys_pause & STREAMING_BIT != 0)
        .map(|(i, _)| i)
        .collect();
    json!({
        "group": group,
        "file": r.file,
        "index": d.pointer("/run/index").and_then(Value::as_u64).unwrap_or(0),
        "prewarm": d.get("is_warmup_run") == Some(&Value::Bool(true)),
        "valid": d.get("valid") == Some(&Value::Bool(true)),
        "invalid_reason": d.get("invalid_reason").cloned().unwrap_or(Value::Null),
        "verified": r.verified,
        "route": s("/route/name"),
        "route_sha": s("/route/sha256"),
        "m": metrics,
        "cold": d.get("suspected_cold_cache") == Some(&Value::Bool(true)),
        "fg": d
            .get("frame_generation")
            .and_then(crate::framegen::FrameGenCheck::from_json)
            .map_or_else(|| "FG:?".to_owned(), |f| f.short()),
        "clean": d.pointer("/background/system_cleanliness").cloned().unwrap_or(Value::Null),
        "clean_text": d
            .get("background")
            .filter(|b| !b.is_null())
            .map_or_else(|| "not sampled".to_owned(), crate::background::verdict_from_json),
        "spikes": d.get("top_spikes").cloned().unwrap_or_else(|| json!([])),
        "t": t,
        "dt": dt,
        "x": px,
        "y": py,
        "z": pz,
        "sp": streaming,
        "tel": d.pointer("/telemetry/series").cloned().unwrap_or_else(|| json!([])),
        "budget": {
            "vram_budget_mb": d.pointer("/telemetry/vram_budget_mb").cloned().unwrap_or(Value::Null),
            "shared_vram_budget_mb": d.pointer("/telemetry/shared_vram_budget_mb").cloned().unwrap_or(Value::Null),
        },
    })
}

/// Renders the report. Groups keep the order in which they first appear.
pub fn render(runs: &[ReportRun], generated_utc: &str) -> Result<String, String> {
    if runs.is_empty() {
        return Err("no runs to report".into());
    }
    let mut groups: Vec<&str> = Vec::new();
    for r in runs {
        if !groups.contains(&r.group.as_str()) {
            groups.push(&r.group);
        }
    }
    if groups.len() > MAX_GROUPS {
        return Err(format!(
            "at most {MAX_GROUPS} sides can be compared in one report, got {}",
            groups.len()
        ));
    }
    let summaries: Vec<Value> = groups
        .iter()
        .map(|g| {
            let docs: Vec<(String, Value)> = runs
                .iter()
                .filter(|r| r.group == *g)
                .map(|r| (r.file.clone(), r.doc.clone()))
                .collect();
            let measured = docs
                .iter()
                .filter(|(_, d)| d.get("is_warmup_run") != Some(&Value::Bool(true)))
                .count();
            series::series_summary(&docs, u32::try_from(measured).unwrap_or(u32::MAX), Vec::new())
        })
        .collect();
    let groups_json: Vec<Value> = groups
        .iter()
        .enumerate()
        .map(|(i, name)| {
            json!({
                "name": name,
                "summary": summaries[i],
                "compare": if i == 0 { Value::Null } else { series::compare(&summaries[0], &summaries[i]) },
            })
        })
        .collect();
    let runs_json: Vec<Value> = runs
        .iter()
        .map(|r| run_json(r, groups.iter().position(|g| *g == r.group).unwrap_or(0)))
        .collect();
    let definitions = runs
        .iter()
        .find_map(|r| r.doc.get("definitions").filter(|d| d.is_object()).cloned())
        .unwrap_or_else(crate::report::definitions_json);
    let data = json!({
        "version": crate::MOD_VERSION,
        "generated": generated_utc,
        "groups": groups_json,
        "runs": runs_json,
        "definitions": definitions,
    });
    Ok(TEMPLATE.replacen(DATA_MARKER, &script_safe_json(&data), 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::report::frames_csv;
    use crate::report::tests::{sample_frames, sample_report};
    use crate::verify::parse_csv;

    fn run(group: &str, idx: u32, fps: f64, cold: bool, prewarm: bool) -> ReportRun {
        let mut rep = sample_report(idx, fps, true);
        rep.is_warmup_run = prewarm;
        let frames = parse_csv(&frames_csv(&sample_frames(fps, cold), &[])).unwrap();
        rep.set_frames(&frames);
        ReportRun {
            group: group.into(),
            file: if prewarm { "prewarm.json".into() } else { format!("run_{idx:02}.json") },
            doc: rep.to_json(&Config::default()),
            frames,
            verified: Some(true),
        }
    }

    fn data_of(html: &str) -> Value {
        let open = r#"<script type="application/json" id="bf-data">"#;
        let start = html.find(open).unwrap() + open.len();
        let end = start + html[start..].find("</script>").unwrap();
        serde_json::from_str(&html[start..end]).unwrap()
    }

    fn two_sides() -> Vec<ReportRun> {
        vec![
            run("Legend-1.2", 0, 50.0, true, true),
            run("Legend-1.2", 1, 60.0, false, false),
            run("Legend-1.2", 2, 61.0, false, false),
            run("LarpCity-0.9", 1, 70.0, false, false),
            run("LarpCity-0.9", 2, 71.0, false, false),
        ]
    }

    #[test]
    fn report_is_one_offline_file_with_every_run_and_the_comparison() {
        let html = render(&two_sides(), "2026-12-13T12:00:00Z").unwrap();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("Content-Security-Policy\" content=\"default-src 'none';"));
        for banned in ["http://", "https://", " src=", "<link", "@import", "url("] {
            assert!(!html.contains(banned), "{banned}");
        }
        assert!(!html.contains(DATA_MARKER));
        let d = data_of(&html);
        assert_eq!(d["version"], json!(crate::MOD_VERSION));
        assert_eq!(d["groups"].as_array().unwrap().len(), 2);
        assert_eq!(d["groups"][0]["name"], json!("Legend-1.2"));
        assert!(d["groups"][0]["compare"].is_null(), "A is the baseline");
        // B vs A, computed by series::compare (the prewarm run is not part of A).
        assert_eq!(d["groups"][0]["summary"]["runs_valid"], json!(2));
        assert_eq!(d["groups"][0]["summary"]["prewarm"]["file"], json!("prewarm.json"));
        let fps = &d["groups"][1]["compare"]["metrics"]["avg_fps"];
        assert_eq!((fps["b_better"].as_bool(), fps["beyond_noise"].as_bool()), (Some(true), Some(true)));
        let runs = d["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 5);
        assert_eq!((runs[0]["prewarm"].as_bool(), runs[0]["cold"].as_bool()), (Some(true), Some(true)));
        assert_eq!(runs[3]["group"], json!(1));
        for r in runs {
            let n = r["dt"].as_array().unwrap().len();
            assert_eq!(n, 600);
            for k in ["t", "x", "y", "z"] {
                assert_eq!(r[k].as_array().unwrap().len(), n, "{k}");
            }
            assert_eq!(r["tel"].as_array().unwrap().len(), 20);
            assert_eq!(r["spikes"].as_array().unwrap().len(), 3);
            assert_eq!(r["verified"], json!(true));
        }
        assert_eq!(runs[1]["dt"][1], json!(16.6667));
        assert!(runs[1]["m"]["p99_fps"].as_f64().unwrap() > 0.0);
        assert!(d["definitions"]["stutter_pct"].is_string());
    }

    #[test]
    fn run_rows_carry_frame_generation_and_background_verdicts() {
        let c = Config::default();
        let make = |idx: u32, fg: u64, cpu: Option<f64>| {
            let mut rep = sample_report(idx, 60.0, true);
            rep.frame_generation = crate::framegen::FrameGenCheck::measured(3600 * fg, 1, 3600);
            rep.background = cpu.map(|c| crate::background::tests::sample_load(c, Some(400.0)));
            ReportRun {
                group: "A".into(),
                file: format!("run_{idx:02}.json"),
                doc: rep.to_json(&c),
                frames: Vec::new(),
                verified: None,
            }
        };
        let d = data_of(&render(&[make(1, 1, Some(1.0)), make(2, 2, Some(9.5)), make(3, 1, None)], "x").unwrap());
        let r = &d["runs"];
        assert_eq!((r[0]["fg"].as_str(), r[0]["clean"].as_str(), r[0]["clean_text"].as_str()), (Some("FG:Off"), Some("CLEAN"), Some("CLEAN")));
        assert_eq!(r[1]["fg"], json!("FG:x2"));
        assert_eq!(r[1]["clean"], json!("ELEVATED_BACKGROUND_LOAD"));
        assert!(r[1]["clean_text"].as_str().unwrap().starts_with("ELEVATED_BACKGROUND_LOAD ("), "{}", r[1]["clean_text"]);
        assert_eq!((r[2]["clean"].clone(), r[2]["clean_text"].as_str()), (Value::Null, Some("not sampled")));
        // The series block of the group says the same.
        let c = &d["groups"][0]["summary"]["comparability"];
        assert_eq!((c["frame_generation"].as_str(), c["system_cleanliness"].as_str()), (Some("MIXED"), Some("ELEVATED_BACKGROUND_LOAD")));
        // The template shows both columns and marks the bad values.
        for needle in ["Frame gen", "Background", "r.fg", "r.clean"] {
            assert!(TEMPLATE.contains(needle), "{needle}");
        }
    }

    #[test]
    fn rows_are_built_from_the_run_files_and_verified() {
        let c = Config::default();
        let rep = sample_report(1, 60.0, true);
        let frames = sample_frames(60.0, false);
        let mut rep2 = rep.clone();
        let (csv, doc) = crate::report::finish_run(&mut rep2, &frames, &c).unwrap();
        let json = serde_json::to_string_pretty(&doc).unwrap();
        // The sample route hash names no file: the path check is skipped.
        let files = RunFiles { file: "run_01.json", json: &json, csv: Some(csv.as_bytes()), route: None };
        let r = report_run("A", &files).unwrap();
        assert_eq!((r.group.as_str(), r.file.as_str(), r.frames.len()), ("A", "run_01.json", frames.len()));
        assert_eq!(r.doc, doc);
        // Exactly what the verifier says about these bytes.
        let v = crate::verify::verify_run(&crate::verify::RunInputs { json: &json, csv: Some(csv.as_bytes()), ..Default::default() });
        assert!(v.passed(), "{}", v.to_text());
        assert_eq!(r.verified, Some(true));
        // A route file that is not the declared one fails.
        let other = crate::route::SHIPPED_ROUTES[1].1.as_bytes();
        assert_eq!(report_run("A", &RunFiles { route: Some(other), ..files }).unwrap().verified, Some(false));
        // An edited CSV fails the verifier; a missing CSV leaves no rows.
        let edited = csv.replacen(",16.6667,", ",12.0000,", 1);
        assert_ne!(edited, csv);
        let r = report_run("A", &RunFiles { csv: Some(edited.as_bytes()), ..files }).unwrap();
        assert_eq!(r.verified, Some(false));
        let r = report_run("A", &RunFiles { csv: None, ..files }).unwrap();
        assert!(r.frames.is_empty());
        assert_eq!(r.verified, Some(false));
        assert!(report_run("A", &RunFiles { json: "{", ..files }).unwrap_err().contains("run_01.json"));
    }

    #[test]
    fn labels_cannot_escape_the_data_block() {
        let evil = "</script><img src=x onerror=alert(1)>&amp;\u{2028}";
        let mut runs = two_sides();
        runs[3].group = evil.into();
        runs[4].group = evil.into();
        let html = render(&runs, "2026-12-13T12:00:00Z").unwrap();
        assert_eq!(html.matches("</script>").count(), 2, "only the two real script ends");
        assert!(!html.contains("<img"));
        assert_eq!(data_of(&html)["groups"][1]["name"], json!(evil), "the label survives as data");
    }

    #[test]
    fn input_limits() {
        assert!(render(&[], "x").is_err());
        let many: Vec<ReportRun> = (0..9).map(|i| run(&format!("port{i}"), 1, 60.0, false, false)).collect();
        assert!(render(&many, "x").unwrap_err().contains("at most 8"));
        assert!(render(&many[..8], "x").is_ok());
        // A run without CSV rows still renders (it appears in the tables only).
        let mut one = vec![run("solo", 1, 60.0, false, false)];
        one[0].frames.clear();
        one[0].verified = None;
        let d = data_of(&render(&one, "x").unwrap());
        assert!(d["runs"][0]["dt"].as_array().unwrap().is_empty());
        assert!(d["runs"][0]["verified"].is_null());
    }

    #[test]
    fn template_has_lf_line_ends_on_every_checkout() {
        // Compiled into the .asi: other line ends would change mod_sha256
        // (.gitattributes pins them).
        assert!(!TEMPLATE.contains('\r'), "report_template.html must have LF line ends");
    }

    #[test]
    fn template_has_one_data_slot_and_no_html_sinks() {
        assert_eq!(TEMPLATE.matches(DATA_MARKER).count(), 1);
        for sink in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "eval(", "new Function"] {
            assert!(!TEMPLATE.contains(sink), "{sink}");
        }
        assert!(TEMPLATE.contains("textContent"));
    }
}
