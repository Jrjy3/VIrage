// SPDX-License-Identifier: GPL-3.0-or-later
//! Results folder scanning, verification summary, live A/B settings comparison,
//! and one-click offline `report.html` generation for the companion GUI.

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use virage_model::{folder, settings, verify};
use serde_json::Value;

use crate::{ReportArgs, VerifyArgs, build_report, name_of, now_utc, verify_folder};

/// Summary row for one discovered series folder in the companion GUI table.
#[derive(Clone, Debug)]
pub struct SeriesRow {
    pub dir: PathBuf,
    pub name: String,
    pub route: String,
    pub valid_runs: usize,
    pub measured_runs: usize,
    pub has_prewarm: bool,
    pub avg_fps: Option<f64>,
    pub low_1pct_fps: Option<f64>,
    pub p99_ms: Option<f64>,
    pub seal: String,
    pub upscalers: String,
    pub story_intro: String,
    pub story_intro_running: bool,
    pub route_sha256: BTreeSet<String>,
    pub verified_runs: usize,
    pub total_runs: usize,
    pub series_problems: Vec<String>,
    pub all_passed: bool,
    pub selected: bool,
    /// All valid measured run documents `(label, doc)` (for full A/B `settings::compare`).
    pub valid_docs: Vec<(String, Value)>,
}

/// Difference row from `settings::compare`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingDiffRow {
    pub setting: String,
    pub values: Vec<String>,
}

/// Live A/B settings & comparability summary across the selected series rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComparisonPreview {
    pub verdict: String,
    pub sides: Vec<String>,
    pub differences: Vec<SettingDiffRow>,
    pub unknown: Vec<String>,
    pub warnings: Vec<String>,
}

/// Result of generating `report.html` from checked folders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportOutcome {
    pub out_path: PathBuf,
    pub passed: usize,
    pub total: usize,
    pub problems: usize,
}

fn format_value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) if a.len() == 2 && a.iter().all(Value::is_u64) => format!("{}x{}", a[0], a[1]),
        other => other.to_string(),
    }
}

fn dir_has_run_documents(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .any(|name| folder::run_number(&name).is_some())
}

