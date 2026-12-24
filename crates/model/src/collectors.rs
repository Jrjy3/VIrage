// SPDX-License-Identifier: GPL-3.0-or-later
//! External collector (`metrics/*.jsonl`) ingestion and QPC-window alignment.
//!
//! Implements the shared collector contract documented in `docs/collectors.md`:
//! each producer writes UTF-8 JSON Lines under `<run_dir>/metrics/<name>.jsonl`
//! with `{ "metric": String, "value": f64, "qpc_ns": u64 }`. Samples are
//! filtered to the run's or pass's half-open interval
//! `[capture_start_qpc_ns, capture_end_qpc_ns)` and aggregated into summary
//! statistics plus bounded time-series points for `report.html`.
//!
//! Privacy: only bounded numeric values and sanitized ASCII metric/collector
//! identifiers are retained; arbitrary strings or paths are never echoed.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use crate::report::round;

/// Collector contract version (`docs/collectors.md`).
pub const COLLECTOR_CONTRACT_VERSION: u32 = 1;
/// Largest single `metrics/*.jsonl` file read from disk (16 MiB).
pub const MAX_COLLECTOR_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of collector files loaded from one `metrics/` directory.
pub const MAX_COLLECTOR_FILES: usize = 32;
/// Maximum downsampled `[t_s, value]` points emitted per metric in HTML reports.
pub const MAX_SERIES_POINTS: usize = 600;

/// One parsed line from a `metrics/*.jsonl` collector file.
#[derive(Clone, Debug, PartialEq)]
pub struct CollectorSample {
    pub metric: String,
    pub value: f64,
    pub qpc_ns: u64,
}

/// Aggregated statistics and downsampled series for one `(collector, metric)`
/// inside a half-open `[start_qpc_ns, end_qpc_ns)` measurement window.
#[derive(Clone, Debug, PartialEq)]
pub struct CollectorMetricSummary {
    pub collector: String,
    pub metric: String,
    pub samples: usize,
    pub min: f64,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
    /// The first and last samples of the window in time order.
    pub first: f64,
    pub last: f64,
    /// `last - baseline`, the baseline being the metric's last sample at or
    /// before the window's start: the total over the window of a counter that
    /// only grows (dropped draws), drops before the first in-window sample
    /// included. `None` without a baseline sample or when the counter went
    /// down (a reset).
    pub delta: Option<f64>,
    /// Downsampled `[t_s, value]` pairs relative to `start_qpc_ns`.
    pub series: Vec<[f64; 2]>,
}

fn safe_round(v: f64, digits: i32) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    let r = round(v, digits);
    if r.is_finite() { r } else { v }
}

impl CollectorMetricSummary {
    pub fn to_json(&self) -> Value {
        json!({
            "collector": self.collector,
            "metric": self.metric,
            "samples": self.samples,
            "min": safe_round(self.min, 4),
            "mean": safe_round(self.mean, 4),
            "p50": safe_round(self.p50, 4),
            "p95": safe_round(self.p95, 4),
            "max": safe_round(self.max, 4),
            "first": safe_round(self.first, 4),
            "last": safe_round(self.last, 4),
            "delta": self.delta.map(|d| safe_round(d, 4)),
            "series": self.series.iter().map(|&[t, v]| [safe_round(t, 4), safe_round(v, 4)]).collect::<Vec<_>>(),
        })
    }

    /// The summary a run document keeps: the figures without the series.
    pub fn to_run_json(&self) -> Value {
        let mut v = self.to_json();
        if let Some(o) = v.as_object_mut() {
            o.remove("series");
        }
        v
    }
}

/// Outcome of loading and aligning every `metrics/*.jsonl` file in a folder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CollectorLoadReport {
    pub summaries: Vec<CollectorMetricSummary>,
    pub malformed_lines: usize,
    pub out_of_window_samples: usize,
    pub skipped_files: Vec<String>,
}

/// Safe ASCII identifier for a collector file stem or metric name:
/// `[A-Za-z0-9_.:/-]{1,128}`, never starting with `/`, never containing `..`,
/// drive prefixes (`C:...`), or POSIX user-profile path segments (`/users/`,
/// `/home/`).
pub fn valid_metric_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if !(1..=128).contains(&bytes.len()) || bytes[0] == b'/' {
        return false;
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    if name.contains("..") || name.contains(":/") {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if lower.contains("/users/") || lower.contains("/home/") {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'/' | b'-'))
}

fn valid_collector_stem(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Parses JSONL collector lines, returning valid samples and the count of
/// malformed or rejected lines.
pub fn parse_jsonl(text: &str) -> (Vec<CollectorSample>, usize) {
    let mut samples = Vec::new();
    let mut malformed = 0usize;
    for raw in text.trim_start_matches('\u{FEFF}').lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            malformed += 1;
            continue;
        };
        let metric = obj.get("metric").and_then(Value::as_str);
        let value = obj.get("value").and_then(Value::as_f64).filter(|v| v.is_finite());
        let qpc_ns = obj.get("qpc_ns").and_then(Value::as_u64);
        match (metric, value, qpc_ns) {
            (Some(m), Some(v), Some(ns)) if valid_metric_name(m) => {
                samples.push(CollectorSample {
                    metric: m.to_owned(),
                    value: v,
                    qpc_ns: ns,
                });
            }
            _ => malformed += 1,
        }
    }
    (samples, malformed)
}

