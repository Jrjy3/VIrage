// SPDX-License-Identifier: GPL-3.0-or-later
//! Regression tests of the independent audit after the first live test
//! (audit B, findings B01 to B15). Each `bNN_*` test is the audit's
//! demonstration test, which failed on the audited code (commit a8d2299),
//! with the assertion of the documented behaviour it now meets. Further
//! tests cover the checks the fixes added (route members, constants, INI
//! rules, route time, `inst_fps`, absolute paths, `runs_planned`).

use serde_json::{Value, json};

use crate::config::Config;
use crate::framegen::FrameGenCheck;
use crate::html;
use crate::math::Vec3;
use crate::report::tests::{fly, sample_frames, sample_report};
use crate::report::{self, FrameSample, RunReport, finish_run, sha256_hex, validate_run};
use crate::route::{ArcSpline, FlightRoute, SHIPPED_ROUTES};
use crate::series;
use crate::settings::{self, SettingsRecord, Snapshot};
use crate::verify::tests::flown_route;
use crate::verify::{self, RunInputs, parse_csv, verify_run, verify_series};

fn rehash(doc: &mut Value) {
    doc["integrity"]["report_sha256"] = json!(report::report_sha256(doc));
}

fn check<'a>(v: &'a verify::Verification, name: &str) -> Vec<&'a verify::Check> {
    v.checks.iter().filter(|c| c.name == name).collect()
}

fn failed(v: &verify::Verification) -> Vec<&'static str> {
    v.failures().iter().map(|c| c.name).collect()
}

/// Frames of a flight along `route_text`: steady 16.6667 ms with a 25 ms
/// frame every 97 frames and one streaming frame at 500, stopped after
/// `fly_s` seconds of route time (the full route when `fly_s >= duration`).
fn flight(route_text: &str, fly_s: f64) -> (Vec<FrameSample>, f64) {
    let r = FlightRoute::parse(route_text).unwrap();
    let sp = ArcSpline::build(&r.waypoints).unwrap();
    let v = r.speed_mps(sp.total_len());
    let (mut t, mut route_t, mut i, mut out) = (0.0f64, 0.0f64, 0u64, Vec::new());
    let stop = fly_s.min(r.duration_s);
    while route_t < stop {
        let raw = if i % 97 == 0 { 25.0 } else { 16.6667 };
        let dt = (raw * 1e4f64).round() / 1e4;
        let stall = i == 500;
        if !stall {
            route_t += dt / 1000.0;
        }
        t += dt;
        let s = (v * route_t.min(r.duration_s)).min(sp.total_len());
        out.push(FrameSample {
            elapsed_ms: t,
            dt_ms: dt,
            pos: sp.sample_pos(s),
            sys_pause: if stall { 2 } else { 0 },
            live: !stall,
        });
        i += 1;
    }
    (out, route_t)
}

/// A run written exactly like `verify::tests::honest_run` / the `.asi`.
fn honest_on(route_text: &str, fly_s: f64, valid: bool) -> (String, String, Value) {
    let r = FlightRoute::parse(route_text).unwrap();
    let sp = ArcSpline::build(&r.waypoints).unwrap();
    let (frames, route_t) = flight(route_text, fly_s);
    let mut rep: RunReport = sample_report(1, 60.0, valid);
    rep.telemetry.samples.truncate(10);
    rep.route = flown_route(&r, sp.total_len(), route_text, &Config::default());
    rep.route_time_s = route_t;
    rep.integrity.route_sha256 = rep.route.sha256.clone();
    let n = frames.len() as u64;
    rep.frame_generation = FrameGenCheck::measured(n - 2, 1, n);
    rep.background = Some(crate::background::tests::sample_load(2.1, Some(400.0)));
    let (csv, doc) = finish_run(&mut rep, &frames, &Config::default()).unwrap();
    (serde_json::to_string_pretty(&doc).unwrap(), csv, doc)
}

fn shipped(i: usize) -> &'static str {
    SHIPPED_ROUTES[i].1
}

fn run_inputs<'a>(json: &'a str, csv: Option<&'a [u8]>, route: Option<&'a [u8]>) -> RunInputs<'a> {
    RunInputs { json, csv, route, ..Default::default() }
}

fn page_data(html: &str) -> Value {
    let open = r#"<script type="application/json" id="bf-data">"#;
    let start = html.find(open).unwrap() + open.len();
    let end = start + html[start..].find("</script>").unwrap();
    serde_json::from_str(&html[start..end]).unwrap()
}

// ---------------------------------------------------------------------------
// B01: a "valid" run with frames = 0 and no CSV passed the verifier.