/// Inspects a single series folder and returns a populated [`SeriesRow`], or
/// `None` if the directory holds no run documents.
pub fn inspect_series_folder(dir: &Path) -> Option<SeriesRow> {
    let (docs, unreadable) = folder::run_documents(dir);
    if docs.is_empty() && unreadable.is_empty() {
        return None;
    }
    let series_problems = folder::series_problems(dir, &docs, &unreadable);

    let mut verified_runs = 0usize;
    let mut valid_runs = 0usize;
    let mut measured_runs = 0usize;
    let mut has_prewarm = false;
    let mut fps_vals = Vec::new();
    let mut low1_vals = Vec::new();
    let mut p99_vals = Vec::new();
    let mut valid_seals: BTreeSet<String> = BTreeSet::new();
    let mut all_seals: BTreeSet<String> = BTreeSet::new();
    let mut valid_upscalers: BTreeSet<String> = BTreeSet::new();
    let mut all_upscalers: BTreeSet<String> = BTreeSet::new();
    let mut valid_upscalers_probed = false;
    let mut all_upscalers_probed = false;
    let mut valid_intros: BTreeSet<String> = BTreeSet::new();
    let mut all_intros: BTreeSet<String> = BTreeSet::new();
    let mut story_intro_running = false;
    let mut route_sha256: BTreeSet<String> = BTreeSet::new();
    let mut route = String::new();
    let mut valid_docs: Vec<(String, Value)> = Vec::new();
    let folder_name = name_of(dir);

    for (file, doc) in &docs {
        let is_warmup = doc.get("is_warmup_run") == Some(&Value::Bool(true));
        if is_warmup {
            has_prewarm = true;
        } else {
            measured_runs += 1;
        }

        let json_raw = std::fs::read_to_string(dir.join(file)).unwrap_or_default();
        let csv = std::fs::read(dir.join(file).with_extension("csv")).ok();
        let route_bytes = folder::route_file_of(dir, doc);
        let v = verify::verify_run(&verify::RunInputs {
            json: &json_raw,
            csv: csv.as_deref(),
            route: route_bytes.as_deref(),
            official_mod_sha256: &[],
            restore_tolerance_m: None,
            snapshot_dir: Some(dir),
        });
        if v.passed() {
            verified_runs += 1;
        }

        if route.is_empty()
            && let Some(r) = doc.pointer("/route/name").and_then(Value::as_str)
        {
            route = r.to_owned();
        }
        if !is_warmup {
            let valid = doc.get("valid") == Some(&Value::Bool(true));
            let seal = settings::seal_of(doc).map(str::to_owned);
            let intro = doc.get("story_intro").and_then(Value::as_str).map(str::to_owned);
            let upsc_arr = doc
                .get("upscalers")
                .filter(|u| !u.is_null())
                .and_then(|u| u.get("detected"))
                .and_then(Value::as_array);
            let record_upscalers = |probed: &mut bool, set: &mut BTreeSet<String>| {
                if let Some(arr) = upsc_arr {
                    *probed = true;
                    let mut any = false;
                    for u in arr {
                        if let Some(name) = u.as_str() {
                            set.insert(name.to_owned());
                            any = true;
                        }
                    }
                    if !any {
                        set.insert("none".to_owned());
                    }
                }
            };

            if valid {
                valid_runs += 1;
                valid_docs.push((format!("{folder_name}/{file}"), doc.clone()));
                if let Some(sha) = doc.pointer("/route/sha256").and_then(Value::as_str)
                    && !sha.is_empty()
                {
                    route_sha256.insert(sha.to_owned());
                }
                if intro.as_deref() == Some("running") {
                    story_intro_running = true;
                }
                if let Some(s) = &seal {
                    valid_seals.insert(s.clone());
                }
                if let Some(si) = &intro {
                    valid_intros.insert(si.clone());
                }
                record_upscalers(&mut valid_upscalers_probed, &mut valid_upscalers);
                if let Some(x) = doc.get("avg_fps").and_then(Value::as_f64) {
                    fps_vals.push(x);
                }
                if let Some(x) = doc.get("low_1pct_avg_fps").and_then(Value::as_f64) {
                    low1_vals.push(x);
                }
                if let Some(x) = doc.get("p99_ms").and_then(Value::as_f64) {
                    p99_vals.push(x);
                }
            }
            if let Some(s) = seal {
                all_seals.insert(s);
            }
            if let Some(si) = intro {
                all_intros.insert(si);
            }
            record_upscalers(&mut all_upscalers_probed, &mut all_upscalers);
        }
    }

    let (seals, upscaler_set, upscalers_probed, intro_set) = if valid_runs > 0 {
        (valid_seals, valid_upscalers, valid_upscalers_probed, valid_intros)
    } else {
        (all_seals, all_upscalers, all_upscalers_probed, all_intros)
    };
    let mean = |xs: &[f64]| (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64);
    let seal = match seals.len() {
        0 => "—".to_owned(),
        1 => seals.into_iter().next().unwrap_or_default(),
        _ => "MIXED SEALS".to_owned(),
    };
    let upscalers = if !upscalers_probed {
        "—".to_owned()
    } else if upscaler_set.is_empty() {
        "none".to_owned()
    } else {
        upscaler_set.into_iter().collect::<Vec<_>>().join(", ")
    };
    let story_intro = if intro_set.is_empty() {
        "—".to_owned()
    } else {
        intro_set.into_iter().collect::<Vec<_>>().join(", ")
    };
    let total_runs = docs.len();
    let all_passed = !docs.is_empty() && verified_runs == total_runs && series_problems.is_empty();

    Some(SeriesRow {
        dir: dir.to_path_buf(),
        name: folder_name,
        route: if route.is_empty() { "?".to_owned() } else { route },
        valid_runs,
        measured_runs,
        has_prewarm,
        avg_fps: mean(&fps_vals),
        low_1pct_fps: mean(&low1_vals),
        p99_ms: mean(&p99_vals),
        seal,
        upscalers,
        story_intro,
        story_intro_running,
        route_sha256,
        verified_runs,
        total_runs,
        series_problems,
        all_passed,
        selected: false,
        valid_docs,
    })
}

