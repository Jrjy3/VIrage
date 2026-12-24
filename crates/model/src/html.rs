// SPDX-License-Identifier: GPL-3.0-or-later
//! One-file offline HTML report (`report.html`): interactive frame-time
//! graph (overlay or side by side), percentile curve, memory telemetry,
//! worst spikes and the A/B comparison of up to eight sides (ports).
//!
//! The comparison graphic (a preview on the page, downloads as PNG and SVG)
//! and the page footer end with one datasheet line at the bottom right:
//! `VIrage v<version> · verified against raw CSV & SHA-256` next to the
//! project URL. The claim is printed only when every run file of the page
//! passed the verifier; otherwise the line says how many did not.
//!
//! The page is `assets/report_template.html` with the data embedded as JSON
//! in a non-executed `<script type="application/json">` block. A
//! Content-Security-Policy forbids every network request, so the file works
//! offline and can be shared as is. All comparisons are computed here with
//! [`series::series_summary`] / [`series::compare`] (the same code as
//! `series_summary.json`) and, for the game settings of each side against
//! A, [`settings::compare`] over the valid measured runs of both sides; the
//! page only displays them.

use std::path::Path;

use serde_json::{Value, json};

use crate::analysis::STREAMING_BIT;
use crate::collectors::{self, CollectorMetricSummary};
use crate::report::{FrameSample, round};
use crate::{series, settings};

const TEMPLATE: &str = include_str!("../assets/report_template.html");
const DATA_MARKER: &str = "@@BENCHFLIGHT_DATA@@";
/// Sides that can be compared (one categorical colour each).
pub const MAX_GROUPS: usize = 8;
/// Side letters as the page shows them (`A` is the baseline).
const LETTERS: &[u8; MAX_GROUPS] = b"ABCDEFGH";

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
    /// Optional external collector summaries aligned from `<dir>/metrics/*.jsonl`.
    pub collectors: Vec<CollectorMetricSummary>,
}

impl ReportRun {
    /// Loads any external `<dir>/metrics/*.jsonl` collector samples aligned to
    /// this run's half-open `[capture_start_qpc_ns, capture_end_qpc_ns)` window.
    pub fn attach_collectors_from_dir(&mut self, dir: &Path) {
        self.attach_collectors_from_metrics_dir(&dir.join("metrics"));
    }

    /// Loads external `<metrics_dir>/*.jsonl` collector samples directly from
    /// `metrics_dir` (supporting launcher-owned `BENCHMARK_METRICS_DIR`).
    pub fn attach_collectors_from_metrics_dir(&mut self, metrics_dir: &Path) {
        let Some(start) = self
            .doc
            .pointer("/run/capture_start_qpc_ns")
            .and_then(Value::as_u64)
        else {
            return;
        };
        let Some(end) = self
            .doc
            .pointer("/run/capture_end_qpc_ns")
            .and_then(Value::as_u64)
        else {
            return;
        };
        let loaded = collectors::load_metrics_folder(metrics_dir, start, end);
        self.collectors = loaded.summaries;
    }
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

/// Like [`report_run`], additionally verifying any post-run verification
/// snapshots listed in `snapshots.items` against files inside `dir`.
pub fn report_run_in_dir(group: &str, f: &RunFiles<'_>, dir: Option<&Path>) -> Result<ReportRun, String> {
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
        snapshot_dir: dir,
        ..crate::verify::RunInputs::default()
    });
    Ok(ReportRun {
        group: group.to_owned(),
        file: f.file.to_owned(),
        doc,
        frames,
        verified: Some(check.passed()),
        collectors: Vec::new(),
    })
}

/// A report row from the files of one run: the document, the rows of its
/// CSV and the verifier's verdict over exactly these bytes. A missing or
/// unreadable CSV leaves the rows empty (the run then appears in the tables
/// only) and fails the verifier.
pub fn report_run(group: &str, f: &RunFiles<'_>) -> Result<ReportRun, String> {
    report_run_in_dir(group, f, None)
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
        "story_intro": d.get("story_intro").cloned().unwrap_or(Value::Null),
        "upscalers": d
            .get("upscalers")
            .filter(|u| !u.is_null())
            .and_then(crate::report::UpscalerRecord::from_json)
            .map_or(Value::Null, |u| Value::String(u.short())),
        "snapshots": d
            .get("snapshots")
            .filter(|x| !x.is_null())
            .and_then(crate::report::SnapshotsRecord::from_json)
            .map_or(Value::Null, |sn| json!({ "status": sn.status, "count": sn.items.len() })),
        "passes": project_passes(d),
        "collectors": r.collectors.iter().map(CollectorMetricSummary::to_json).collect::<Vec<_>>(),
        "seal": d.pointer("/settings/seal").and_then(Value::as_str).unwrap_or("not recorded"),
        "seal_class": if d.pointer("/settings/compliance/rated") == Some(&Value::Bool(true)) {
            "good"
        } else if d.pointer("/settings/compliance/reasons").and_then(Value::as_array).is_some_and(|r| !r.is_empty()) {
            "bad"
        } else {
            "muted"
        },
        "settings_label": d
            .pointer("/settings/label")
            .and_then(Value::as_str)
            .map_or_else(|| format!("settings not read ({})", s("/settings/status")), str::to_owned),
        "res": resolution_text(d),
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
        "sys": system_json(d),
    })
}