#[test]
fn b01_a_run_without_its_csv_fails_and_a_valid_run_needs_frames() {
    let (json, csv, mut doc) = honest_on(shipped(0), 99.0, true);
    let v = verify_run(&run_inputs(&json, Some(csv.as_bytes()), Some(shipped(0).as_bytes())));
    assert!(v.passed(), "{}", v.to_text());
    // Fabricated: 999 fps, `frames` set to 0, hash recomputed, CSV withheld.
    doc["frames"] = json!(0);
    doc["avg_fps"] = json!(999.0);
    doc["native_engine_fps"] = json!(999.0);
    doc["low_1pct_avg_fps"] = json!(950.0);
    rehash(&mut doc);
    let text = doc.to_string();
    let v = verify_run(&run_inputs(&text, None, Some(shipped(0).as_bytes())));
    let row = html::report_run("A", &html::RunFiles { file: "run_01.json", json: &text, csv: None, route: Some(shipped(0).as_bytes()) }).unwrap();
    assert!(!v.passed() && row.verified == Some(false), "{}", v.to_text());
    assert!(failed(&v).contains(&"csv"), "{}", v.to_text());
    assert!(failed(&v).contains(&"schema"), "valid with 0 frames:\n{}", v.to_text());
    // Even an honest run fails without its CSV.
    let v = verify_run(&run_inputs(&json, None, Some(shipped(0).as_bytes())));
    assert_eq!(check(&v, "csv")[0].ok, Some(false), "{}", v.to_text());
    // A CSV without rows: every metric must be null.
    let mut zero = sample_report(1, 60.0, false);
    zero.telemetry = report::Telemetry::default();
    fly(&mut zero, &[]);
    let (zcsv, zdoc) = finish_run(&mut zero, &[], &Config::default()).unwrap();
    let mut forged = zdoc.clone();
    forged["avg_fps"] = json!(144.0);
    forged["native_engine_fps"] = json!(144.0);
    rehash(&mut forged);
    let v = verify_run(&run_inputs(&forged.to_string(), Some(zcsv.as_bytes()), None));
    assert!(failed(&v).contains(&"stats_recomputed"), "{}", v.to_text());
}

// ---------------------------------------------------------------------------
// B02: series members that were hashed but never recomputed.

#[test]
fn b02_every_member_of_the_series_summary_is_recomputed() {
    let c = Config::default();
    let mut runs: Vec<(String, Value)> = (1..=3)
        .map(|i| (format!("run_{i:02}.json"), sample_report(i, 60.0 + f64::from(i), true).to_json(&c)))
        .collect();
    let mut pre = sample_report(0, 30.0, false);
    pre.is_warmup_run = true;
    runs.insert(0, ("prewarm.json".into(), pre.to_json(&c)));
    let sum = series::series_summary(&runs, 3, vec![]);
    let v = verify_series(&sum.to_string(), &runs);
    assert!(v.passed(), "{}", v.to_text());
    for (ptr, val) in [
        ("/runs_valid", json!(9)),
        ("/runs_completed", json!(9)),
        ("/prewarm/valid", json!(true)),
        ("/prewarm/avg_fps", json!(140.0)),
        ("/integrity/runs/0/report_sha256", json!("0".repeat(64))),
        ("/label", json!("someone-else")),
        ("/host_exe", json!("Other.exe")),
        ("/route/name", json!("other_route")),
        ("/series_id", json!("19990101-000000Z_x")),
    ] {
        let mut e = sum.clone();
        *e.pointer_mut(ptr).unwrap() = val;
        e["integrity"]["summary_sha256"] = json!(series::summary_sha256(&e));
        let v = verify_series(&e.to_string(), &runs);
        assert_eq!(failed(&v), vec!["summary_recomputed"], "{ptr}:\n{}", v.to_text());
    }
    // An added member is named too.
    let mut e = sum.clone();
    e["extra"] = json!(1);
    e["integrity"]["summary_sha256"] = json!(series::summary_sha256(&e));
    let v = verify_series(&e.to_string(), &runs);
    assert!(check(&v, "summary_recomputed")[0].detail.starts_with("extra differ"), "{}", v.to_text());
    // runs_planned is what the run documents say.
    let mut e = sum.clone();
    e["runs_planned"] = json!(5);
    e["integrity"]["summary_sha256"] = json!(series::summary_sha256(&e));
    let v = verify_series(&e.to_string(), &runs);
    assert_eq!(failed(&v), vec!["runs_planned"], "{}", v.to_text());
    let mut odd = runs.clone();
    odd[2].1["run"]["of"] = json!(4);
    rehash(&mut odd[2].1);
    let sum2 = series::series_summary(&odd, 3, vec![]);
    let v = verify_series(&sum2.to_string(), &odd);
    assert_eq!(failed(&v), vec!["runs_planned"], "{}", v.to_text());
    assert!(check(&v, "runs_planned")[0].detail.contains("disagree"), "{}", v.to_text());
    // A summary written by another version still verifies (mod is the writer's).
    let mut e = sum.clone();
    e["mod"]["version"] = json!("0.0.1");
    e["integrity"]["summary_sha256"] = json!(series::summary_sha256(&e));
    assert!(verify_series(&e.to_string(), &runs).passed());
}

// ---------------------------------------------------------------------------
// B03: one run per side had a "noise" of 0 %.

