// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 The BenchFlight contributors
//! `BenchFlightRunner`: the command-line part of the companion runner.
//!
//! - `verify <run.json | series folder>...` checks run documents (with the
//!   CSV and the route file next to them) and the series summary with
//!   `benchflight_model::verify`.
//! - `report <series folder>... [--out <file>]` writes one offline
//!   `report.html` over the series folders: each folder is one side of the
//!   comparison, named after the folder, and every run is verified first.
//! - `check-ini <BenchFlight.ini>` prints every setting as BenchFlight reads
//!   the file, and a warning for every line it does not accept.
//!
//! Exit codes: 0 every check passed / the report was written, 1 a check
//! failed, 2 a usage or read error. The graphical runner (port profiles,
//! install, series and A/B runs) is planned (`docs/ROADMAP.md`, F3).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use benchflight_model::config::Config;
use benchflight_model::folder;
use benchflight_model::html;
use benchflight_model::report::utc_iso8601;
use benchflight_model::verify::{self, RunInputs};
use serde_json::Value;

const USAGE: &str = "\
BenchFlightRunner verify <run_NN.json | series folder>... [--official <sha256>]... [--restore-tolerance <m>]
    Checks run documents with their CSV and route file, and in a folder also
    series_summary.json. Exit code 0 when every check passes, 1 otherwise.
    --official: a SHA-256 of an official BenchFlight.asi release build
    (repeatable); without it, mod_sha256 is shown for a manual comparison.

BenchFlightRunner report <series folder>... [--out <file>]
    Writes one offline report.html over the series folders (default: report.html
    in the current folder). Each folder is one side of the comparison.

BenchFlightRunner check-ini <BenchFlight.ini>
    Prints every setting as BenchFlight reads the file (defaults filled in) and
    a warning for every line it does not accept. Exit code 1 with warnings.
    BENCHFLIGHT_* environment variables are not applied here.
";

/// Why a command could not run (exit code 2).
#[derive(Debug, PartialEq)]
struct UsageError(String);

#[derive(Debug, Default, PartialEq)]
struct VerifyArgs {
    paths: Vec<PathBuf>,
    official: Vec<String>,
    restore_tolerance_m: Option<f64>,
}

#[derive(Debug, Default, PartialEq)]
struct ReportArgs {
    folders: Vec<PathBuf>,
    out: Option<PathBuf>,
}

#[derive(Debug, PartialEq)]
enum Command {
    Verify(VerifyArgs),
    Report(ReportArgs),
    CheckIni(PathBuf),
    Help,
}

fn parse_args(args: &[String]) -> Result<Command, UsageError> {
    let err = |m: &str| Err(UsageError(m.to_owned()));
    let Some((cmd, rest)) = args.split_first() else {
        return Ok(Command::Help);
    };
    match cmd.as_str() {
        "help" | "--help" | "-h" | "/?" => Ok(Command::Help),
        "verify" => {
            let mut a = VerifyArgs::default();
            let mut it = rest.iter();
            while let Some(x) = it.next() {
                match x.as_str() {
                    "--official" => {
                        let Some(h) = it.next().filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())) else {
                            return err("--official needs a SHA-256 (64 hex digits)");
                        };
                        a.official.push(h.to_ascii_lowercase());
                    }
                    "--restore-tolerance" => {
                        let Some(t) = it.next().and_then(|t| t.parse::<f64>().ok()).filter(|t| t.is_finite() && *t >= 0.0) else {
                            return err("--restore-tolerance needs a distance in metres");
                        };
                        a.restore_tolerance_m = Some(t);
                    }
                    o if o.starts_with("--") => return Err(UsageError(format!("unknown option {o}"))),
                    p => a.paths.push(PathBuf::from(p)),
                }
            }
            if a.paths.is_empty() {
                return err("verify needs a run document or a series folder");
            }
            Ok(Command::Verify(a))
        }
        "report" => {
            let mut a = ReportArgs::default();
            let mut it = rest.iter();
            while let Some(x) = it.next() {
                match x.as_str() {
                    "--out" | "-o" => {
                        let Some(o) = it.next() else {
                            return err("--out needs a file name");
                        };
                        a.out = Some(PathBuf::from(o));
                    }
                    o if o.starts_with("--") => return Err(UsageError(format!("unknown option {o}"))),
                    p => a.folders.push(PathBuf::from(p)),
                }
            }
            if a.folders.is_empty() {
                return err("report needs at least one series folder");
            }
            Ok(Command::Report(a))
        }
        "check-ini" => match rest {
            [file] => Ok(Command::CheckIni(PathBuf::from(file))),
            _ => err("check-ini needs exactly one BenchFlight.ini"),
        },
        other => Err(UsageError(format!("unknown command {other}"))),
    }
}