/// Internal render resolution vs applied output resolution read from live
/// engine memory (`settings.start.applied` / `settings.end.applied`).
/// Returns `Null` when settings were not read.
fn resolution_text(d: &Value) -> Value {
    fn pair(v: Option<&Value>) -> Option<[u64; 2]> {
        let a = v?.as_array()?;
        if a.len() != 2 {
            return None;
        }
        Some([a[0].as_u64()?, a[1].as_u64()?])
    }
    fn fmt_applied(applied: &Value) -> Option<String> {
        let out = pair(applied.get("output")).filter(|p| p[0] > 0 && p[1] > 0)?;
        let render = pair(applied.get("render"));
        let mode = match applied.get("scaling_mode") {
            Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(Value::Number(n)) => n.as_u64().map(|v| format!("mode {v}")),
            _ => None,
        };
        match render {
            Some(r) if r[0] > 0 && r[1] > 0 => {
                if r == out && matches!(mode.as_deref(), None | Some("Mode1o1")) {
                    Some(format!("{}x{} (native)", r[0], r[1]))
                } else if let Some(m) = mode {
                    Some(format!("{}x{} \u{2192} {}x{} ({m})", r[0], r[1], out[0], out[1]))
                } else {
                    Some(format!("{}x{} \u{2192} {}x{}", r[0], r[1], out[0], out[1]))
                }
            }
            _ => Some(format!("unknown \u{2192} {}x{}", out[0], out[1])),
        }
    }
    let status_ok = |ptr: &str| d.pointer(ptr).and_then(Value::as_str) == Some("ok");
    let start = status_ok("/settings/status")
        .then(|| d.pointer("/settings/start/applied").and_then(fmt_applied))
        .flatten();
    let end = status_ok("/settings/end_status")
        .then(|| d.pointer("/settings/end/applied").and_then(fmt_applied))
        .flatten();
    match (start, end) {
        (Some(s), Some(e)) if s != e => Value::String(format!("changed during run: {s} / {e}")),
        (Some(s), Some(_)) => Value::String(s),
        _ => Value::Null,
    }
}

/// Projects only well-typed pass objects for embedding in `report.html`,
/// dropping `null`/non-object entries from tampered or corrupt JSON so the
/// template can never throw on `p.index` / `p.name`.
fn project_passes(d: &Value) -> Value {
    let Some(list) = d.get("passes").and_then(Value::as_array) else {
        return json!([]);
    };
    let projected: Vec<Value> = list
        .iter()
        .filter_map(|p| {
            let obj = p.as_object()?;
            let num = |k: &str| obj.get(k).and_then(Value::as_f64).filter(|v| v.is_finite());
            Some(json!({
                "index": obj.get("index").and_then(Value::as_u64),
                "name": obj.get("name").and_then(Value::as_str),
                "frames": obj.get("frames").and_then(Value::as_u64),
                "duration_s": num("duration_s"),
                "avg_fps": num("avg_fps"),
                "low_1pct_avg_fps": num("low_1pct_avg_fps"),
                "p50_ms": num("p50_ms"),
                "p95_ms": num("p95_ms"),
                "p99_ms": num("p99_ms"),
            }))
        })
        .collect();
    Value::Array(projected)
}

/// MiB as whole GiB, rounded as the TXT summary rounds the RAM; `None` for
/// a size that was not read (0).
fn whole_gib(mib: Option<u64>) -> Option<u64> {
    mib.filter(|m| *m > 0).map(|m| (m + 512) / 1024)
}

/// The CPU brand string without trademark signs, generation prefix, core
/// count, clock and the words "CPU" / "Processor":
/// `12th Gen Intel(R) Core(TM) i9-12900K` -> `Intel Core i9-12900K`.
pub fn cpu_short(brand: &str) -> String {
    let mut s = brand.to_owned();
    for mark in ["(R)", "(r)", "(TM)", "(tm)", "\u{ae}", "\u{2122}"] {
        s = s.replace(mark, " ");
    }
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let ordinal = ["st", "nd", "rd", "th"]
            .into_iter()
            .find_map(|sfx| w.strip_suffix(sfx))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if ordinal && words.get(i + 1).is_some_and(|n| n.eq_ignore_ascii_case("gen")) {
            i += 2;
            continue;
        }
        if w == "@" {
            // "@ 3.70GHz": the clock is not part of the name.
            i += 2;
            continue;
        }
        let core_count = w
            .strip_suffix("-Core")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if !(core_count || w.eq_ignore_ascii_case("cpu") || w.eq_ignore_ascii_case("processor")) {
            out.push(w);
        }
        i += 1;
    }
    if out.is_empty() { brand.trim().to_owned() } else { out.join(" ") }
}