#[test]
fn b03_single_run_sides_give_no_verdict() {
    let c = Config::default();
    let side = |fps: f64| {
        let runs = vec![("run_01.json".to_owned(), sample_report(1, fps, true).to_json(&c))];
        series::series_summary(&runs, 1, vec![])
    };
    let (a, b) = (side(60.0), side(60.01));
    let cmp = series::compare(&a, &b);
    let m = &cmp["metrics"]["avg_fps"];
    assert_eq!(m["beyond_noise"], Value::Null, "{m}");
    let txt = series::compare_txt(&cmp);
    let line = txt.lines().find(|l| l.starts_with("avg_fps")).unwrap_or("");
    assert!(line.contains("no verdict (too few runs)"), "{txt}");
}

// ---------------------------------------------------------------------------
// B04: settings comparability ignored the end-of-measurement snapshot.

#[test]
fn b04_a_settings_change_during_the_measurement_is_a_mismatch() {
    let c = Config::default();
    let r1 = sample_report(1, 60.0, true);
    let mut r2 = sample_report(2, 60.0, true);
    let mut ultra = settings::tests::sample_snapshot().to_json();
    ultra["graphics"]["hairQuality"] = json!("Ultra");
    ultra["graphics"]["textureQuality"] = json!("Low");
    r2.settings = SettingsRecord {
        start: Ok(settings::tests::sample_snapshot()),
        end: Ok(Snapshot::from_json(&ultra).unwrap()),
        prewarm: None,
    };
    let runs = vec![("run_01.json".to_owned(), r1.to_json(&c)), ("run_02.json".to_owned(), r2.to_json(&c))];
    let sum = series::series_summary(&runs, 2, vec![]);
    assert_eq!(sum["comparability"]["settings"], json!(settings::MISMATCH), "{:#}", sum["comparability"]);
    assert!(!sum["warnings"].as_array().unwrap().is_empty());
}

#[test]
fn b04_the_report_page_calls_a_mid_run_settings_change_no_fair_match() {
    let c = Config::default();
    let side = |group: &str, changed: bool| {
        let mut r = sample_report(1, 60.0, true);
        if changed {
            let mut ultra = settings::tests::sample_snapshot().to_json();
            ultra["graphics"]["hairQuality"] = json!("Ultra");
            r.settings.end = Ok(Snapshot::from_json(&ultra).unwrap());
        }
        html::ReportRun { group: group.into(), file: "run_01.json".into(), doc: r.to_json(&c), frames: Vec::new(), verified: Some(true), collectors: Vec::new() }
    };
    let page = html::render(&[side("A", false), side("B", true)], "2026-12-13T00:00:00Z").unwrap();
    let d = page_data(&page);
    assert_ne!(d["groups"][1]["settings_vs_a"]["verdict"], json!(settings::FAIR_MATCH), "{:#}", d["groups"][1]["settings_vs_a"]);
}

// ---------------------------------------------------------------------------
// B05: a genuine watchdog-ended run failed the telemetry check.

#[test]
fn b05_a_genuine_engine_stall_run_verifies() {
    // 20 s of frames, then no frame for 15 s: the watchdog ends the run.
    // The sampler kept polling, so the telemetry runs to ~35 s.
    let mut rep = sample_report(1, 60.0, false);
    rep.invalid_reason = Some(crate::reasons::ENGINE_STALL.into());
    let mut t = 0.0;
    let frames: Vec<FrameSample> = (0..1200)
        .map(|i| {
            t += 16.6667;
            FrameSample { elapsed_ms: t, dt_ms: 16.6667, pos: Vec3::new(i as f32 * 0.1, 0.0, 5.0), sys_pause: 0, live: true }
        })
        .collect();
    rep.telemetry.samples = (0..=70)
        .map(|k| report::TelemetrySample {
            t_s: f64::from(k) * 0.5,
            vram_mb: Some(5000.0),
            shared_vram_mb: Some(300.0),
            process_ram_mb: 6000.0,
            commit_mb: 9000.0,
        })
        .collect();
    fly(&mut rep, &frames);
    let (csv, doc) = finish_run(&mut rep, &frames, &Config::default()).unwrap();
    let json = serde_json::to_string_pretty(&doc).unwrap();
    let v = verify_run(&run_inputs(&json, Some(csv.as_bytes()), None));
    assert!(v.passed(), "{}", v.to_text());
    assert!(doc["notes"].as_array().unwrap().iter().any(|n| n.as_str().is_some_and(|n| n.contains("after the last measured frame left out"))));
}

// ---------------------------------------------------------------------------
// B06 / B07: the published schema and what the writer emits.

fn schema() -> Value {
    serde_json::from_str(include_str!("../../../docs/schema/run.v1.schema.json")).unwrap()
}

#[test]
fn b06_schema_background_columns_are_what_the_writer_emits() {
    let s = schema();
    let columns = s.pointer("/properties/background/properties/columns/enum").expect("background.columns in the schema");
    let mut r = sample_report(1, 60.0, true);
    r.background = Some(crate::background::tests::sample_load(1.0, Some(400.0)));
    let doc = r.to_json(&Config::default());
    assert_eq!(doc["background"]["columns"], columns[0]);
    // Older documents: the same columns without the ones appended since.
    assert_eq!(columns, &json!(crate::background::COLUMN_COUNTS.map(|n| &crate::background::COLUMNS[..n])));
}