/// The INI as BenchFlight reads it, and the warnings of the lines it does
/// not accept.
fn check_ini(text: &str) -> (String, Vec<String>) {
    let mut warnings = Vec::new();
    let config = Config::parse(text, &mut warnings);
    (config.to_ini(), warnings)
}

/// The last part of a path as shown; `.` and `..` are resolved first, so
/// a folder given as `.` is named by its own name.
fn name_of(p: &Path) -> String {
    let full = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    full.file_name()
        .or_else(|| p.file_name())
        .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Checks one run document with the CSV of the same name and the route
/// file it names, both next to it. An unreadable document is a failed
/// check, so the other paths are still checked and reported.
fn verify_run_file(path: &Path, a: &VerifyArgs) -> verify::Verification {
    let json = match std::fs::read_to_string(path) {
        Ok(j) => j,
        Err(e) => {
            let mut v = verify::Verification::default();
            v.add("readable", false, format!("cannot read {}: {e}", path.display()));
            return v;
        }
    };
    let csv = std::fs::read(path.with_extension("csv")).ok();
    let dir = path.parent().unwrap_or(Path::new("."));
    let route = serde_json::from_str::<Value>(&json).ok().and_then(|doc| folder::route_file_of(dir, &doc));
    verify::verify_run(&RunInputs {
        json: &json,
        csv: csv.as_deref(),
        route: route.as_deref(),
        official_mod_sha256: &a.official,
        restore_tolerance_m: a.restore_tolerance_m,
    })
}

/// Checks every run document of a series folder, then the folder as one
/// series (file names, duplicates, one series, run numbers, the prewarm
/// run, the summary's presence) and the summary when there is one.
/// Returns the report text and whether everything passed.
fn verify_folder(dir: &Path, a: &VerifyArgs) -> Result<(String, bool), UsageError> {
    let (docs, problems) = folder::run_documents(dir);
    if docs.is_empty() && problems.is_empty() {
        return Err(UsageError(format!("no run documents (prewarm.json, run_NN.json) in {}", dir.display())));
    }
    let mut text = String::new();
    let mut ok = problems.is_empty();
    for p in &problems {
        text += &format!("[FAIL] {p}\n");
    }
    for (file, _) in &docs {
        let v = verify_run_file(&dir.join(file), a);
        ok &= v.passed();
        text += &format!("== {file}\n{}", v.to_text());
    }
    let summary = std::fs::read_to_string(dir.join("series_summary.json")).ok();
    let m = verify::verify_membership(&docs, summary.is_some());
    ok &= m.passed();
    text += &format!("== the run files as one series\n{}", m.to_text());
    if let Some(sum) = summary {
        let v = verify::verify_series(&sum, &docs);
        ok &= v.passed();
        text += &format!("== series_summary.json\n{}", v.to_text());
    }
    Ok((text, ok))
}

fn verify_paths(a: &VerifyArgs) -> Result<(String, bool), UsageError> {
    let (mut text, mut ok) = (String::new(), true);
    for p in &a.paths {
        let (t, passed) = if p.is_dir() {
            verify_folder(p, a)?
        } else if name_of(p) == "series_summary.json" {
            verify_folder(p.parent().unwrap_or(Path::new(".")), a)?
        } else {
            let mut v = verify_run_file(p, a);
            let names_prewarm = std::fs::read_to_string(p)
                .ok()
                .and_then(|j| serde_json::from_str::<Value>(&j).ok())
                .is_some_and(|d| d.pointer("/settings/prewarm").is_some_and(|x| !x.is_null()));
            if names_prewarm {
                v.info("prewarm_reference", "not checked for a single file: verify its folder to check the prewarm run and the series");
            }
            (format!("== {}\n{}", name_of(p), v.to_text()), v.passed())
        };
        text += &format!("#### {}\n{t}", p.display());
        ok &= passed;
    }
    text += if ok { "ALL PASSED\n" } else { "SOME CHECKS FAILED\n" };
    Ok((text, ok))
}

/// The side names: each folder's name, made unique.
fn side_names(folders: &[PathBuf]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for f in folders {
        let base = name_of(f);
        let mut name = base.clone();
        let mut n = 2;
        while names.contains(&name) {
            name = format!("{base} ({n})");
            n += 1;
        }
        names.push(name);
    }
    names
}

/// The report page over the series folders, how many runs passed the
/// verifier of how many, and how many series problems the folders have
/// (each is named on the page and on stderr).
fn build_report(a: &ReportArgs, generated_utc: &str) -> Result<(String, usize, usize, usize), UsageError> {
    let mut runs = Vec::new();
    let mut sides = Vec::new();
    for (dir, side) in a.folders.iter().zip(side_names(&a.folders)) {
        let (docs, unreadable) = folder::run_documents(dir);
        if docs.is_empty() {
            return Err(UsageError(format!("no run documents in {}", dir.display())));
        }
        let problems = folder::series_problems(dir, &docs, &unreadable);
        for p in &problems {
            eprintln!("{}: {p}", dir.display());
        }
        sides.push(html::SideCheck { group: side.clone(), problems });
        for (file, doc) in &docs {
            let json = std::fs::read_to_string(dir.join(file)).map_err(|e| UsageError(format!("cannot read {file}: {e}")))?;
            let csv = std::fs::read(dir.join(file).with_extension("csv")).ok();
            let route = folder::route_file_of(dir, doc);
            let files = html::RunFiles { file, json: &json, csv: csv.as_deref(), route: route.as_deref() };
            runs.push(html::report_run(&side, &files).map_err(UsageError)?);
        }
    }
    let passed = runs.iter().filter(|r| r.verified == Some(true)).count();
    let problems = sides.iter().map(|s| s.problems.len()).sum();
    let page = html::render_checked(&runs, &sides, generated_utc).map_err(UsageError)?;
    Ok((page, passed, runs.len(), problems))
}

fn now_utc() -> String {
    utc_iso8601(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

fn run(args: &[String]) -> Result<bool, UsageError> {
    match parse_args(args)? {
        Command::Help => {
            print!("{USAGE}");
            Ok(true)
        }
        Command::Verify(a) => {
            let (text, ok) = verify_paths(&a)?;
            print!("{text}");
            Ok(ok)
        }
        Command::CheckIni(path) => {
            let text = std::fs::read_to_string(&path).map_err(|e| UsageError(format!("cannot read {}: {e}", path.display())))?;
            let (ini, warnings) = check_ini(&text);
            for w in &warnings {
                eprintln!("warning: {w}");
            }
            print!("{ini}");
            Ok(warnings.is_empty())
        }
        Command::Report(a) => {
            let (page, passed, total, problems) = build_report(&a, &now_utc())?;
            let out = a.out.clone().unwrap_or_else(|| PathBuf::from("report.html"));
            std::fs::write(&out, page).map_err(|e| UsageError(format!("cannot write {}: {e}", out.display())))?;
            let series = if problems == 0 {
                "every folder is one intact series".to_owned()
            } else {
                format!("{problems} series problem(s), named above and on the page, which says NOT verified")
            };
            println!("{} written: {passed} of {total} run(s) pass the verifier; {series}", out.display());
            Ok(true)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(UsageError(m)) => {
            eprintln!("BenchFlightRunner: {m}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use benchflight_model::config::Config;
    use benchflight_model::report::{FrameSample, RouteInfo, RunReport, finish_run, sha256_hex};
    use benchflight_model::route::{ArcSpline, FlightRoute, SHIPPED_ROUTES};
    use benchflight_model::series;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    /// A temp folder of this test, removed by the test at its end.
    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bf-runner-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A series folder as the `.asi` writes it: the route copy, two
    /// measured runs (JSON, CSV) of the shipped route and the summary.
    fn write_series(dir: &Path, fps: f64) -> Vec<(String, Value)> {
        let text = SHIPPED_ROUTES[0].1;
        let route = FlightRoute::parse(text).unwrap();
        let spline = ArcSpline::build(&route.waypoints).unwrap();
        let c = Config::default();
        std::fs::write(dir.join("city_60s.flight"), text).unwrap();
        let speed = route.speed_mps(spline.total_len());
        let mut docs = Vec::new();
        for index in 1..=2u32 {
            // Two real runs never have the same frame times.
            let dt = ((1000.0 / (fps + f64::from(index - 1) * 0.5)) * 1e4f64).round() / 1e4;
            let (mut t, mut route_t, mut frames) = (0.0f64, 0.0f64, Vec::new());
            while route_t < route.duration_s {
                t += dt;
                route_t += dt / 1000.0;
                let pos = spline.sample_pos((speed * route_t.min(route.duration_s)).min(spline.total_len()));
                frames.push(FrameSample { elapsed_ms: t, dt_ms: dt, pos, sys_pause: 0, live: true });
            }
            let mut r = RunReport {
                run_index: index,
                runs_planned: 2,
                series_id: name_of(dir),
                started_utc: "2026-12-13T12:00:00Z".into(),
                route: RouteInfo {
                    file: "city_60s.flight".into(),
                    sha256: sha256_hex(text.as_bytes()),
                    time_of_day: c.time_of_day.resolve(route.time_of_day),
                    weather: c.weather.resolve(route.weather.clone()),
                    disable_dof: c.disable_dof.resolve(Some(route.disable_dof)).unwrap_or(false),
                    ..RouteInfo::of_route(&route, spline.total_len())
                },
                valid: true,
                route_time_s: route_t,
                restore_error_m: Some(0.0),
                player_restored: Some(true),
                ..RunReport::default()
            };
            r.system.host_exe = "Port.exe".into();
            r.integrity.route_sha256 = r.route.sha256.clone();
            let (csv, doc) = finish_run(&mut r, &frames, &c).unwrap();
            let stem = format!("run_{index:02}");
            std::fs::write(dir.join(format!("{stem}.csv")), csv).unwrap();
            std::fs::write(dir.join(format!("{stem}.json")), serde_json::to_string_pretty(&doc).unwrap()).unwrap();
            docs.push((format!("{stem}.json"), doc));
        }
        let sum = series::series_summary(&docs, 2, Vec::new());
        std::fs::write(dir.join("series_summary.json"), serde_json::to_string_pretty(&sum).unwrap()).unwrap();
        docs
    }

    #[test]
    fn arguments_are_parsed_and_mistakes_named() {
        assert_eq!(parse_args(&[]), Ok(Command::Help));
        assert_eq!(parse_args(&s(&["--help"])), Ok(Command::Help));
        let h = "a".repeat(64);
        assert_eq!(
            parse_args(&s(&["verify", "x", "--official", &h.to_ascii_uppercase(), "--restore-tolerance", "0.5", "y"])),
            Ok(Command::Verify(VerifyArgs { paths: vec!["x".into(), "y".into()], official: vec![h], restore_tolerance_m: Some(0.5) }))
        );
        assert_eq!(
            parse_args(&s(&["report", "a", "b", "--out", "r.html"])),
            Ok(Command::Report(ReportArgs { folders: vec!["a".into(), "b".into()], out: Some("r.html".into()) }))
        );
        assert_eq!(parse_args(&s(&["check-ini", "BenchFlight.ini"])), Ok(Command::CheckIni("BenchFlight.ini".into())));
        for bad in [&["verify"][..], &["verify", "x", "--official", "12"], &["verify", "x", "--restore-tolerance", "-1"], &["verify", "x", "--frobnicate"], &["report"], &["report", "a", "--out"], &["check-ini"], &["check-ini", "a", "b"], &["fly"]] {
            assert!(parse_args(&s(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_shipped_ini_is_read_without_warnings_and_typos_are_named() {
        let (ini, warnings) = check_ini(benchflight_model::config::SHIPPED_INI);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(ini.contains("\nhotkey = F6\n") && ini.contains("\npreset = custom\n"), "{ini}");
        // What it prints reads back to the same settings.
        let mut w = Vec::new();
        assert_eq!(Config::parse(&ini, &mut w), Config::parse(benchflight_model::config::SHIPPED_INI, &mut Vec::new()));
        assert!(w.is_empty(), "{w:?}");
        let (ini, warnings) = check_ini("[BenchFlight]\nhotkey = F6\nmeasured_runs = lots\nwheather = am_clear\n");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        // The rejected value leaves the default in place.
        assert!(ini.contains(&format!("\nmeasured_runs = {}\n", Config::default().measured_runs)), "{ini}");
    }

    #[test]
    fn a_series_folder_verifies_and_an_edit_fails_it() {
        let dir = temp_dir("verify");
        write_series(&dir, 60.0);
        let a = VerifyArgs { paths: vec![dir.clone()], ..VerifyArgs::default() };
        let (text, ok) = verify_paths(&a).unwrap();
        assert!(ok, "{text}");
        assert!(text.contains("== run_01.json\n") && text.contains("== run_02.json\n") && text.contains("== series_summary.json\n"), "{text}");
        assert!(text.contains("[PASS] route_members") && text.ends_with("ALL PASSED\n"), "{text}");
        // A single run document, and the summary named directly.
        let one = VerifyArgs { paths: vec![dir.join("run_02.json"), dir.join("series_summary.json")], ..VerifyArgs::default() };
        assert!(verify_paths(&one).unwrap().1);
        // An official hash list that does not hold this build fails it.
        let strict = VerifyArgs { official: vec!["0".repeat(64)], ..VerifyArgs { paths: vec![dir.join("run_01.json")], ..VerifyArgs::default() } };
        assert!(!verify_paths(&strict).unwrap().1);
        // An edited CSV row fails the run and the folder.
        let csv = std::fs::read_to_string(dir.join("run_01.csv")).unwrap();
        std::fs::write(dir.join("run_01.csv"), csv.replacen(",16.6667,60.00,", ",10.0000,100.00,", 1)).unwrap();
        let (text, ok) = verify_paths(&a).unwrap();
        assert!(!ok && text.contains("[FAIL] csv_sha256") && text.ends_with("SOME CHECKS FAILED\n"), "{text}");
        // Without the CSV a run cannot pass.
        std::fs::remove_file(dir.join("run_01.csv")).unwrap();
        let (text, ok) = verify_paths(&a).unwrap();
        assert!(!ok && text.contains("[FAIL] csv "), "{text}");
        // A broken run document is named and fails the folder.
        std::fs::write(dir.join("run_03.json"), "{").unwrap();
        let (text, _) = verify_paths(&a).unwrap();
        assert!(text.contains("[FAIL] run_03.json in the series folder is not readable JSON"), "{text}");
        // Nothing to verify: a usage error (exit code 2).
        let empty = temp_dir("verify-empty");
        assert!(verify_paths(&VerifyArgs { paths: vec![empty.clone()], ..VerifyArgs::default() }).is_err());
        // A file that cannot be read fails, and the other paths are still checked.
        let (text, ok) = verify_paths(&VerifyArgs { paths: vec![empty.join("run_01.json")], ..VerifyArgs::default() }).unwrap();
        assert!(!ok && text.contains("[FAIL] readable"), "{text}");
        std::fs::remove_dir_all(&empty).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_copied_run_fails_the_folder_and_the_page_names_it() {
        let dir = temp_dir("copied");
        write_series(&dir, 60.0);
        let a = VerifyArgs { paths: vec![dir.clone()], ..VerifyArgs::default() };
        let (text, ok) = verify_paths(&a).unwrap();
        assert!(ok && text.contains("== the run files as one series\n[PASS] file_names"), "{text}");
        // Audit C01b: a genuine run copied over another one, byte for byte.
        for ext in ["json", "csv"] {
            std::fs::copy(dir.join(format!("run_02.{ext}")), dir.join(format!("run_01.{ext}"))).unwrap();
        }
        let (text, ok) = verify_paths(&a).unwrap();
        assert!(!ok, "{text}");
        for f in ["[FAIL] file_names           run_01.json holds run 2", "[FAIL] no_duplicates", "[FAIL] run_numbers"] {
            assert!(text.contains(f), "{f}\n{text}");
        }
        // Each copy passes on its own; the page still names the series problem.
        let (page, passed, total, problems) =
            build_report(&ReportArgs { folders: vec![dir.clone()], out: None }, "2026-12-13T12:00:00Z").unwrap();
        assert_eq!((passed, total), (2, 2));
        assert!(problems >= 3, "{problems}");
        let open = r#"<script type="application/json" id="bf-data">"#;
        let start = page.find(open).unwrap() + open.len();
        let data: Value = serde_json::from_str(&page[start..start + page[start..].find("</script>").unwrap()]).unwrap();
        let named: Vec<&str> = data["groups"][0]["problems"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(named.iter().any(|p| p.starts_with("file_names: run_01.json holds run 2")), "{named:?}");
        // A folder given as `.` or through `..` is named by its own name.
        assert_eq!(name_of(&dir.join(".")), name_of(&dir));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        assert_eq!(name_of(&dir.join("sub").join("..")), name_of(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_report_compares_the_folders_as_sides() {
        let (a, b) = (temp_dir("report-a"), temp_dir("report-b"));
        write_series(&a, 60.0);
        write_series(&b, 50.0);
        let args = ReportArgs { folders: vec![a.clone(), b.clone(), a.clone()], out: None };
        let (page, passed, total, problems) = build_report(&args, "2026-12-13T12:00:00Z").unwrap();
        assert_eq!((passed, total, problems), (6, 6, 0));
        let open = r#"<script type="application/json" id="bf-data">"#;
        let start = page.find(open).unwrap() + open.len();
        let data: Value = serde_json::from_str(&page[start..start + page[start..].find("</script>").unwrap()]).unwrap();
        let groups: Vec<&str> = data["groups"].as_array().unwrap().iter().map(|g| g["name"].as_str().unwrap()).collect();
        let (na, nb) = (name_of(&a), name_of(&b));
        assert_eq!(groups, [na.clone(), nb, format!("{na} (2)")]);
        assert!(data["runs"].as_array().unwrap().iter().all(|r| r["verified"] == Value::Bool(true)));
        for grp in data["groups"].as_array().unwrap() {
            assert_eq!((&grp["series_checked"], &grp["problems"]), (&Value::Bool(true), &serde_json::json!([])));
        }
        // The page names folders, never the machine's paths.
        let temp = std::env::temp_dir();
        assert!(!page.contains(&*temp.to_string_lossy()), "absolute path in the page");
        assert!(build_report(&ReportArgs { folders: vec![temp_dir("report-empty")], out: None }, "x").is_err());
        for d in [a, b, temp_dir("report-empty")] {
            std::fs::remove_dir_all(d).unwrap();
        }
    }
}