/// The machine of a run for the page: the CPU, its logical cores, the RAM,
/// the GPU the title rendered with, its dedicated VRAM and driver, and
/// Windows. Sizes are whole GiB. The GPU is the adapter the memory telemetry
/// followed (the one holding most of the title's memory), found by name in
/// `system.gpus` (`gpu_pick` = `title`); otherwise the only adapter (`only`)
/// or the one with the most dedicated memory (`largest`). `Null` without a
/// `system` record.
fn system_json(d: &Value) -> Value {
    let Some(sys) = d.get("system").filter(|s| s.is_object()) else {
        return Value::Null;
    };
    fn text(v: Option<&Value>) -> Option<&str> {
        v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    }
    let gpus: Vec<&Value> = sys.get("gpus").and_then(Value::as_array).map(|g| g.iter().collect()).unwrap_or_default();
    let vram = |g: &Value| g.get("dedicated_vram_mb").and_then(Value::as_u64).unwrap_or(0);
    let used = text(d.pointer("/telemetry/adapter"));
    let (gpu, pick) = match used.and_then(|n| gpus.iter().find(|g| text(g.get("name")) == Some(n))) {
        Some(g) => (Some(*g), "title"),
        None if gpus.len() == 1 => (Some(gpus[0]), "only"),
        None => (gpus.iter().copied().max_by_key(|g| vram(g)), "largest"),
    };
    let os = match (text(sys.get("os")), text(sys.get("os_build"))) {
        (Some(os), Some(build)) => Some(format!("{os} ({build})")),
        (os, _) => os.map(str::to_owned),
    };
    json!({
        "cpu": text(sys.get("cpu")).map(cpu_short),
        "threads": sys.get("logical_cores").and_then(Value::as_u64).filter(|n| *n > 0),
        "ram_gib": whole_gib(sys.get("ram_mb").and_then(Value::as_u64)),
        "gpu": gpu.and_then(|g| text(g.get("name"))),
        "gpu_pick": gpu.map(|_| pick),
        "vram_gib": gpu.and_then(|g| whole_gib(Some(vram(g)))),
        "driver": gpu.and_then(|g| text(g.get("driver_version_vendor")).or_else(|| text(g.get("driver_version")))),
        "os": os,
    })
}

fn letter(g: usize) -> char {
    char::from(LETTERS[g])
}

/// Display class of a settings verdict.
fn verdict_class(verdict: &str) -> &'static str {
    // SINGLE RUN and SETTINGS UNKNOWN are neither good nor bad.
    match verdict {
        settings::FAIR_MATCH => "good",
        settings::MISMATCH => "bad",
        _ => "muted",
    }
}

/// The runs behind the aggregates of side `g` (the valid measured runs, as
/// [`series::series_summary`] takes them, that did not fail the verifier),
/// file names prefixed with the side letter.
fn behind_aggregates<'a>(runs: &'a [ReportRun], group: &str, g: usize) -> Vec<(String, &'a Value)> {
    runs.iter()
        .filter(|r| {
            r.group == group
                && r.verified != Some(false)
                && r.doc.get("valid") == Some(&Value::Bool(true))
                && r.doc.get("is_warmup_run") != Some(&Value::Bool(true))
        })
        .map(|r| (format!("{}/{}", letter(g), r.file), &r.doc))
        .collect()
}

/// The distinct settings fingerprints (`cfg#...`) of these runs.
fn cfg_text(side: &[(String, &Value)]) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for (_, d) in side {
        let t = d
            .pointer("/settings/fingerprint_short")
            .and_then(Value::as_str)
            .unwrap_or("settings not read");
        if !seen.contains(&t) {
            seen.push(t);
        }
    }
    if seen.is_empty() { "no valid measured run".to_owned() } else { seen.join(", ") }
}

/// The game settings of side `b` against side A: [`settings::compare`] over
/// the runs behind the aggregates of both sides. `FAIR MATCH (Identical
/// Settings)` only when every one of them has the same settings; a side
/// without such a run leaves `SETTINGS UNKNOWN`. Adds the display `class`,
/// a `title`, one row per differing setting with the distinct values of
/// each side (`rows`) and the lines for the page's warnings (`notes`).
fn settings_vs_a(runs: &[ReportRun], groups: &[&str], b: usize) -> Value {
    let side_a = behind_aggregates(runs, groups[0], 0);
    let side_b = behind_aggregates(runs, groups[b], b);
    let both: Vec<(String, &Value)> = side_a.iter().chain(&side_b).cloned().collect();
    let pairs: Vec<(&str, &Value)> = both.iter().map(|(f, d)| (f.as_str(), *d)).collect();
    let mut cmp = settings::compare(&pairs);
    let empty: Vec<Value> = [(0, side_a.is_empty()), (b, side_b.is_empty())]
        .into_iter()
        .filter(|(_, empty)| *empty)
        .map(|(g, _)| json!(format!("{}: no valid measured run", letter(g))))
        .collect();
    if !empty.is_empty() {
        // The runs of one side alone say nothing about the other.
        cmp["verdict"] = json!(settings::UNKNOWN);
        cmp["differences"] = json!([]);
        cmp["not_compared"] = json!([]);
        if let Some(u) = cmp["unknown"].as_array_mut() {
            u.extend(empty);
        }
    }
    let distinct = |vals: &[Value]| {
        let mut seen: Vec<String> = Vec::new();
        for v in vals {
            let t = settings::value_text(v);
            if !seen.contains(&t) {
                seen.push(t);
            }
        }
        seen.join(" / ")
    };
    // `values` follow the compared states (a run's start, and its end when
    // it changed during the measurement): side A's first.
    let states_a = cmp["compared"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c.as_str().is_some_and(|c| c.starts_with("A/")))
        .count();
    let mut rows = Vec::new();
    for (key, compared) in [("differences", true), ("not_compared", false)] {
        for d in cmp[key].as_array().into_iter().flatten() {
            let values = d["values"].as_array().map(Vec::as_slice).unwrap_or_default();
            let (a, bv) = values.split_at(states_a.min(values.len()));
            rows.push(json!({ "setting": d["setting"], "a": distinct(a), "b": distinct(bv), "compared": compared }));
        }
    }
    let verdict = cmp["verdict"].as_str().unwrap_or(settings::UNKNOWN).to_owned();
    let n = cmp["differences"].as_array().map_or(0, Vec::len);
    let unknown: Vec<String> = cmp["unknown"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str().map(str::to_owned))
        .collect();
    let notes: Vec<String> = match verdict.as_str() {
        settings::MISMATCH => vec![format!(
            "{} vs A: SETTINGS MISMATCH in {n} game setting{}, listed below",
            letter(b),
            if n == 1 { "" } else { "s" }
        )],
        settings::UNKNOWN => vec![format!(
            "{} vs A: game settings unknown, not compared: {}",
            letter(b),
            series::limited(&unknown, 3, "; ")
        )],
        _ => Vec::new(),
    };
    cmp["title"] = json!(notes.first().cloned().unwrap_or_else(|| format!("A and {}: {}", letter(b), cfg_text(&both))));
    cmp["class"] = json!(verdict_class(&verdict));
    cmp["rows"] = json!(rows);
    cmp["notes"] = json!(notes);
    cmp
}