#[test]
fn b07_a_prewarm_only_process_meets_the_schema_minimum_of_run_of() {
    let mut w = Vec::new();
    let mut cfg = Config::default();
    cfg.apply_env(
        |k| match k {
            "VIRAGE_RUNS" => Some("0".into()),
            "VIRAGE_WARMUP_RUNS" => Some("1".into()),
            _ => None,
        },
        &mut w,
    );
    assert!(w.is_empty(), "{w:?}");
    assert_eq!((cfg.measured_runs, cfg.warmup_runs_effective()), (0, 1), "{w:?}");
    let mut pre = sample_report(0, 60.0, true);
    pre.is_warmup_run = true;
    pre.runs_planned = cfg.measured_runs;
    let doc = pre.to_json(&cfg);
    validate_run(&doc).unwrap();
    let min = schema()["properties"]["run"]["properties"]["of"]["minimum"].as_u64().unwrap();
    assert!(doc["run"]["of"].as_u64().unwrap() >= min);
}

// ---------------------------------------------------------------------------
// B08: the route members were taken from the document, not the route file.

#[test]
fn b08_route_members_come_from_the_route_file() {
    let (_, csv, base) = honest_on(shipped(0), 99.0, true);
    let mut doc = base.clone();
    doc["restore_error_m"] = json!(3.5);
    doc["restore"]["player"] = json!(false);
    rehash(&mut doc);
    let v = verify_run(&run_inputs(&doc.to_string(), Some(csv.as_bytes()), Some(shipped(0).as_bytes())));
    assert!(check(&v, "restore").iter().any(|c| c.ok == Some(false)), "{}", v.to_text());
    // The mode says camera now: the restore check still runs (the file
    // says player flight), and the edited members are named.
    doc["route"]["mode"] = json!("camera");
    doc["route"]["name"] = json!("some_other_route");
    doc["route"]["duration_s"] = json!(30.0);
    doc["route"]["speed_kmh"] = json!(50.0);
    rehash(&mut doc);
    let v = verify_run(&run_inputs(&doc.to_string(), Some(csv.as_bytes()), Some(shipped(0).as_bytes())));
    let f = failed(&v);
    assert!(f.contains(&"restore") && f.contains(&"route_members"), "{}", v.to_text());
    let detail = &check(&v, "route_members")[0].detail;
    for k in ["route.name", "route.mode", "route.duration_s", "route.speed_kmh"] {
        assert!(detail.contains(k), "{k}: {detail}");
    }
    // Each member alone, and the environment.
    for (ptr, val) in [
        ("/route/warmup_s", json!(1.0)),
        ("/route/length_m", json!(10.0)),
        ("/route/waypoints", json!(3)),
        ("/route/disable_dof", json!(!base["route"]["disable_dof"].as_bool().unwrap())),
        ("/route/time_of_day", json!("03:00")),
        ("/route/weather", json!("thunder")),
    ] {
        let mut d = base.clone();
        *d.pointer_mut(ptr).unwrap() = val;
        rehash(&mut d);
        let v = verify_run(&run_inputs(&d.to_string(), Some(csv.as_bytes()), Some(shipped(0).as_bytes())));
        assert!(failed(&v).contains(&"route_members"), "{ptr}:\n{}", v.to_text());
    }
    // A weather the title did not take is recorded as null: that is fine.
    let mut d = base.clone();
    d["route"]["weather"] = Value::Null;
    rehash(&mut d);
    let v = verify_run(&run_inputs(&d.to_string(), Some(csv.as_bytes()), Some(shipped(0).as_bytes())));
    assert!(!failed(&v).contains(&"route_members"), "{}", v.to_text());
}

// ---------------------------------------------------------------------------
// B09: an aborted run marked valid passed without the route file.

#[test]
fn b09_an_aborted_run_marked_valid_fails_on_its_route_time() {
    let custom: &'static str = shipped(0).replacen("name city_60s", "name my_custom_60s", 1).leak();
    let (_, csv, base) = honest_on(custom, 30.0, false);
    assert_eq!(base["invalid_reason"], json!("user_abort"));
    // The untouched invalid run verifies.
    let v = verify_run(&run_inputs(&base.to_string(), Some(csv.as_bytes()), None));
    assert!(v.passed(), "{}", v.to_text());
    let route_time = base["route_time_s"].as_f64().unwrap();
    for claimed in [route_time, 60.0] {
        let mut doc = base.clone();
        doc["valid"] = json!(true);
        doc["invalid_reason"] = Value::Null;
        doc["route_time_s"] = json!(claimed);
        rehash(&mut doc);
        let v = verify_run(&run_inputs(&doc.to_string(), Some(csv.as_bytes()), None));
        assert!(failed(&v).contains(&"route_time"), "claimed {claimed}:\n{}", v.to_text());
    }
    // The run ended by a full frame buffer counted one frame it could not store.
    let mut doc = base.clone();
    doc["invalid_reason"] = json!(crate::reasons::FRAME_BUFFER_FULL);
    doc["route_time_s"] = json!(report::round(route_time + 0.0167, 4));
    rehash(&mut doc);
    let v = verify_run(&run_inputs(&doc.to_string(), Some(csv.as_bytes()), None));
    assert!(check(&v, "route_time")[0].ok == Some(true), "{}", v.to_text());
}