fn nearest_rank(sorted: &[f64], p: f64) -> f64 {
    debug_assert!(!sorted.is_empty());
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn downsample(points: &[[f64; 2]], max_points: usize) -> Vec<[f64; 2]> {
    if points.len() <= max_points || max_points < 2 {
        return points.to_vec();
    }
    let mut out = Vec::with_capacity(max_points);
    let last = points.len() - 1;
    for i in 0..max_points {
        let idx = i * last / (max_points - 1);
        out.push(points[idx]);
    }
    out
}

/// Filters `samples` to the half-open interval `[start_qpc_ns, end_qpc_ns)`
/// and aggregates each metric deterministically. Returns `(summaries, out_of_window)`.
pub fn summarize_window(
    collector: &str,
    samples: &[CollectorSample],
    start_qpc_ns: u64,
    end_qpc_ns: u64,
) -> (Vec<CollectorMetricSummary>, usize) {
    if start_qpc_ns >= end_qpc_ns {
        return (Vec::new(), samples.len());
    }
    let mut grouped: BTreeMap<&str, Vec<(u64, f64)>> = BTreeMap::new();
    // Per metric, the latest sample at or before the start: the counter's
    // value when the window opened.
    let mut baseline: BTreeMap<&str, (u64, f64)> = BTreeMap::new();
    let mut out_of_window = 0usize;
    for s in samples {
        if s.qpc_ns <= start_qpc_ns {
            let b = baseline.entry(s.metric.as_str()).or_insert((s.qpc_ns, s.value));
            if s.qpc_ns >= b.0 {
                *b = (s.qpc_ns, s.value);
            }
        }
        if s.qpc_ns >= start_qpc_ns && s.qpc_ns < end_qpc_ns {
            grouped.entry(s.metric.as_str()).or_default().push((s.qpc_ns, s.value));
        } else {
            out_of_window += 1;
        }
    }
    let mut out = Vec::with_capacity(grouped.len());
    for (metric, mut pts) in grouped {
        pts.sort_by_key(|&(ns, _)| ns);
        let (first, last) = (pts[0].1, pts[pts.len() - 1].1);
        let mut vals: Vec<f64> = pts.iter().map(|&(_, v)| v).collect();
        vals.sort_by(f64::total_cmp);
        let mut mean = 0.0f64;
        for (i, &v) in vals.iter().enumerate() {
            let n = (i + 1) as f64;
            mean += (v - mean) / n;
        }
        let series_all: Vec<[f64; 2]> = pts
            .iter()
            .map(|&(ns, v)| [(ns - start_qpc_ns) as f64 / 1e9, v])
            .collect();
        out.push(CollectorMetricSummary {
            collector: collector.to_owned(),
            metric: metric.to_owned(),
            samples: vals.len(),
            min: vals[0],
            mean: if mean.is_finite() { mean } else { vals[vals.len() / 2] },
            p50: nearest_rank(&vals, 0.50),
            p95: nearest_rank(&vals, 0.95),
            max: vals[vals.len() - 1],
            first,
            last,
            delta: baseline.get(metric).map(|&(_, b)| last - b).filter(|d| *d >= 0.0),
            series: downsample(&series_all, MAX_SERIES_POINTS),
        });
    }
    (out, out_of_window)
}

/// Reads `<dir>/metrics/*.jsonl` (if the `metrics` subdirectory exists) and
/// summarizes every valid collector metric inside `[start_qpc_ns, end_qpc_ns)`.
pub fn load_metrics_dir(dir: &Path, start_qpc_ns: u64, end_qpc_ns: u64) -> CollectorLoadReport {
    load_metrics_folder(&dir.join("metrics"), start_qpc_ns, end_qpc_ns)
}

/// Reads `<metrics_dir>/*.jsonl` directly (e.g. a launcher-owned
/// `BENCHMARK_METRICS_DIR` or `<series>/metrics`) and summarizes every valid
/// collector metric inside `[start_qpc_ns, end_qpc_ns)`.
pub fn load_metrics_folder(metrics_dir: &Path, start_qpc_ns: u64, end_qpc_ns: u64) -> CollectorLoadReport {
    let mut report = CollectorLoadReport::default();
    let Ok(entries) = std::fs::read_dir(metrics_dir) else {
        return report;
    };
    let mut files: Vec<(String, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            let stem = name.strip_suffix(".jsonl")?.to_owned();
            if !valid_collector_stem(&stem) {
                return None;
            }
            Some((stem, e.path()))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    for (stem, path) in files.into_iter().take(MAX_COLLECTOR_FILES) {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            report.skipped_files.push(format!("{stem}.jsonl (unreadable)"));
            continue;
        };
        if !meta.file_type().is_file() || meta.len() > MAX_COLLECTOR_FILE_BYTES {
            report.skipped_files.push(format!("{stem}.jsonl (skipped: non-file or > 16 MiB)"));
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            report.skipped_files.push(format!("{stem}.jsonl (not UTF-8)"));
            continue;
        };
        let (samples, malformed) = parse_jsonl(&text);
        report.malformed_lines += malformed;
        let (summaries, outside) = summarize_window(&stem, &samples, start_qpc_ns, end_qpc_ns);
        report.out_of_window_samples += outside;
        report.summaries.extend(summaries);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_jsonl_rejects_bad_lines_non_finite_values_and_path_like_metrics() {
        let input = "\
            {\"metric\":\"memory.latency_ns\",\"value\":82,\"qpc_ns\":1000}\n\
            {\"metric\":\"gpu.clock_mhz\",\"value\":2415.5,\"qpc_ns\":2000}\n\
            {\"metric\":\"C:/Users/alice/secret\",\"value\":1,\"qpc_ns\":3000}\n\
            {\"metric\":\"../escape\",\"value\":1,\"qpc_ns\":4000}\n\
            {\"metric\":\"bad.nan\",\"value\":\"NaN\",\"qpc_ns\":5000}\n\
            not json\n\
            {\"metric\":\"missing_qpc\",\"value\":1}\n";
        let (samples, malformed) = parse_jsonl(input);
        assert_eq!(samples.len(), 2);
        assert_eq!(malformed, 5);
        assert_eq!(samples[0].metric, "memory.latency_ns");
        assert_eq!(samples[1].value, 2415.5);
    }

    #[test]
    fn summarize_window_uses_half_open_interval_and_computes_stats() {
        let samples = vec![
            CollectorSample { metric: "lat_ns".into(), value: 999.0, qpc_ns: 999 },
            CollectorSample { metric: "lat_ns".into(), value: 10.0, qpc_ns: 1_000 },
            CollectorSample { metric: "lat_ns".into(), value: 20.0, qpc_ns: 2_000_000_000 },
            CollectorSample { metric: "lat_ns".into(), value: 30.0, qpc_ns: 3_000_000_000 },
            CollectorSample { metric: "lat_ns".into(), value: 888.0, qpc_ns: 4_000_000_000 },
        ];
        let (summaries, outside) = summarize_window("kelvaroq", &samples, 1_000, 4_000_000_000);
        assert_eq!(outside, 2, "qpc_ns < start and qpc_ns == end must be excluded");
        assert_eq!(summaries.len(), 1);
        let s = &summaries[0];
        assert_eq!((s.collector.as_str(), s.metric.as_str(), s.samples), ("kelvaroq", "lat_ns", 3));
        assert_eq!((s.min, s.mean, s.p50, s.max), (10.0, 20.0, 20.0, 30.0));
        assert_eq!(s.series.len(), 3);
        assert!((s.series[0][0] - 0.0).abs() < 1e-9);
    }

    #[test]
    fn load_metrics_dir_reads_jsonl_files_and_downsamples_large_series() {
        let dir = std::env::temp_dir().join(format!("bf-collectors-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mdir = dir.join("metrics");
        std::fs::create_dir_all(&mdir).unwrap();
        let mut lines = String::new();
        for i in 0..1000u64 {
            lines.push_str(&format!(
                "{{\"metric\":\"shader.queue_depth\",\"value\":{},\"qpc_ns\":{}}}\n",
                i % 16,
                10_000_000_000 + i * 1_000_000
            ));
        }
        std::fs::write(mdir.join("victory.jsonl"), lines).unwrap();
        std::fs::write(mdir.join("ignored.txt"), "not jsonl").unwrap();

        let loaded = load_metrics_dir(&dir, 10_000_000_000, 12_000_000_000);
        assert_eq!(loaded.malformed_lines, 0);
        assert_eq!(loaded.out_of_window_samples, 0);
        assert_eq!(loaded.summaries.len(), 1);
        assert_eq!(loaded.summaries[0].samples, 1000);
        assert_eq!(loaded.summaries[0].series.len(), MAX_SERIES_POINTS);
        assert_eq!(loaded.summaries[0].to_json()["collector"], json!("victory"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metric_names_reject_posix_and_drive_paths_and_extreme_values_stay_finite() {
        for bad in [
            "/Users/alice/secret",
            "/home/alice/x",
            "C:Users/alice",
            "x/Users/alice/y",
        ] {
            assert!(!valid_metric_name(bad), "must reject `{bad}`");
        }
        let samples = vec![
            CollectorSample { metric: "huge".into(), value: 1e305, qpc_ns: 1_000 },
            CollectorSample { metric: "huge".into(), value: 1e305, qpc_ns: 2_000 },
        ];
        let (summaries, _) = summarize_window("test", &samples, 0, 5_000);
        let j = summaries[0].to_json();
        for key in ["min", "mean", "p50", "p95", "max"] {
            assert!(j[key].is_f64(), "{key} must stay numeric JSON, got {:?}", j[key]);
        }
    }
}
