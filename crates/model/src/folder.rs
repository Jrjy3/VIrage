// SPDX-License-Identifier: GPL-3.0-or-later
//! The files of a series folder: its run documents in run order, and the
//! CSV and route file of each run. One implementation for the `.asi` (the
//! runner's fresh-process mode sums up every run of the folder) and for
//! `BenchFlightRunner verify` / `report`.

use std::path::Path;

use serde_json::Value;

/// Order of a run document by its file name: `prewarm.json` first (0),
/// then `run_N.json` by N (digits only). Any other name is not a run
/// document.
pub fn run_number(name: &str) -> Option<u32> {
    if name == "prewarm.json" {
        return Some(0);
    }
    let n = name.strip_prefix("run_")?.strip_suffix(".json")?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse().ok()
}

/// The run documents of `dir` in run order, parsed. A file that is not
/// readable JSON is left out and named in the second list.
pub fn run_documents(dir: &Path) -> (Vec<(String, Value)>, Vec<String>) {
    let mut found: Vec<(u32, String)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter_map(|name| Some((run_number(&name)?, name)))
        .collect();
    found.sort();
    let (mut docs, mut problems) = (Vec::new(), Vec::new());
    for (_, name) in found {
        match std::fs::read_to_string(dir.join(&name)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            Some(doc) => docs.push((name, doc)),
            None => problems.push(format!("{name} in the series folder is not readable JSON: left out")),
        }
    }
    (docs, problems)
}

/// Everything that keeps the run documents of a folder from being one
/// verified series: the unreadable run files, the membership checks
/// ([`crate::verify::verify_membership`]) and, when it exists, the summary
/// check ([`crate::verify::verify_series`]). One line per failed check; an
/// empty list means the folder holds one intact series.
pub fn series_problems(dir: &Path, docs: &[(String, Value)], unreadable: &[String]) -> Vec<String> {
    let mut problems = unreadable.to_vec();
    let summary = std::fs::read_to_string(dir.join("series_summary.json")).ok();
    let failed = |v: &crate::verify::Verification| -> Vec<String> {
        v.failures().iter().map(|c| format!("{}: {}", c.name, c.detail)).collect()
    };
    problems.extend(failed(&crate::verify::verify_membership(docs, summary.is_some())));
    if let Some(s) = summary {
        problems.extend(failed(&crate::verify::verify_series(&s, docs)).into_iter().map(|p| format!("series_summary.json {p}")));
    }
    problems
}

/// The route file a run document names (`route.file`) when it lies in
/// `dir`: a plain file name only, never a path out of the folder.
pub fn route_file_of(dir: &Path, doc: &Value) -> Option<Vec<u8>> {
    let name = doc.pointer("/route/file").and_then(Value::as_str)?;
    let plain = !name.is_empty() && Path::new(name).file_name().and_then(|n| n.to_str()) == Some(name) && name != "..";
    if !plain {
        return None;
    }
    std::fs::read(dir.join(name)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn run_documents_are_read_in_run_order_and_broken_files_are_named() {
        assert_eq!(run_number("prewarm.json"), Some(0));
        assert_eq!(run_number("run_07.json"), Some(7));
        assert_eq!(run_number("run_100.json"), Some(100));
        for other in ["run_.json", "run_1a.json", "run_+1.json", "run_01.csv", "series_summary.json", "prewarm.txt"] {
            assert_eq!(run_number(other), None, "{other}");
        }
        let dir = std::env::temp_dir().join(format!("bf-model-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, text) in [
            ("run_10.json", "{\"n\":10}"),
            ("run_02.json", "{\"n\":2}"),
            ("prewarm.json", "{\"n\":0}"),
            ("run_03.json", "{broken"),
            ("series_summary.json", "{}"),
            ("city_60s.flight", "name city_60s\n"),
        ] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let (docs, problems) = run_documents(&dir);
        let names: Vec<&str> = docs.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["prewarm.json", "run_02.json", "run_10.json"]);
        assert_eq!(docs[2].1, json!({ "n": 10 }));
        assert_eq!(problems, ["run_03.json in the series folder is not readable JSON: left out"]);
        let named = |f: &str| json!({ "route": { "file": f } });
        assert_eq!(route_file_of(&dir, &named("city_60s.flight")).as_deref(), Some(&b"name city_60s\n"[..]));
        for bad in ["", "..", r"..\city_60s.flight", "sub/city_60s.flight", r"C:\city_60s.flight", "missing.flight"] {
            assert_eq!(route_file_of(&dir, &named(bad)), None, "{bad}");
        }
        assert_eq!(route_file_of(&dir, &json!({})), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