// ---------------------------------------------------------------------------
// B10: the inst_fps column was neither parsed nor checked.

#[test]
fn b10_the_inst_fps_column_is_parsed_and_checked() {
    let (_, csv, doc) = honest_on(shipped(0), 99.0, true);
    let edit = |value: &str| -> String {
        csv.lines()
            .map(|l| {
                let mut f: Vec<String> = l.split(',').map(str::to_owned).collect();
                if f.len() == 9 && f[0] == "7" {
                    f[3] = value.into();
                }
                f.join(",") + "\n"
            })
            .collect()
    };
    let garbage = edit("not-a-number");
    assert!(parse_csv(&garbage).is_err());
    for (edited, name) in [(garbage, "csv_format"), (edit("999.00"), "csv_inst_fps")] {
        let mut d = doc.clone();
        d["integrity"]["csv_sha256"] = json!(sha256_hex(edited.as_bytes()));
        rehash(&mut d);
        let v = verify_run(&run_inputs(&d.to_string(), Some(edited.as_bytes()), Some(shipped(0).as_bytes())));
        assert!(failed(&v).contains(&name), "{name}:\n{}", v.to_text());
    }
}

// ---------------------------------------------------------------------------
// B11: a line break in a CSV meta value made a genuine CSV fail.

#[test]
fn b11_a_line_break_in_a_meta_value_stays_verifiable() {
    let mut rep = sample_report(1, 60.0, true);
    rep.settings = SettingsRecord::unavailable("settings reader off:\nsecond line of the reason");
    let frames = sample_frames(60.0, false);
    fly(&mut rep, &frames);
    let (csv, doc) = finish_run(&mut rep, &frames, &Config::default()).unwrap();
    let json = serde_json::to_string_pretty(&doc).unwrap();
    let v = verify_run(&run_inputs(&json, Some(csv.as_bytes()), None));
    assert!(v.passed(), "{}", v.to_text());
}

// ---------------------------------------------------------------------------
// B12: constant members and the INI rules were never compared.

#[test]
fn b12_constants_and_ini_rules_are_checked() {
    let (_, csv, base) = honest_on(shipped(0), 99.0, true);
    let run = |d: &Value| verify_run(&run_inputs(&d.to_string(), Some(csv.as_bytes()), Some(shipped(0).as_bytes())));
    for (ptr, val) in [
        ("/measurement/frame_generation_counted", json!(true)),
        ("/measurement/frame_source", json!("present_events")),
        ("/cold_cache/spike_ms", json!(1000.0)),
        ("/definitions/percentiles", json!("p99_ms is the average of the fastest 99 % of frames")),
        ("/telemetry/interval_s", json!(0.25)),
        ("/warmup/excluded_from_stats", json!(false)),
    ] {
        let mut d = base.clone();
        *d.pointer_mut(ptr).unwrap() = val;
        rehash(&mut d);
        assert!(failed(&run(&d)).contains(&"constants"), "{ptr}");
    }
    // Strict mode: the CSV holds a streaming frame, so strict was off.
    let mut d = base.clone();
    d["config"]["strict_sys_pause"] = json!(true);
    rehash(&mut d);
    assert!(failed(&run(&d)).contains(&"config_rules"));
    // A limit below the recorded streaming wait (one frame of 16.6667 ms).
    let mut d = base.clone();
    d["config"]["max_streaming_pause_ms"] = json!(10.0);
    rehash(&mut d);
    let v = run(&d);
    assert!(failed(&v).contains(&"config_rules"), "{}", v.to_text());
    let mut d = base.clone();
    d["config"]["max_streaming_pause_ms"] = json!(16.6667);
    rehash(&mut d);
    assert!(!failed(&run(&d)).contains(&"config_rules"), "a wait exactly at the limit is recorded");
    // A document of another version: the constants are not compared.
    let mut d = base.clone();
    d["mod"]["version"] = json!("0.0.1");
    d["definitions"]["percentiles"] = json!("older wording");
    rehash(&mut d);
    let v = run(&d);
    assert_eq!(check(&v, "constants")[0].ok, None, "{}", v.to_text());
}

// ---------------------------------------------------------------------------
// B13: report.html aggregated a run that failed verification.

#[test]
fn b13_report_aggregates_leave_out_runs_that_failed_the_verifier() {
    let (json_a, csv_a, _) = honest_on(shipped(0), 99.0, true);
    let (_, csv_b, mut doc_b) = honest_on(shipped(0), 99.0, true);
    doc_b["avg_fps"] = json!(90.0);
    doc_b["native_engine_fps"] = json!(90.0);
    rehash(&mut doc_b);
    let json_b = doc_b.to_string();
    let route = Some(shipped(0).as_bytes());
    let a = html::report_run("A", &html::RunFiles { file: "run_01.json", json: &json_a, csv: Some(csv_a.as_bytes()), route }).unwrap();
    let b = html::report_run("B", &html::RunFiles { file: "run_01.json", json: &json_b, csv: Some(csv_b.as_bytes()), route }).unwrap();
    assert_eq!((a.verified, b.verified), (Some(true), Some(false)));
    let page = html::render(&[a, b], "2026-12-13T00:00:00Z").unwrap();
    let d = page_data(&page);
    let m = &d["groups"][1]["compare"]["metrics"]["avg_fps"];
    assert!(d["groups"][1]["summary"]["runs_valid"] == json!(0) || m.is_null(), "{m}");
}