/// Scans `root` up to 2 levels deep for BenchFlight series folders, sorted
/// newest name first so fresh runs appear at the top of the table.
pub fn scan_results_dir(root: &Path) -> Vec<SeriesRow> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if root.is_dir() {
        if dir_has_run_documents(root) {
            dirs.push(root.to_path_buf());
        }
        for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            if dir_has_run_documents(&p) {
                dirs.push(p);
            } else {
                for sub in std::fs::read_dir(&p).into_iter().flatten().flatten() {
                    let sp = sub.path();
                    if sp.is_dir() && dir_has_run_documents(&sp) {
                        dirs.push(sp);
                    }
                }
            }
        }
    }
    dirs.sort();
    dirs.reverse();
    dirs.into_iter()
        .filter_map(|d| inspect_series_folder(&d))
        .collect()
}

/// Runs `virage_model::settings::compare` across the checked series rows
/// and adds comparability warnings (route mismatch, upscaler mismatch, active
/// story intro, or failed verification).
pub fn compare_selected_settings(rows: &[SeriesRow]) -> Option<ComparisonPreview> {
    let checked: Vec<&SeriesRow> = rows.iter().filter(|r| r.selected).collect();
    if checked.len() < 2 {
        return None;
    }

    let mut pairs: Vec<(&str, &Value)> = Vec::new();
    let mut sides: Vec<String> = Vec::new();
    let mut warnings = Vec::new();
    let mut extra_unknown = Vec::new();
    let mut routes: BTreeSet<&str> = BTreeSet::new();
    let mut route_hashes: BTreeSet<&str> = BTreeSet::new();
    let mut upscalers: BTreeSet<&str> = BTreeSet::new();

    for row in &checked {
        sides.push(row.name.clone());
        routes.insert(row.route.as_str());
        for h in &row.route_sha256 {
            route_hashes.insert(h.as_str());
        }
        upscalers.insert(row.upscalers.as_str());
        if !row.all_passed {
            warnings.push(format!("{} did not pass full verification", row.name));
        }
        if row.story_intro_running {
            warnings.push(format!("{} ran during story_intro (running)", row.name));
        }
        if row.valid_docs.is_empty() {
            extra_unknown.push(format!("{}: no valid measured runs to compare", row.name));
        } else {
            for (label, doc) in &row.valid_docs {
                pairs.push((label.as_str(), doc));
            }
        }
    }
    if routes.len() > 1 {
        warnings.push(format!(
            "Different routes selected: {}",
            routes.into_iter().collect::<Vec<_>>().join(" vs ")
        ));
    } else if route_hashes.len() > 1 {
        warnings.push("Selected folders share a route name but have different route SHA-256 hashes".to_owned());
    }
    if upscalers.len() > 1 {
        warnings.push(format!(
            "Different upscaler runtimes detected: {}",
            upscalers.into_iter().collect::<Vec<_>>().join(" vs ")
        ));
    }

    let cmp = settings::compare(&pairs);
    let mut unknown: Vec<String> = cmp["unknown"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    unknown.extend(extra_unknown);
    let verdict = if !unknown.is_empty() {
        settings::UNKNOWN.to_owned()
    } else {
        cmp["verdict"].as_str().unwrap_or(settings::UNKNOWN).to_owned()
    };
    let compared_sides: Vec<String> = cmp["compared"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let differences = cmp["differences"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| SettingDiffRow {
            setting: d["setting"].as_str().unwrap_or("?").to_owned(),
            values: d["values"]
                .as_array()
                .into_iter()
                .flatten()
                .map(format_value_text)
                .collect(),
        })
        .collect();

    Some(ComparisonPreview {
        verdict,
        sides: if compared_sides.is_empty() { sides } else { compared_sides },
        differences,
        unknown,
        warnings,
    })
}

/// Generates one offline `report.html` comparing `folders` via the exact CLI
/// verification and rendering pipeline.
pub fn generate_report_for_folders(folders: &[PathBuf], out: &Path) -> Result<ReportOutcome, String> {
    if folders.is_empty() {
        return Err("select at least one series folder first".to_owned());
    }
    let args = ReportArgs {
        folders: folders.to_vec(),
        out: Some(out.to_path_buf()),
    };
    let (page, passed, total, problems) = build_report(&args, &now_utc()).map_err(|e| e.0)?;
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    std::fs::write(out, page).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    Ok(ReportOutcome {
        out_path: out.to_path_buf(),
        passed,
        total,
        problems,
    })
}

/// Runs detailed verification over a series folder for display inside the GUI.
pub fn verify_folder_detail(dir: &Path) -> Result<(String, bool), String> {
    verify_folder(dir, &VerifyArgs::default()).map_err(|e| e.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::write_series_fixture;

    #[test]
    fn scanner_verifies_series_compares_ab_and_builds_report_html() {
        let root = std::env::temp_dir().join(format!("bf-gui-results-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let side_a = root.join("2026-12-15_legend");
        let side_b = root.join("2026-12-15_victory");
        std::fs::create_dir_all(&side_a).unwrap();
        std::fs::create_dir_all(&side_b).unwrap();

        write_series_fixture(&side_a, 60.0);
        write_series_fixture(&side_b, 48.0);

        let mut rows = scan_results_dir(&root);
        assert_eq!(rows.len(), 2);
        for r in &rows {
            assert!(r.all_passed, "{:?}", r.series_problems);
            assert_eq!(r.valid_runs, 2);
            assert_eq!(r.verified_runs, 2);
            assert_eq!(r.route, "city_60s");
            assert!(r.avg_fps.is_some());
        }

        // Select both for A/B comparison preview.
        rows[0].selected = true;
        rows[1].selected = true;
        // "not_running, unknown" must never trigger a false story_intro warning.
        rows[0].story_intro = "not_running, unknown".to_owned();
        rows[0].story_intro_running = false;
        let cmp = compare_selected_settings(&rows).expect("2 selected rows produce comparison");
        assert!(cmp.warnings.is_empty(), "{:?}", cmp.warnings);

        // A side with zero valid measured docs must force SETTINGS UNKNOWN, not SINGLE RUN.
        let mut empty_side = rows[1].clone();
        empty_side.valid_docs.clear();
        let cmp_unknown = compare_selected_settings(&[rows[0].clone(), empty_side]).unwrap();
        assert_eq!(cmp_unknown.verdict, settings::UNKNOWN);
        assert!(cmp_unknown.unknown.iter().any(|u| u.contains("no valid measured runs")));

        // One-click report.html generation.
        let out = root.join("ab_report.html");
        let outcome =
            generate_report_for_folders(&[rows[0].dir.clone(), rows[1].dir.clone()], &out).unwrap();
        assert_eq!((outcome.passed, outcome.total, outcome.problems), (4, 4, 0));
        let html_body = std::fs::read_to_string(&out).unwrap();
        assert!(html_body.contains(r#"<script type="application/json" id="bf-data">"#));
        assert!(html_body.contains("2026-12-15_legend"));
        assert!(html_body.contains("2026-12-15_victory"));

        // Detailed verification returns ALL checks cleanly.
        let (detail, ok) = verify_folder_detail(&side_a).unwrap();
        assert!(ok, "{detail}");
        assert!(detail.contains("[PASS] route_members"));

        // Unprobed upscalers (`null`) must render `—` (never `"none"`), and an
        // invalid run's `story_intro: "running"` or seal must not pollute valid runs.
        assert_eq!(rows[0].upscalers, "—");
        let run1_path = side_a.join("run_01.json");
        let mut r1: Value = serde_json::from_str(&std::fs::read_to_string(&run1_path).unwrap()).unwrap();
        r1["upscalers"] = serde_json::json!({ "detected": ["DLSS"], "modules": ["nvngx_dlss.dll"] });
        r1["story_intro"] = serde_json::json!("not_running");
        std::fs::write(&run1_path, serde_json::to_string_pretty(&r1).unwrap()).unwrap();
        let run2_path = side_a.join("run_02.json");
        let mut r2: Value = serde_json::from_str(&std::fs::read_to_string(&run2_path).unwrap()).unwrap();
        r2["upscalers"] = serde_json::json!({ "detected": [], "modules": [] });
        r2["story_intro"] = serde_json::json!("not_running");
        std::fs::write(&run2_path, serde_json::to_string_pretty(&r2).unwrap()).unwrap();
        // Add an invalid run_03 with story_intro="running" and a custom seal.
        let mut r3 = r2.clone();
        r3["run"]["index"] = serde_json::json!(3);
        r3["valid"] = serde_json::json!(false);
        r3["story_intro"] = serde_json::json!("running");
        r3["settings"]["seal"] = serde_json::json!("CUSTOM (NON-COMPLIANT: invalid)");
        std::fs::write(side_a.join("run_03.json"), serde_json::to_string_pretty(&r3).unwrap()).unwrap();

        let inspected = inspect_series_folder(&side_a).unwrap();
        assert_eq!(inspected.upscalers, "DLSS, none");
        assert_eq!(inspected.story_intro, "not_running");
        assert!(!inspected.story_intro_running);
        assert_ne!(inspected.seal, "MIXED SEALS");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn companion_app_accepts_legacy_benchflight_0_1_folder_and_ignores_virage_0_7_run_json() {
        let root = std::env::temp_dir().join(format!("bf-gui-legacy-v01-v07-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let legacy_dir = root.join("20261213-120000Z_city_60s_legacy");
        let new_dir = root.join("20261223-090000Z_city_60s_v1");
        let v07_dir = root.join("20261214T120000Z-virage07");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        write_series_fixture(&legacy_dir, 58.0);
        write_series_fixture(&new_dir, 64.0);
        std::fs::create_dir_all(&v07_dir).unwrap();
        std::fs::write(
            v07_dir.join("run.json"),
            r#"{"schema":2,"id":"20261214T120000Z-virage07","status":"complete","passes":[]}"#,
        )
        .unwrap();

        // Rewrite `legacy_dir` into an authentic BenchFlight 0.1.0 series folder.
        let mut legacy_docs = Vec::new();
        for name in ["run_01.json", "run_02.json"] {
            let json_path = legacy_dir.join(name);
            let csv_path = legacy_dir.join(name.replace(".json", ".csv"));
            let csv = std::fs::read_to_string(&csv_path)
                .unwrap()
                .replacen("# virage_csv: 1\n", "# benchflight_csv: 1\n", 1);
            std::fs::write(&csv_path, &csv).unwrap();
            let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
            doc["schema"] = serde_json::json!(virage_model::report::LEGACY_RUN_SCHEMA);
            doc["mod"] = serde_json::json!({ "name": "BenchFlight", "version": "0.1.0" });
            doc["integrity"]["csv_sha256"] = serde_json::json!(virage_model::report::sha256_hex(csv.as_bytes()));
            doc["integrity"]["report_sha256"] = serde_json::json!(virage_model::report::report_sha256(&doc));
            std::fs::write(&json_path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
            legacy_docs.push((name.to_owned(), doc));
        }
        let mut legacy_sum = virage_model::series::series_summary(&legacy_docs, 2, Vec::new());
        legacy_sum["schema"] = serde_json::json!(virage_model::series::LEGACY_SERIES_SCHEMA);
        legacy_sum["mod"] = serde_json::json!({ "name": "BenchFlight", "version": "0.1.0" });
        legacy_sum["integrity"]["summary_sha256"] =
            serde_json::json!(virage_model::series::summary_sha256(&legacy_sum));
        std::fs::write(
            legacy_dir.join("series_summary.json"),
            serde_json::to_string_pretty(&legacy_sum).unwrap(),
        )
        .unwrap();

        // Companion App scans the legacy BenchFlight 0.1 folder + new VIrage 1.0 folder
        // and safely skips the VIrage 0.7 `run.json` launch folder.
        let mut rows = scan_results_dir(&root);
        assert_eq!(rows.len(), 2, "0.7 run.json folder must be skipped cleanly");
        assert!(rows.iter().all(|r| r.all_passed), "{rows:#?}");
        for r in &mut rows {
            r.selected = true;
        }
        let cmp = compare_selected_settings(&rows).expect("settings comparison across 0.1 and 1.0");
        assert!(cmp.warnings.is_empty(), "{:?}", cmp.warnings);

        let out_html = root.join("mixed_report.html");
        let outcome = generate_report_for_folders(&[legacy_dir, new_dir], &out_html).unwrap();
        assert_eq!((outcome.passed, outcome.total, outcome.problems), (4, 4, 0));
        assert!(out_html.is_file());

        let _ = std::fs::remove_dir_all(&root);
    }
}