/// What the folder check found wrong with one side
/// ([`crate::folder::series_problems`]: unreadable run files, run files
/// copied, missing, renamed or from another series, the summary check).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SideCheck {
    /// The side (`ReportRun::group`).
    pub group: String,
    /// One line per failed check; empty when the folder is one intact series.
    pub problems: Vec<String>,
}

/// Renders the report without folder checks: every side is marked "series
/// not checked", so the page never claims a verified series.
pub fn render(runs: &[ReportRun], generated_utc: &str) -> Result<String, String> {
    render_checked(runs, &[], generated_utc)
}

/// Renders the report with the folder check of each side. The page names
/// every problem, and its "verified" line stands only when every side was
/// checked, has no problem and every run file passed the verifier. Groups
/// keep the order in which they first appear.
pub fn render_checked(runs: &[ReportRun], sides: &[SideCheck], generated_utc: &str) -> Result<String, String> {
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
    // A run that fails the verifier stays in the run table (marked FAIL) but
    // is left out of every aggregate and comparison of its side.
    let summaries: Vec<Value> = groups
        .iter()
        .map(|g| {
            let side: Vec<&ReportRun> = runs.iter().filter(|r| r.group == *g).collect();
            let measured = side
                .iter()
                .filter(|r| r.doc.get("is_warmup_run") != Some(&Value::Bool(true)))
                .count();
            // The planned runs as the documents state them (`run.of`), not the
            // files found: a missing run then shows as missing.
            let planned = side
                .iter()
                .find_map(|r| r.doc.pointer("/run/of").and_then(Value::as_u64))
                .map_or(measured, |of| usize::try_from(of).unwrap_or(usize::MAX).max(measured));
            let docs: Vec<(String, Value)> = side
                .iter()
                .filter(|r| r.verified != Some(false))
                .map(|r| (r.file.clone(), r.doc.clone()))
                .collect();
            let mut sum = series::series_summary(&docs, u32::try_from(planned).unwrap_or(u32::MAX), Vec::new());
            let failed: Vec<Value> = side
                .iter()
                .filter(|r| r.verified == Some(false))
                .map(|r| json!(format!("{} failed the verifier: left out of every aggregate and comparison", r.file)))
                .collect();
            if let Some(w) = sum["warnings"].as_array_mut() {
                w.extend(failed);
            }
            sum
        })
        .collect();
    let groups_json: Vec<Value> = groups
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let own = summaries[i]["comparability"]["settings"].as_str().unwrap_or(settings::UNKNOWN);
            let (side, other) = (letter(i).to_string(), i > 0);
            let check = sides.iter().find(|s| s.group == *name);
            json!({
                "name": name,
                "series_checked": check.is_some(),
                "problems": check.map_or(&[][..], |c| c.problems.as_slice()),
                "summary": summaries[i],
                "compare": if other { series::compare_sides(&summaries[0], &summaries[i], ("A", &side)) } else { Value::Null },
                "settings": {
                    "verdict": own,
                    "class": verdict_class(own),
                    "cfg": cfg_text(&behind_aggregates(runs, name, i)),
                },
                "settings_vs_a": if other { settings_vs_a(runs, &groups, i) } else { Value::Null },
            })
        })
        .collect();
    let runs_json: Vec<Value> = runs
        .iter()
        .map(|r| run_json(r, groups.iter().position(|g| *g == r.group).unwrap_or(0)))
        .collect();
    let definitions = runs
        .iter()
        .filter(|r| r.verified == Some(true))
        .find_map(|r| r.doc.get("definitions").filter(|d| d.is_object()).cloned())
        .or_else(|| {
            runs.iter()
                .filter(|r| r.verified != Some(false))
                .find_map(|r| r.doc.get("definitions").filter(|d| d.is_object()).cloned())
        })
        .unwrap_or_else(crate::report::definitions_json);
    let data = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "generated": generated_utc,
        "hitch_ms": crate::stats::HITCH_THRESHOLDS_MS,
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
            collectors: Vec::new(),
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
        assert_eq!(d["version"], json!(env!("CARGO_PKG_VERSION")));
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
                collectors: Vec::new(),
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
    fn run_rows_carry_the_settings_seal() {
        use crate::settings::{Preset, SettingsRecord, tests::compliant_record};
        let make = |idx: u32, preset: Preset, settings: SettingsRecord| {
            let c = Config { preset, ..Config::default() };
            let mut rep = sample_report(idx, 60.0, true);
            rep.frame_generation = crate::framegen::FrameGenCheck::measured(3600, 1, 3600);
            rep.settings = settings;
            ReportRun {
                group: "A".into(),
                file: format!("run_{idx:02}.json"),
                doc: rep.to_json(&c),
                frames: Vec::new(),
                verified: None,
                collectors: Vec::new(),
            }
        };
        let runs = [
            make(1, Preset::Custom, compliant_record()),
            make(2, Preset::High1440, compliant_record()),
            make(3, Preset::High1440, SettingsRecord::default()),
        ];
        let d = data_of(&render(&runs, "x").unwrap());
        let r = &d["runs"];
        assert_eq!((r[0]["seal"].as_str(), r[0]["seal_class"].as_str()), (Some("CUSTOM / UNRANKED"), Some("muted")));
        assert_eq!((r[1]["seal"].as_str(), r[1]["seal_class"].as_str()), (Some("VALIDATED \u{b7} 1440P-HIGH"), Some("good")));
        let label = r[1]["settings_label"].as_str().unwrap();
        assert!(label.starts_with("1440p | Render 1706x960 | Base:X | ") && label.contains(" | FG:Off | cfg#"), "{label}");
        assert_eq!(
            r[2]["seal"],
            json!("CUSTOM (NON-COMPLIANT: no prewarm run before this run (warmup_runs = 1); settings not read (unavailable: not read))")
        );
        assert_eq!(r[2]["seal_class"], json!("bad"));
        assert_eq!(r[2]["settings_label"], json!("settings not read (unavailable: not read)"));
        // The series block of the group cannot compare run 3.
        assert_eq!(d["groups"][0]["summary"]["comparability"]["settings"], json!(crate::settings::UNKNOWN));
        // The template shows the column, with the label as tooltip.
        for needle in ["text: 'Settings'", "r.seal_class", "title: r.settings_label", "r.seal })"] {
            assert!(TEMPLATE.contains(needle), "{needle}");
        }
    }

    /// Five sides against A (`Legend`, two runs with the sample settings):
    /// B with low hair, C with one run at 720p render size plus an invalid
    /// run, D with one unread run on another route file, E without a valid
    /// run.
    fn five_sides() -> Vec<ReportRun> {
        use crate::settings::{SettingsRecord, Snapshot, tests::sample_snapshot};
        let read = |s: Snapshot| SettingsRecord { start: Ok(s.clone()), end: Ok(s), prewarm: None };
        let side = |group: &str, idx: u32, valid: bool, settings: SettingsRecord| {
            let mut rep = sample_report(idx, 60.0, valid);
            rep.settings = settings;
            ReportRun {
                group: group.into(),
                file: format!("run_{idx:02}.json"),
                doc: rep.to_json(&Config::default()),
                frames: Vec::new(),
                verified: None,
                collectors: Vec::new(),
            }
        };
        let mut low_hair = sample_snapshot().to_json();
        low_hair["graphics"]["hairQuality"] = json!("Low");
        let low_hair = Snapshot::from_json(&low_hair).unwrap();
        let mut small = sample_snapshot();
        small.render = [1280, 720];
        let mut runs = vec![
            side("Legend", 1, true, read(sample_snapshot())),
            side("Legend", 2, true, read(sample_snapshot())),
            side("LarpCity", 1, true, read(low_hair.clone())),
            side("LarpCity", 2, true, read(low_hair)),
            side("Third", 1, true, read(small)),
            side("Third", 2, true, read(sample_snapshot())),
            side("Third", 3, false, SettingsRecord::default()),
            side("Fourth", 1, true, read(sample_snapshot())),
            side("Fourth", 2, true, SettingsRecord::default()),
            side("Fifth", 1, false, read(sample_snapshot())),
        ];
        for r in &mut runs[7..9] {
            r.doc["route"]["sha256"] = json!("c".repeat(64));
        }
        runs
    }

    #[test]
    fn sides_are_compared_with_a_on_their_game_settings() {
        use crate::settings::{FAIR_MATCH, MISMATCH, UNKNOWN};
        // Identical settings on both sides; the prewarm run of A is not compared.
        let d = data_of(&render(&two_sides(), "x").unwrap());
        let (a, b) = (&d["groups"][0], &d["groups"][1]);
        assert!(a["settings_vs_a"].is_null(), "A is the baseline");
        assert_eq!((a["settings"]["verdict"].as_str(), a["settings"]["class"].as_str()), (Some(FAIR_MATCH), Some("good")));
        let cfg = a["settings"]["cfg"].as_str().unwrap();
        assert!(cfg.starts_with("cfg#") && cfg.len() == 16, "one fingerprint: {cfg}");
        let s = &b["settings_vs_a"];
        assert_eq!((s["verdict"].as_str(), s["class"].as_str()), (Some(FAIR_MATCH), Some("good")));
        assert_eq!((s["rows"].clone(), s["notes"].clone()), (json!([]), json!([])));
        assert_eq!(s["title"], json!(format!("A and B: {cfg}")));
        let files: Vec<&str> = s["runs"].as_array().unwrap().iter().filter_map(|r| r["file"].as_str()).collect();
        assert_eq!(files, ["A/run_01.json", "A/run_02.json", "B/run_01.json", "B/run_02.json"]);

        let d = data_of(&render(&five_sides(), "x").unwrap());
        let g = |i: usize| &d["groups"][i];
        let vs = |i: usize| &d["groups"][i]["settings_vs_a"];

        // B: exactly the one setting, with the value of each side.
        assert_eq!((vs(1)["verdict"].as_str(), vs(1)["class"].as_str()), (Some(MISMATCH), Some("bad")));
        assert_eq!(vs(1)["rows"], json!([{ "setting": "graphics.hairQuality", "a": "High", "b": "Low", "compared": true }]));
        assert_eq!(vs(1)["notes"], json!(["B vs A: SETTINGS MISMATCH in 1 game setting, listed below"]));
        assert_eq!(vs(1)["title"], vs(1)["notes"][0]);
        assert_eq!(g(1)["settings"]["verdict"], json!(FAIR_MATCH), "B agrees with itself");
        assert_ne!(g(1)["settings"]["cfg"], g(0)["settings"]["cfg"]);

        // C: the side's own runs differ; the invalid run 3 is left out.
        assert_eq!(g(2)["settings"]["verdict"], json!(MISMATCH));
        assert_eq!(vs(2)["verdict"], json!(MISMATCH));
        assert_eq!(
            vs(2)["rows"],
            json!([{ "setting": "applied.render", "a": "1706x960", "b": "1280x720 / 1706x960", "compared": true }])
        );
        assert_eq!(vs(2)["runs"].as_array().unwrap().len(), 4);

        // D: not compared, the unread run is named; its other route is noted with its letter.
        assert_eq!((vs(3)["verdict"].as_str(), vs(3)["class"].as_str()), (Some(UNKNOWN), Some("muted")));
        assert_eq!(vs(3)["rows"], json!([]));
        assert_eq!(vs(3)["notes"], json!(["D vs A: game settings unknown, not compared: D/run_02.json: unavailable: not read"]));
        assert_eq!(g(3)["compare"]["notes"], json!(["A and D used different route files: results are not comparable"]));

        // E: one side alone is never a match.
        assert_eq!(vs(4)["verdict"], json!(UNKNOWN));
        assert_eq!(vs(4)["unknown"], json!(["E: no valid measured run"]));
        assert_eq!(vs(4)["notes"], json!(["E vs A: game settings unknown, not compared: E: no valid measured run"]));
        assert_eq!((g(4)["settings"]["verdict"].as_str(), g(4)["settings"]["cfg"].as_str()), (Some(UNKNOWN), Some("no valid measured run")));

        // The template shows the row, the notes and the table of differences.
        for needle in [
            "text: 'Game settings'",
            "settingsCell(grp.settings_vs_a)",
            "grp.settings_vs_a.notes",
            "id=\"settings-diff\"",
            "' vs A: game settings that differ'",
            "' (not compared)'",
        ] {
            assert!(TEMPLATE.contains(needle), "{needle}");
        }
    }

    #[test]
    fn rows_are_built_from_the_run_files_and_verified() {
        let c = Config::default();
        let rep = sample_report(1, 60.0, true);
        let frames = sample_frames(60.0, false);
        let mut rep2 = rep.clone();
        crate::report::tests::fly(&mut rep2, &frames);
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
    fn the_comparison_graphic_and_the_footer_carry_the_verification_line() {
        // The preview and the SVG file come from the same commands as the
        // PNG file; the footer of the page shows the same line.
        for part in [
            "id=\"bf-graphic\"",
            "id=\"export-png\"",
            "id=\"export-svg\"",
            "id=\"mark\"",
            "const PROJECT_URL = 'github.com/VIrage-bench/VIrage';",
            "return head + 'verified against raw CSV & SHA-256';",
            "return head + 'NOT verified: '",
            "if (n > 0 && failed === 0 && unchecked === 0 && broken === 0 && unseen === 0)",
            "return head + 'NOT verified: the series check failed for ' + sides(broken);",
            "return head + 'not verified: the series folder of ' + sides(unseen) + ' was not checked';",
            "warn(sideName(g) + ': SERIES CHECK FAILED: ' + x);",
            "rec.replay(new SvgPainter(GRAPHIC",
            "GRAPHIC_REC.rec.replay(new CanvasPainter(",
            "new XMLSerializer().serializeToString(svg)",
            "c.toBlob(",
        ] {
            assert!(TEMPLATE.contains(part), "{part}");
        }
        // The claim follows every run's verdict, which every run carries,
        // and every side's folder check.
        let d = data_of(&render(&two_sides(), "2026-12-13T12:00:00Z").unwrap());
        assert!(d["runs"].as_array().unwrap().iter().all(|r| r["verified"] == json!(true)));
        assert!(d["groups"].as_array().unwrap().iter().all(|g| g["series_checked"] == json!(false)), "render alone checks no folder");
        let sides = [
            SideCheck { group: "Legend-1.2".into(), problems: Vec::new() },
            SideCheck { group: "LarpCity-0.9".into(), problems: vec!["file_names: run_01.json holds run 2".into()] },
        ];
        let d = data_of(&render_checked(&two_sides(), &sides, "x").unwrap());
        let groups = d["groups"].as_array().unwrap();
        assert_eq!((&groups[0]["series_checked"], &groups[0]["problems"]), (&json!(true), &json!([])));
        assert_eq!(groups[1]["problems"], json!(["file_names: run_01.json holds run 2"]));
    }

    #[test]
    fn the_machine_of_each_run_is_named_for_the_graphic() {
        for (brand, short) in [
            ("12th Gen Intel(R) Core(TM) i9-12900K", "Intel Core i9-12900K"),
            ("AMD Ryzen 9 7950X3D 16-Core Processor          ", "AMD Ryzen 9 7950X3D"),
            ("Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz", "Intel Core i7-8700K"),
            ("AMD Ryzen 7 5800X3D 8-Core Processor", "AMD Ryzen 7 5800X3D"),
            ("Intel\u{ae} Core\u{2122} Ultra 9 285K", "Intel Core Ultra 9 285K"),
            ("CPU", "CPU"),
        ] {
            assert_eq!(cpu_short(brand), short, "{brand}");
        }
        // As the live run wrote it: the title rendered on the second adapter.
        let gpu = |name: &str, vram: u64, nv: Option<&str>| {
            json!({ "name": name, "dedicated_vram_mb": vram, "driver_version": "32.0.15.9649", "driver_version_vendor": nv })
        };
        let mut doc = json!({
            "system": {
                "os": "Windows 10 Pro 22H2", "os_build": "19045.6466",
                "cpu": "12th Gen Intel(R) Core(TM) i9-12900K", "logical_cores": 24, "ram_mb": 32523,
                "gpus": [gpu("Intel(R) UHD Graphics 770", 128, None), gpu("NVIDIA GeForce RTX 4080", 16050, Some("596.49"))],
            },
            "telemetry": { "adapter": "Intel(R) UHD Graphics 770" },
        });
        let s = system_json(&doc);
        assert_eq!(s["cpu"], json!("Intel Core i9-12900K"));
        assert_eq!((s["threads"].as_u64(), s["ram_gib"].as_u64()), (Some(24), Some(32)));
        assert_eq!((s["gpu"].as_str(), s["gpu_pick"].as_str()), (Some("Intel(R) UHD Graphics 770"), Some("title")));
        assert_eq!(s["vram_gib"], json!(0), "128 MiB round down to 0 GiB");
        assert_eq!(s["driver"], json!("32.0.15.9649"), "the Windows driver version without a vendor number");
        assert_eq!(s["os"], json!("Windows 10 Pro 22H2 (19045.6466)"));
        doc["telemetry"]["adapter"] = json!("NVIDIA GeForce RTX 4080");
        let s = system_json(&doc);
        assert_eq!((s["gpu"].as_str(), s["vram_gib"].as_u64(), s["driver"].as_str()), (Some("NVIDIA GeForce RTX 4080"), Some(16), Some("596.49")));
        // Without the telemetry's adapter: the largest, and it says so.
        doc["telemetry"]["adapter"] = json!("");
        let s = system_json(&doc);
        assert_eq!((s["gpu"].as_str(), s["gpu_pick"].as_str()), (Some("NVIDIA GeForce RTX 4080"), Some("largest")));
        doc["system"]["gpus"] = json!([gpu("Radeon RX 7900 XTX", 24560, None)]);
        assert_eq!(system_json(&doc)["gpu_pick"], json!("only"));
        doc["system"]["gpus"] = json!([]);
        doc["system"]["ram_mb"] = json!(0);
        let s = system_json(&doc);
        assert!(s["gpu"].is_null() && s["gpu_pick"].is_null() && s["vram_gib"].is_null() && s["ram_gib"].is_null());
        assert!(system_json(&json!({})).is_null());
        // The graphic shows it under the metrics, one row per part.
        for part in [
            "'hitches_50ms', 'hitches_100ms', 'vram_peak_mb']",
            "rows.push({ header: 'System' });",
            "['CPU', function (s)",
            "['RAM', function (s)",
            "['GPU', function (s)",
            "['VRAM', function (s)",
            "['GPU driver', function (s)",
            "['Windows', function (s)",
            "s.gpu_pick === 'largest' ? ' (assumed)'",
        ] {
            assert!(TEMPLATE.contains(part), "{part}");
        }
        // Every run of the page carries it.
        let d = data_of(&render(&two_sides(), "2026-12-13T12:00:00Z").unwrap());
        for r in d["runs"].as_array().unwrap() {
            assert_eq!(r["sys"]["gpu"], json!("Test GPU"));
            assert_eq!((r["sys"]["gpu_pick"].as_str(), r["sys"]["ram_gib"].as_u64(), r["sys"]["vram_gib"].as_u64()), (Some("title"), Some(16), Some(8)));
            assert_eq!(r["sys"]["cpu"], json!("Test"));
        }
    }

    #[test]
    fn template_has_one_data_slot_and_no_html_sinks() {
        assert_eq!(TEMPLATE.matches(DATA_MARKER).count(), 1);
        for sink in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "eval(", "new Function"] {
            assert!(!TEMPLATE.contains(sink), "{sink}");
        }
        assert!(TEMPLATE.contains("textContent"));
    }

    #[test]
    fn html_exports_story_intro_passes_collectors_and_prefers_verified_definitions() {
        use crate::collectors::CollectorMetricSummary;
        use crate::report::{PassSummary, QpcWindow, StoryIntro};

        let mut bad = run("A", 1, 60.0, false, false);
        bad.verified = Some(false);
        bad.doc["definitions"] = json!({ "tampered": "not trusted" });

        let mut good = run("A", 2, 60.0, false, false);
        good.doc["story_intro"] = json!(StoryIntro::Running.key());
        let pass = PassSummary {
            index: 0,
            name: "zone-1".into(),
            frames: 1800,
            duration_s: 30.0,
            avg_fps: Some(60.0),
            p50_ms: Some(16.6),
            p95_ms: Some(17.1),
            p99_ms: Some(18.0),
            low_1pct_avg_fps: Some(55.5),
            qpc_window: Some(QpcWindow {
                qpc_hz: 10_000_000,
                start_ticks: 1_000_000,
                end_ticks: 301_000_000,
            }),
        };
        good.doc["passes"] = json!([pass.to_json()]);
        good.collectors.push(CollectorMetricSummary {
            collector: "kelvaroq".into(),
            metric: "memory.latency_ns".into(),
            samples: 10,
            min: 75.0,
            mean: 82.0,
            p50: 81.0,
            p95: 90.0,
            max: 92.0,
            first: 80.0,
            last: 84.0,
            delta: Some(4.0),
            series: vec![[0.0, 80.0], [1.0, 84.0]],
        });

        let page = render(&[bad, good], "2026-12-15T12:00:00Z").unwrap();
        let d = data_of(&page);
        assert!(
            d["definitions"].get("tampered").is_none()
                && d["definitions"]["native_engine_fps"].is_string(),
            "verified run definitions must take precedence over failed run"
        );
        assert_eq!(d["runs"][1]["story_intro"], json!("running"));
        assert_eq!(d["runs"][1]["passes"][0]["name"], json!("zone-1"));
        assert_eq!(d["runs"][1]["collectors"][0]["collector"], json!("kelvaroq"));
        for needle in ["Story intro", "passes-card", "collectors-card", "buildPasses", "buildCollectors"] {
            assert!(TEMPLATE.contains(needle), "{needle}");
        }

        // Tampered/corrupt `"passes": [null, 42, {valid}]` must drop non-objects
        // cleanly instead of crashing `buildPasses()` in the template.
        let mut corrupt = run("A", 3, 60.0, false, false);
        corrupt.verified = Some(false);
        corrupt.doc["passes"] = json!([Value::Null, 42, { "index": 0, "name": "ok-pass", "frames": 10 }]);
        let page2 = render(&[corrupt], "2026-12-15T12:00:00Z").unwrap();
        let d2 = data_of(&page2);
        let arr = d2["runs"][0]["passes"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["name"], json!("ok-pass"));

        // When all runs failed verification, tampered definitions must NOT leak
        // and malformed non-array `passes` must degrade cleanly to `[]`.
        let mut only_bad = run("A", 1, 60.0, false, false);
        only_bad.verified = Some(false);
        only_bad.doc["definitions"] = json!({ "tampered": "attacker text" });
        only_bad.doc["passes"] = json!({ "not": "an array" });
        let fallback_page = render(&[only_bad], "2026-12-15T12:00:00Z").unwrap();
        let fd = data_of(&fallback_page);
        assert!(fd["definitions"].get("tampered").is_none());
        assert!(fd["definitions"]["native_engine_fps"].is_string());
        assert_eq!(fd["runs"][0]["passes"], json!([]));
        // Comparison graphic must forward `grp.compare` to `verdictText`.
        assert!(TEMPLATE.contains("verdictText(grp.compare ? grp.compare.metrics[m[0]] : null, grp.compare)"));
    }

    #[test]
    fn run_rows_carry_internal_render_and_output_resolution() {
        use crate::settings::{SettingsRecord, Snapshot, tests::sample_snapshot};
        let make = |idx: u32, start: Result<Snapshot, String>, end: Result<Snapshot, String>| {
            let mut rep = sample_report(idx, 60.0, true);
            rep.settings = SettingsRecord { start, end, prewarm: None };
            ReportRun {
                group: "A".into(),
                file: format!("run_{idx:02}.json"),
                doc: rep.to_json(&Config::default()),
                frames: Vec::new(),
                verified: Some(true),
                collectors: Vec::new(),
            }
        };
        let scaled = sample_snapshot(); // 1706x960 -> 2560x1440 (Mode2o3)
        let mut native = sample_snapshot();
        native.render = [2560, 1440];
        native.scaling_applied = 0; // Mode1o1
        let mut sneaky = sample_snapshot();
        sneaky.render = [1280, 720];
        sneaky.scaling_applied = 0; // Mode1o1 but engine renders 720p

        let runs = [
            make(1, Ok(scaled.clone()), Ok(scaled.clone())),
            make(2, Ok(native.clone()), Ok(native.clone())),
            make(3, Ok(sneaky.clone()), Ok(sneaky.clone())),
            make(4, Ok(scaled.clone()), Ok(sneaky)),
            make(5, Err("not read".into()), Err("not read".into())),
            make(6, Ok(scaled), Err("not read".into())),
        ];
        let d = data_of(&render(&runs, "x").unwrap());
        let r = &d["runs"];
        assert_eq!(r[0]["res"], json!("1706x960 \u{2192} 2560x1440 (Mode2o3)"));
        assert_eq!(r[1]["res"], json!("2560x1440 (native)"));
        assert_eq!(r[2]["res"], json!("1280x720 \u{2192} 2560x1440 (Mode1o1)"));
        assert_eq!(
            r[3]["res"],
            json!("changed during run: 1706x960 \u{2192} 2560x1440 (Mode2o3) / 1280x720 \u{2192} 2560x1440 (Mode1o1)")
        );
        assert!(r[4]["res"].is_null());
        assert!(r[5]["res"].is_null(), "unread end-of-run settings must not claim a comparable resolution");
        for needle in ["Resolution (render \u{2192} output)", "function sideRes", "function resVsA"] {
            assert!(TEMPLATE.contains(needle), "{needle}");
        }
    }

    #[test]
    fn cpu_short_handles_non_ascii_and_accented_names_without_panicking() {
        assert_eq!(cpu_short("12th Gen Intel(R) Core(TM) i9-12900K"), "Intel Core i9-12900K");
        assert_eq!(cpu_short("Intel® Core™ i7-13700K 12e gén"), "Intel Core i7-13700K 12e gén");
        assert_eq!(cpu_short("Processeur één"), "Processeur één");
        assert_eq!(cpu_short("é"), "é");
        assert_eq!(cpu_short("12ème Gen AMD Ryzen 7"), "12ème Gen AMD Ryzen 7");
    }
}