// ---------------------------------------------------------------------------
// Further checks of the fixed verifier.

#[test]
fn honest_documents_pass_every_new_check() {
    let (json, csv, _) = honest_on(shipped(0), 99.0, true);
    let v = verify_run(&run_inputs(&json, Some(csv.as_bytes()), Some(shipped(0).as_bytes())));
    for name in ["route_members", "constants", "flown_m", "csv_inst_fps", "config_rules", "route_time", "privacy", "route_complete", "restore"] {
        assert_eq!(check(&v, name).first().and_then(|c| c.ok), Some(true), "{name}:\n{}", v.to_text());
    }
}

#[test]
fn edited_flown_distance_utc_or_paths_are_caught() {
    let (_, csv, base) = honest_on(shipped(0), 99.0, true);
    let run = |d: &Value| verify_run(&run_inputs(&d.to_string(), Some(csv.as_bytes()), Some(shipped(0).as_bytes())));
    let mut d = base.clone();
    d["flown_m"] = json!(base["flown_m"].as_f64().unwrap() + 100.0);
    rehash(&mut d);
    assert!(failed(&run(&d)).contains(&"flown_m"));
    let mut d = base.clone();
    d["run"]["measurement_start_utc"] = json!("yesterday");
    rehash(&mut d);
    assert!(failed(&run(&d)).contains(&"schema"));
    let mut d = base.clone();
    d["run"]["measurement_start_utc"] = json!("2026-12-13T14:33:25.123Z");
    rehash(&mut d);
    assert!(run(&d).passed());
    // Any absolute path, not only a profile path, even with a fresh hash.
    for (ptr, path) in [("/system/host_exe", r"D:\Games\GTA6\GTA6.exe"), ("/run/label", r"\\nas\bench")] {
        let mut d = base.clone();
        *d.pointer_mut(ptr).unwrap() = json!(path);
        rehash(&mut d);
        let v = run(&d);
        let c = check(&v, "privacy");
        assert!(c[0].ok == Some(false) && c[0].detail.starts_with("absolute path at"), "{ptr}:\n{}", v.to_text());
    }
}

#[test]
fn first_flights_are_flagged_in_the_series() {
    let c = Config::default();
    let runs: Vec<(String, Value)> = (1..=2)
        .map(|i| {
            let mut r = sample_report(i, 60.0, true);
            r.first_flight_in_process = i == 1;
            (format!("run_{i:02}.json"), r.to_json(&c))
        })
        .collect();
    assert_eq!(runs[0].1["first_flight_in_process"], json!(true));
    // The sample runs plan 3 measured runs (`run.of`).
    let sum = series::series_summary(&runs, 3, vec![]);
    assert_eq!(sum["comparability"]["cold_start_runs"], json!([1]));
    assert!(sum["warnings"].as_array().unwrap().iter().any(|w| w.as_str().is_some_and(|w| w.starts_with("run 1: first flight of its game process"))), "{:#}", sum["warnings"]);
    assert!(series::series_txt(&sum).contains(" | COLD START runs 1\n"), "{}", series::series_txt(&sum));
    let v = verify_series(&sum.to_string(), &runs);
    assert!(v.passed(), "{}", v.to_text());
    let wrong = series::series_summary(&runs, 2, vec![]);
    assert_eq!(failed(&verify_series(&wrong.to_string(), &runs)), vec!["runs_planned"]);
}

#[test]
fn genuine_edge_documents_round_trip() {
    let c = Config::default();
    // Zero frames (aborted before the first measured frame), no telemetry.
    let mut zero = sample_report(1, 60.0, false);
    zero.telemetry = report::Telemetry::default();
    fly(&mut zero, &[]);
    let (csv, doc) = finish_run(&mut zero, &[], &c).unwrap();
    assert_eq!((doc["frames"].clone(), doc["avg_fps"].clone()), (json!(0), Value::Null));
    let json = serde_json::to_string_pretty(&doc).unwrap();
    let v = verify_run(&run_inputs(&json, Some(csv.as_bytes()), None));
    assert!(v.passed(), "{}", v.to_text());
    // One frame.
    let mut one = sample_report(1, 60.0, false);
    one.telemetry = report::Telemetry::default();
    let f = [FrameSample { elapsed_ms: 16.6667, dt_ms: 16.6667, pos: Vec3::new(0.0, 0.0, 0.0), sys_pause: 0, live: true }];
    fly(&mut one, &f);
    let (csv, doc) = finish_run(&mut one, &f, &c).unwrap();
    let json = serde_json::to_string_pretty(&doc).unwrap();
    let v = verify_run(&run_inputs(&json, Some(csv.as_bytes()), None));
    assert!(v.passed(), "{}", v.to_text());
    // Settings never read, background null, FG unavailable.
    let mut bare = sample_report(1, 60.0, true);
    bare.settings = SettingsRecord::default();
    bare.background = None;
    bare.frame_generation = FrameGenCheck::unavailable("access denied");
    let frames = sample_frames(60.0, true);
    fly(&mut bare, &frames);
    let (csv, doc) = finish_run(&mut bare, &frames, &c).unwrap();
    let json = serde_json::to_string_pretty(&doc).unwrap();
    let v = verify_run(&run_inputs(&json, Some(csv.as_bytes()), None));
    assert!(v.passed(), "{}", v.to_text());
    // Key order and whitespace do not change the hash; an added member does.
    let mut keys: Vec<(String, Value)> = doc.as_object().unwrap().clone().into_iter().collect();
    keys.reverse();
    let reordered = format!("{{{}}}", keys.iter().map(|(k, v)| format!("{}:{}", json!(k), v)).collect::<Vec<_>>().join(",\n  "));
    let back: Value = serde_json::from_str(&reordered).unwrap();
    assert_eq!(report::report_sha256(&back), doc["integrity"]["report_sha256"].as_str().unwrap());
    let mut added = doc.clone();
    added["extra"] = json!(1);
    assert_ne!(report::report_sha256(&added), doc["integrity"]["report_sha256"].as_str().unwrap());
}

// ---------------------------------------------------------------------------
// B06: the published schema validates whole documents of the writer.

/// A minimal JSON Schema (2020-12) validator for exactly the keywords
/// `run.v1.schema.json` uses; any other keyword or pattern panics, so the
/// test cannot silently skip a rule.
fn schema_errors(root: &Value, s: &Value, v: &Value, at: &str, errs: &mut Vec<String>) {
    let node = s.as_object().unwrap_or_else(|| panic!("schema node at {at} is not an object"));
    for (k, kv) in node {
        match k.as_str() {
            "$ref" => {
                let ptr = kv.as_str().and_then(|r| r.strip_prefix('#')).expect("local $ref");
                let target = root.pointer(ptr).unwrap_or_else(|| panic!("unresolved $ref {ptr}"));
                schema_errors(root, target, v, at, errs);
            }
            "type" => {
                let types: Vec<&str> = match kv {
                    Value::String(t) => vec![t.as_str()],
                    Value::Array(a) => a.iter().map(|t| t.as_str().expect("type name")).collect(),
                    _ => panic!("type at {at}"),
                };
                let ok = types.iter().any(|t| match *t {
                    "object" => v.is_object(),
                    "array" => v.is_array(),
                    "string" => v.is_string(),
                    "boolean" => v.is_boolean(),
                    "null" => v.is_null(),
                    "number" => v.is_number(),
                    "integer" => v.as_f64().is_some_and(|x| x.fract() == 0.0),
                    other => panic!("type {other} at {at}"),
                });
                if !ok {
                    errs.push(format!("{at}: {v} is not of type {kv}"));
                }
            }
            "required" => {
                if let Some(o) = v.as_object() {
                    for r in kv.as_array().expect("required list") {
                        if !o.contains_key(r.as_str().expect("required name")) {
                            errs.push(format!("{at}: required member {r} missing"));
                        }
                    }
                }
            }
            "properties" => {
                if let Some(o) = v.as_object() {
                    for (pk, ps) in kv.as_object().expect("properties") {
                        if let Some(pv) = o.get(pk) {
                            schema_errors(root, ps, pv, &format!("{at}/{pk}"), errs);
                        }
                    }
                }
            }
            "additionalProperties" => {
                if let Some(o) = v.as_object() {
                    let known = node.get("properties").and_then(Value::as_object);
                    for (pk, pv) in o {
                        if known.is_some_and(|p| p.contains_key(pk)) {
                            continue;
                        }
                        match kv {
                            Value::Bool(true) => {}
                            Value::Bool(false) => errs.push(format!("{at}: member {pk} not allowed")),
                            sub => schema_errors(root, sub, pv, &format!("{at}/{pk}"), errs),
                        }
                    }
                }
            }
            "enum" => {
                if !kv.as_array().expect("enum list").contains(v) {
                    errs.push(format!("{at}: {v} not in {kv}"));
                }
            }
            "const" => {
                if !crate::verify::json_close(kv, v) {
                    errs.push(format!("{at}: {v} is not the constant {kv}"));
                }
            }
            "minimum" | "maximum" => {
                if let (Some(x), Some(bound)) = (v.as_f64(), kv.as_f64())
                    && ((k == "minimum" && x < bound) || (k == "maximum" && x > bound))
                {
                    errs.push(format!("{at}: {x} outside the {k} {bound}"));
                }
            }
            "items" => {
                if let Some(a) = v.as_array() {
                    for (i, x) in a.iter().enumerate() {
                        schema_errors(root, kv, x, &format!("{at}/{i}"), errs);
                    }
                }
            }
            "minItems" | "maxItems" => {
                if let (Some(a), Some(n)) = (v.as_array(), kv.as_u64()) {
                    let len = a.len() as u64;
                    if (k == "minItems" && len < n) || (k == "maxItems" && len > n) {
                        errs.push(format!("{at}: {len} items, {k} {n}"));
                    }
                }
            }
            "pattern" => {
                if let Some(text) = v.as_str() {
                    let b = text.as_bytes();
                    let ok = match kv.as_str().expect("pattern") {
                        "^[0-9a-f]{64}$" => b.len() == 64 && b.iter().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c)),
                        r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{3}Z$" => {
                            b.len() == 24
                                && b.iter().enumerate().all(|(i, &c)| match i {
                                    4 | 7 => c == b'-',
                                    10 => c == b'T',
                                    13 | 16 => c == b':',
                                    19 => c == b'.',
                                    23 => c == b'Z',
                                    _ => c.is_ascii_digit(),
                                })
                        }
                        other => panic!("pattern {other} at {at} not supported by this test"),
                    };
                    if !ok {
                        errs.push(format!("{at}: {text} does not match {kv}"));
                    }
                }
            }
            // Annotations.
            "description" | "title" | "format" | "$schema" | "$id" | "$defs" => {}
            other => panic!("schema keyword {other} at {at} not supported by this test"),
        }
    }
}

fn schema_check(doc: &Value) -> Vec<String> {
    let root = schema();
    let mut errs = Vec::new();
    schema_errors(&root, &root, doc, "", &mut errs);
    errs
}

#[test]
fn b06_the_schema_validates_every_kind_of_document() {
    let c = Config::default();
    // An honest valid run with background and settings, measured start set.
    let (_, _, honest) = honest_on(shipped(0), 99.0, true);
    let mut started = honest.clone();
    started["run"]["measurement_start_utc"] = json!("2026-12-13T14:33:31.612Z");
    started["first_flight_in_process"] = json!(true);
    // Skipped: no frame, settings unavailable, background null.
    let mut skipped = sample_report(1, 60.0, false);
    skipped.telemetry = report::Telemetry::default();
    skipped.settings = SettingsRecord::unavailable("title build not verified");
    skipped.background = None;
    fly(&mut skipped, &[]);
    let (_, skipped) = finish_run(&mut skipped, &[], &c).unwrap();
    // A process that flies only the prewarm run: run.of = 0.
    let cfg0 = Config { measured_runs: 0, warmup_runs: Some(1), ..Config::default() };
    let mut pre = sample_report(0, 60.0, true);
    pre.is_warmup_run = true;
    pre.runs_planned = 0;
    let frames = sample_frames(60.0, true);
    fly(&mut pre, &frames);
    let (_, pre) = finish_run(&mut pre, &frames, &cfg0).unwrap();
    // Frame generation not measurable.
    let mut nofg = sample_report(2, 60.0, true);
    nofg.frame_generation = FrameGenCheck::unavailable("access denied");
    let frames = sample_frames(60.0, false);
    fly(&mut nofg, &frames);
    let (_, nofg) = finish_run(&mut nofg, &frames, &c).unwrap();
    // Written before Windows' own CPU load, or only `dwm`, was recorded.
    let [_, before_dwm, before_windows] = crate::background::COLUMN_COUNTS.map(|n| {
        let mut d = started.clone();
        crate::background::tests::with_columns(&mut d["background"], n);
        d
    });
    for (name, doc) in [
        ("honest", &honest),
        ("started", &started),
        ("skipped", &skipped),
        ("prewarm_only", &pre),
        ("fg_unavailable", &nofg),
        ("before_dwm", &before_dwm),
        ("before_windows", &before_windows),
    ] {
        validate_run(doc).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let errs = schema_check(doc);
        assert!(errs.is_empty(), "{name}: {errs:#?}");
    }
    assert_eq!(pre["run"]["of"], json!(0));
    assert!(skipped["background"].is_null() && skipped["avg_fps"].is_null());
    // The validator is not vacuous: each edit is one schema violation.
    for (ptr, val, needle) in [
        ("/run/of", json!(-1), "/run/of"),
        ("/background/columns/0", json!("t"), "/background/columns"),
        ("/integrity/csv_sha256", json!("ABC"), "/integrity/csv_sha256"),
        ("/run/measurement_start_utc", json!("2026-12-13T14:33:31Z"), "/run/measurement_start_utc"),
        ("/first_flight_in_process", json!("yes"), "/first_flight_in_process"),
        ("/flown_m", Value::Null, "/flown_m"),
        ("/invalid_reason", json!("crashed"), "/invalid_reason"),
    ] {
        let mut d = started.clone();
        *d.pointer_mut(ptr).unwrap() = val;
        let errs = schema_check(&d);
        assert!(errs.iter().any(|e| e.starts_with(needle)), "{ptr}: {errs:#?}");
    }
    let mut d = started.clone();
    d.as_object_mut().unwrap().remove("flown_m");
    assert!(schema_check(&d).iter().any(|e| e.contains("required member \"flown_m\"")));
}
