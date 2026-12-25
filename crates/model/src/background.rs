// SPDX-License-Identifier: GPL-3.0-or-later
//! Load of every other process on the machine during a run, as plain
//! numbers: no process name, window title, path or user name is ever read,
//! kept or written (the `.asi` reads process IDs only to leave out the
//! title's own process, and counts the rest).
//!
//! GPU: Windows' per-process engine counters (`\GPU Engine(*)\Utilization
//! Percentage`) are attributions, not exclusive shares. Measured on an
//! RTX 4080 without hardware GPU scheduling, the counters of other
//! processes read 82 to 99 % of an engine while the title rendered on it
//! with an unchanged frame rate: under contention the counters of several
//! processes overlap in time. So the verdict uses the others' load on the
//! title's own busiest engine (`gpu_contention_pct`) only in samples where
//! the title's and the others' share of that engine add up to at most
//! [`GPU_OVERLAP_MAX_PCT`]; the other samples are counted as overlapping
//! and kept in the series, but they decide nothing.
//!
//! CPU: three processes of Windows itself work for the title. `System` and
//! `Memory Compression` page, zero and compress its memory, and `dwm` (the
//! desktop compositor) puts its frames on the screen. They would count
//! against a PC on which no other program runs (#47), so they are recorded
//! beside the others' load and taken out for the verdict.
//!
//! Sampled once a second during the measured window, plus a pre-run
//! baseline. This module holds the samples, the derived averages and peaks
//! and the `system_cleanliness` verdict, computed the same way for the
//! `.asi` and the verifier.

use serde_json::{Value, json};

use crate::report::round;

/// Sampling period during the measurement.
pub const INTERVAL_S: f64 = 1.0;
/// `CLEAN` needs the other processes' CPU average, without Windows' own two
/// processes, below this.
pub const CPU_OTHER_AVG_MAX_PCT: f64 = 5.0;
/// ... their average share of the title's busiest GPU engine below this
/// (consistent samples only).
pub const GPU_CONTENTION_AVG_MAX_PCT: f64 = 5.0;
/// A sample in which the title's and the others' share of the title's
/// busiest engine add up to more than this is inconsistent (one engine is
/// never busy for more than 100 % of the time): it is not used for the
/// verdict.
pub const GPU_OVERLAP_MAX_PCT: f64 = 105.0;
/// ... their dedicated VRAM average below the larger of this ...
pub const VRAM_OTHER_AVG_MAX_MIB: f64 = 1024.0;
/// ... and this share of the card's dedicated VRAM.
pub const VRAM_OTHER_AVG_MAX_SHARE: f64 = 0.15;
/// ... and the available RAM never below this.
pub const RAM_AVAILABLE_MIN_MIB: f64 = 1024.0;

/// `system_cleanliness` values.
pub const CLEAN: &str = "CLEAN";
pub const ELEVATED: &str = "ELEVATED_BACKGROUND_LOAD";

/// One sample: totals of every process except the title's (`*_game_*`:
/// the title's own). `None` where the source is unavailable.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Sample {
    /// Seconds since the start of the measurement (negative: baseline).
    pub t_s: f64,
    pub process_count: u32,
    pub ram_other_mib: f64,
    pub ram_game_mib: f64,
    pub ram_available_mib: f64,
    pub cpu_other_pct: f64,
    pub cpu_game_pct: f64,
    pub vram_other_mib: Option<f64>,
    /// The others' busiest engine of the adapter (any engine).
    pub gpu_other_pct: Option<f64>,
    /// The title's busiest engine.
    pub gpu_game_pct: Option<f64>,
    /// The others' summed share of that same engine.
    pub gpu_contention_pct: Option<f64>,
    /// Windows' `System` process, part of `cpu_other_pct`.
    pub windows_system_cpu_pct: Option<f64>,
    /// Windows' `Memory Compression` process, part of `cpu_other_pct`; it
    /// does not run on every PC.
    pub windows_memory_compression_cpu_pct: Option<f64>,
    /// Windows' desktop compositor `dwm`, part of `cpu_other_pct`.
    pub windows_dwm_cpu_pct: Option<f64>,
}

/// The other programs' CPU load: `cpu_other_pct` without `windows`, the
/// shares of Windows' own processes. A missing value takes nothing out.
pub fn cpu_without_windows(cpu_other_pct: f64, windows: &[Option<f64>]) -> f64 {
    (cpu_other_pct - windows.iter().flatten().sum::<f64>()).max(0.0)
}

/// Columns of `background.series` (new columns are only ever appended).
pub const COLUMNS: [&str; 14] = [
    "t_s",
    "process_count",
    "ram_other_mib",
    "ram_game_mib",
    "ram_available_mib",
    "cpu_other_pct",
    "cpu_game_pct",
    "vram_other_mib",
    "gpu_other_pct",
    "gpu_game_pct",
    "gpu_contention_pct",
    "windows_system_cpu_pct",
    "windows_memory_compression_cpu_pct",
    "windows_dwm_cpu_pct",
];

/// Documents written before Windows' own load was recorded have the first
/// columns only: their verdict counts all of `cpu_other_pct`.
pub const COLUMNS_WITHOUT_WINDOWS: usize = 11;
/// The same before `dwm` was recorded: their verdict counts it.
pub const COLUMNS_WITHOUT_DWM: usize = 13;
/// Every number of columns a document may have, this version's first.
pub const COLUMN_COUNTS: [usize; 3] = [COLUMNS.len(), COLUMNS_WITHOUT_DWM, COLUMNS_WITHOUT_WINDOWS];

/// One rounded series row, as in the JSON.
pub type Row = [Option<f64>; COLUMNS.len()];

/// Whether a row's GPU attribution is consistent: `None` without both GPU
/// numbers.
pub fn gpu_consistent(r: &Row) -> Option<bool> {
    Some(r[9]? + r[10]? <= GPU_OVERLAP_MAX_PCT)
}

impl Sample {
    pub fn row(&self) -> Row {
        [
            Some(round(self.t_s, 3)),
            Some(f64::from(self.process_count)),
            Some(round(self.ram_other_mib, 1)),
            Some(round(self.ram_game_mib, 1)),
            Some(round(self.ram_available_mib, 1)),
            Some(round(self.cpu_other_pct, 2)),
            Some(round(self.cpu_game_pct, 2)),
            self.vram_other_mib.map(|v| round(v, 1)),
            self.gpu_other_pct.map(|v| round(v, 2)),
            self.gpu_game_pct.map(|v| round(v, 2)),
            self.gpu_contention_pct.map(|v| round(v, 2)),
            self.windows_system_cpu_pct.map(|v| round(v, 2)),
            self.windows_memory_compression_cpu_pct.map(|v| round(v, 2)),
            self.windows_dwm_cpu_pct.map(|v| round(v, 2)),
        ]
    }
}

/// Everything sampled for one run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BackgroundLoad {
    /// Installed RAM.
    pub ram_total_mib: f64,
    /// Dedicated VRAM of the title's adapter (DXGI), if known.
    pub vram_total_mib: Option<f64>,
    /// `ok` or `unavailable: <why>` for the PDH GPU memory counter.
    pub vram_status: String,
    /// `ok` or `unavailable: <why>` for the PDH GPU engine counter.
    pub gpu_status: String,
    /// Taken over one second right before the warm-up.
    pub baseline: Option<Sample>,
    /// Once a second during the measurement.
    pub samples: Vec<Sample>,
    /// Time the sampler itself took per sample (worker thread), ms.
    pub cost_ms: Vec<f64>,
}

/// Averages and peaks of the rounded series (so the verifier gets the same
/// numbers from the JSON).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Summary {
    pub process_count_avg: Option<f64>,
    pub process_count_peak: Option<f64>,
    pub ram_other_avg_mib: Option<f64>,
    pub ram_other_peak_mib: Option<f64>,
    pub ram_game_peak_mib: Option<f64>,
    pub ram_available_min_mib: Option<f64>,
    pub cpu_other_avg_pct: Option<f64>,
    pub cpu_other_peak_pct: Option<f64>,
    pub windows_system_cpu_avg_pct: Option<f64>,
    pub windows_system_cpu_peak_pct: Option<f64>,
    pub windows_memory_compression_cpu_avg_pct: Option<f64>,
    pub windows_memory_compression_cpu_peak_pct: Option<f64>,
    pub windows_dwm_cpu_avg_pct: Option<f64>,
    pub windows_dwm_cpu_peak_pct: Option<f64>,
    /// Decides the CPU part of the verdict.
    pub cpu_other_without_windows_avg_pct: Option<f64>,
    pub cpu_game_avg_pct: Option<f64>,
    pub vram_other_avg_mib: Option<f64>,
    pub vram_other_peak_mib: Option<f64>,
    pub gpu_other_avg_pct: Option<f64>,
    pub gpu_other_peak_pct: Option<f64>,
    pub gpu_game_avg_pct: Option<f64>,
    /// Over the consistent samples only.
    pub gpu_contention_avg_pct: Option<f64>,
    pub gpu_contention_peak_pct: Option<f64>,
    /// Samples with both GPU numbers, and how many of them overlap.
    pub gpu_samples: usize,
    pub gpu_overlap_samples: usize,
}

fn column(rows: &[Row], c: usize) -> Vec<f64> {
    rows.iter().filter_map(|r| r[c]).collect()
}

fn avg(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

fn max(v: &[f64]) -> Option<f64> {
    v.iter().copied().reduce(f64::max)
}

fn min(v: &[f64]) -> Option<f64> {
    v.iter().copied().reduce(f64::min)
}

/// Averages and peaks of series rows.
pub fn summarize(rows: &[Row]) -> Summary {
    let r = |o: Option<f64>, d| o.map(|v| round(v, d));
    let programs: Vec<f64> = rows.iter().filter_map(|x| Some(cpu_without_windows(x[5]?, &x[11..=13]))).collect();
    let consistent: Vec<f64> = rows.iter().filter(|x| gpu_consistent(x) == Some(true)).filter_map(|x| x[10]).collect();
    Summary {
        process_count_avg: r(avg(&column(rows, 1)), 1),
        process_count_peak: max(&column(rows, 1)),
        ram_other_avg_mib: r(avg(&column(rows, 2)), 1),
        ram_other_peak_mib: max(&column(rows, 2)),
        ram_game_peak_mib: max(&column(rows, 3)),
        ram_available_min_mib: min(&column(rows, 4)),
        cpu_other_avg_pct: r(avg(&column(rows, 5)), 2),
        cpu_other_peak_pct: max(&column(rows, 5)),
        windows_system_cpu_avg_pct: r(avg(&column(rows, 11)), 2),
        windows_system_cpu_peak_pct: max(&column(rows, 11)),
        windows_memory_compression_cpu_avg_pct: r(avg(&column(rows, 12)), 2),
        windows_memory_compression_cpu_peak_pct: max(&column(rows, 12)),
        windows_dwm_cpu_avg_pct: r(avg(&column(rows, 13)), 2),
        windows_dwm_cpu_peak_pct: max(&column(rows, 13)),
        cpu_other_without_windows_avg_pct: r(avg(&programs), 2),
        cpu_game_avg_pct: r(avg(&column(rows, 6)), 2),
        vram_other_avg_mib: r(avg(&column(rows, 7)), 1),
        vram_other_peak_mib: max(&column(rows, 7)),
        gpu_other_avg_pct: r(avg(&column(rows, 8)), 2),
        gpu_other_peak_pct: max(&column(rows, 8)),
        gpu_game_avg_pct: r(avg(&column(rows, 9)), 2),
        gpu_contention_avg_pct: r(avg(&consistent), 2),
        gpu_contention_peak_pct: max(&consistent),
        gpu_samples: rows.iter().filter(|x| gpu_consistent(x).is_some()).count(),
        gpu_overlap_samples: rows.iter().filter(|x| gpu_consistent(x) == Some(false)).count(),
    }
}

fn gib(mib: f64) -> String {
    format!("{:.1} GiB", mib / 1024.0)
}

/// The verdict and its reasons (numbers only), from a summary. Without
/// samples there is no verdict.
pub fn cleanliness(s: &Summary, vram_total_mib: Option<f64>) -> Option<(&'static str, Vec<String>)> {
    let cpu = s.cpu_other_without_windows_avg_pct?;
    let mut reasons = Vec::new();
    if cpu >= CPU_OTHER_AVG_MAX_PCT {
        reasons.push(format!("background_cpu_avg={cpu:.1}%"));
    }
    if let Some(gpu) = s.gpu_contention_avg_pct
        && gpu >= GPU_CONTENTION_AVG_MAX_PCT
    {
        reasons.push(format!("background_gpu_on_title_engine_avg={gpu:.1}%"));
    }
    if let Some(vram) = s.vram_other_avg_mib {
        let limit = VRAM_OTHER_AVG_MAX_MIB.max(vram_total_mib.unwrap_or(0.0) * VRAM_OTHER_AVG_MAX_SHARE);
        if vram >= limit {
            reasons.push(match vram_total_mib {
                Some(total) => format!("background_vram={} / {}", gib(vram), gib(total)),
                None => format!("background_vram={}", gib(vram)),
            });
        }
    }
    if let Some(avail) = s.ram_available_min_mib
        && avail < RAM_AVAILABLE_MIN_MIB
    {
        reasons.push(format!("ram_available_min={avail:.0} MiB"));
    }
    Some((if reasons.is_empty() { CLEAN } else { ELEVATED }, reasons))
}

/// `consistent (30 samples)`, `overlapping in 27 of 30 samples (...)` or
/// `n/a`.
pub fn gpu_attribution(s: &Summary) -> String {
    match (s.gpu_samples, s.gpu_overlap_samples) {
        (0, _) => "n/a".into(),
        (n, 0) => format!("consistent ({n} samples)"),
        (n, k) => format!(
            "overlapping in {k} of {n} samples (title + others above {GPU_OVERLAP_MAX_PCT:.0} % of one engine: those samples decide nothing)"
        ),
    }
}

impl BackgroundLoad {
    pub fn rows(&self) -> Vec<Row> {
        self.samples.iter().map(Sample::row).collect()
    }

    pub fn summary(&self) -> Summary {
        summarize(&self.rows())
    }

    /// The verdict of the measured window.
    pub fn cleanliness(&self) -> Option<(&'static str, Vec<String>)> {
        cleanliness(&self.summary(), self.vram_total_mib)
    }

    /// The verdict of the baseline alone (shown before a run starts).
    pub fn baseline_cleanliness(&self) -> Option<(&'static str, Vec<String>)> {
        let b = self.baseline?;
        cleanliness(&summarize(&[b.row()]), self.vram_total_mib)
    }

    /// How far the GPU numbers can be trusted, for the text outputs.
    pub fn gpu_attribution_text(&self) -> String {
        gpu_attribution(&self.summary())
    }

    /// `CLEAN`, `ELEVATED_BACKGROUND_LOAD (...)` or `n/a`.
    pub fn verdict_text(&self) -> String {
        match self.cleanliness() {
            Some((v, r)) if r.is_empty() => v.to_owned(),
            Some((v, r)) => format!("{v} ({})", r.join(", ")),
            None => "n/a".into(),
        }
    }

    pub fn to_json(&self) -> Value {
        let rows = self.rows();
        let s = summarize(&rows);
        let verdict = cleanliness(&s, self.vram_total_mib);
        let cost_avg = avg(&self.cost_ms).map(|v| round(v, 3));
        let cost_max = max(&self.cost_ms).map(|v| round(v, 3));
        json!({
            "privacy": "numbers only: no process name, window title, path or user name is read or stored",
            "excluded": "the title's process (with VIrage inside it)",
            "interval_s": INTERVAL_S,
            "baseline": self.baseline.map(|b| {
                let r = b.row();
                json!({
                    "background_process_count": b.process_count,
                    "ram_other_processes_mib": r[2],
                    "ram_available_mib": r[4],
                    "cpu_other_processes_pct": r[5],
                    "vram_other_processes_mib": r[7],
                    "gpu_other_processes_pct": r[8],
                    "gpu_game_pct": r[9],
                    "gpu_contention_pct": r[10],
                    "windows_system_cpu_pct": r[11],
                    "windows_memory_compression_cpu_pct": r[12],
                    "windows_dwm_cpu_pct": r[13],
                })
            }),
            "background_process_count": s.process_count_peak.map(|v| v as u64),
            "background_process_count_avg": s.process_count_avg,
            "ram_total_mib": round(self.ram_total_mib, 0),
            "ram_other_processes_avg_mib": s.ram_other_avg_mib,
            "ram_other_processes_peak_mib": s.ram_other_peak_mib,
            "ram_game_peak_mib": s.ram_game_peak_mib,
            "ram_available_min_mib": s.ram_available_min_mib,
            "cpu_other_processes_avg_pct": s.cpu_other_avg_pct,
            "cpu_other_processes_peak_pct": s.cpu_other_peak_pct,
            "windows_system_cpu_avg_pct": s.windows_system_cpu_avg_pct,
            "windows_system_cpu_peak_pct": s.windows_system_cpu_peak_pct,
            "windows_memory_compression_cpu_avg_pct": s.windows_memory_compression_cpu_avg_pct,
            "windows_memory_compression_cpu_peak_pct": s.windows_memory_compression_cpu_peak_pct,
            "windows_dwm_cpu_avg_pct": s.windows_dwm_cpu_avg_pct,
            "windows_dwm_cpu_peak_pct": s.windows_dwm_cpu_peak_pct,
            "cpu_other_without_windows_avg_pct": s.cpu_other_without_windows_avg_pct,
            "cpu_game_avg_pct": s.cpu_game_avg_pct,
            "vram_total_mib": self.vram_total_mib.map(|v| round(v, 0)),
            "vram_status": self.vram_status,
            "vram_other_processes_avg_mib": s.vram_other_avg_mib,
            "vram_other_processes_peak_mib": s.vram_other_peak_mib,
            "gpu_status": self.gpu_status,
            "gpu_other_processes_avg_pct": s.gpu_other_avg_pct,
            "gpu_other_processes_peak_pct": s.gpu_other_peak_pct,
            "gpu_game_avg_pct": s.gpu_game_avg_pct,
            "gpu_contention_avg_pct": s.gpu_contention_avg_pct,
            "gpu_contention_peak_pct": s.gpu_contention_peak_pct,
            "gpu_samples": s.gpu_samples,
            "gpu_overlap_samples": s.gpu_overlap_samples,
            "sampling_cost_ms_avg": cost_avg,
            "sampling_cost_ms_max": cost_max,
            "system_cleanliness": verdict.as_ref().map(|(v, _)| *v),
            "cleanliness_reasons": verdict.map(|(_, r)| r).unwrap_or_default(),
            "thresholds": {
                "cpu_other_avg_pct": CPU_OTHER_AVG_MAX_PCT,
                "gpu_contention_avg_pct": GPU_CONTENTION_AVG_MAX_PCT,
                "gpu_overlap_max_pct": GPU_OVERLAP_MAX_PCT,
                "vram_other_avg_mib": VRAM_OTHER_AVG_MAX_MIB,
                "vram_other_avg_share": VRAM_OTHER_AVG_MAX_SHARE,
                "ram_available_min_mib": RAM_AVAILABLE_MIN_MIB,
            },
            "samples": rows.len(),
            "columns": COLUMNS,
            "series": rows,
        })
    }
}

/// `CLEAN`, `ELEVATED_BACKGROUND_LOAD (reason, ...)` or `n/a`, from a run
/// document's `background` member (`null` = not sampled).
pub fn verdict_from_json(v: &Value) -> String {
    let Some(verdict) = v.get("system_cleanliness").and_then(Value::as_str) else {
        return "n/a".into();
    };
    let reasons: Vec<&str> = v
        .get("cleanliness_reasons")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if reasons.is_empty() {
        verdict.to_owned()
    } else {
        format!("{verdict} ({})", reasons.join(", "))
    }
}

/// Reads `background.series` back (the verifier): rows as wide as `columns`,
/// one of [`COLUMN_COUNTS`].
pub fn rows_from_json(v: &Value) -> Option<Vec<Row>> {
    let width = v.get("columns")?.as_array()?.len();
    if !COLUMN_COUNTS.contains(&width) {
        return None;
    }
    v.get("series")?
        .as_array()?
        .iter()
        .map(|row| {
            let a = row.as_array().filter(|a| a.len() == width)?;
            let mut out: Row = [None; COLUMNS.len()];
            for (slot, x) in out.iter_mut().zip(a) {
                *slot = match x {
                    Value::Null => None,
                    x => Some(x.as_f64()?),
                };
            }
            Some(out)
        })
        .collect()
}

/// Every derived member of `background`, recomputed from its own series;
/// the members that differ (empty = consistent).
pub fn check_json(v: &Value) -> Vec<String> {
    let Some(rows) = rows_from_json(v) else {
        return vec!["background.series malformed".into()];
    };
    let s = summarize(&rows);
    let vram_total = v.get("vram_total_mib").and_then(Value::as_f64);
    let verdict = cleanliness(&s, vram_total);
    let n = |o: Option<f64>| o.map_or(Value::Null, |x| json!(x));
    let width = v.get("columns").and_then(Value::as_array).map_or(0, Vec::len);
    // The oldest documents have no member for Windows' own load.
    let split = width > COLUMNS_WITHOUT_WINDOWS;
    let expect: [(&str, Value); 27] = [
        ("background_process_count", s.process_count_peak.map_or(Value::Null, |x| json!(x as u64))),
        ("background_process_count_avg", n(s.process_count_avg)),
        ("ram_other_processes_avg_mib", n(s.ram_other_avg_mib)),
        ("ram_other_processes_peak_mib", n(s.ram_other_peak_mib)),
        ("ram_game_peak_mib", n(s.ram_game_peak_mib)),
        ("ram_available_min_mib", n(s.ram_available_min_mib)),
        ("cpu_other_processes_avg_pct", n(s.cpu_other_avg_pct)),
        ("cpu_other_processes_peak_pct", n(s.cpu_other_peak_pct)),
        ("windows_system_cpu_avg_pct", n(s.windows_system_cpu_avg_pct)),
        ("windows_system_cpu_peak_pct", n(s.windows_system_cpu_peak_pct)),
        ("windows_memory_compression_cpu_avg_pct", n(s.windows_memory_compression_cpu_avg_pct)),
        ("windows_memory_compression_cpu_peak_pct", n(s.windows_memory_compression_cpu_peak_pct)),
        ("windows_dwm_cpu_avg_pct", n(s.windows_dwm_cpu_avg_pct)),
        ("windows_dwm_cpu_peak_pct", n(s.windows_dwm_cpu_peak_pct)),
        ("cpu_other_without_windows_avg_pct", n(s.cpu_other_without_windows_avg_pct.filter(|_| split))),
        ("cpu_game_avg_pct", n(s.cpu_game_avg_pct)),
        ("vram_other_processes_avg_mib", n(s.vram_other_avg_mib)),
        ("vram_other_processes_peak_mib", n(s.vram_other_peak_mib)),
        ("gpu_other_processes_avg_pct", n(s.gpu_other_avg_pct)),
        ("gpu_other_processes_peak_pct", n(s.gpu_other_peak_pct)),
        ("gpu_game_avg_pct", n(s.gpu_game_avg_pct)),
        ("gpu_contention_avg_pct", n(s.gpu_contention_avg_pct)),
        ("gpu_contention_peak_pct", n(s.gpu_contention_peak_pct)),
        ("gpu_samples", json!(s.gpu_samples)),
        ("gpu_overlap_samples", json!(s.gpu_overlap_samples)),
        ("system_cleanliness", verdict.as_ref().map_or(Value::Null, |(c, _)| json!(c))),
        ("cleanliness_reasons", json!(verdict.map(|(_, r)| r).unwrap_or_default())),
    ];
    let mut bad: Vec<String> = expect
        .iter()
        .filter(|(k, want)| !crate::verify::json_close(v.get(*k).unwrap_or(&Value::Null), want))
        .map(|(k, want)| format!("background.{k}: json {} vs series {want}", v.get(*k).unwrap_or(&Value::Null)))
        .collect();
    if v.get("samples").and_then(Value::as_u64) != Some(rows.len() as u64) {
        bad.push("background.samples does not match the series".into());
    }
    if v.get("columns") != COLUMNS.get(..width).map(|c| json!(c)).as_ref() {
        bad.push("background.columns are not this version's columns".into());
    }
    let thresholds = json!({
        "cpu_other_avg_pct": CPU_OTHER_AVG_MAX_PCT,
        "gpu_contention_avg_pct": GPU_CONTENTION_AVG_MAX_PCT,
        "gpu_overlap_max_pct": GPU_OVERLAP_MAX_PCT,
        "vram_other_avg_mib": VRAM_OTHER_AVG_MAX_MIB,
        "vram_other_avg_share": VRAM_OTHER_AVG_MAX_SHARE,
        "ram_available_min_mib": RAM_AVAILABLE_MIN_MIB,
    });
    if !v.get("thresholds").is_some_and(|t| crate::verify::json_close(t, &thresholds)) {
        bad.push("background.thresholds are not this version's thresholds".into());
    }
    bad
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn sample_load(cpu_other: f64, vram_other: Option<f64>) -> BackgroundLoad {
        BackgroundLoad {
            ram_total_mib: 32_768.0,
            vram_total_mib: Some(16_376.0),
            vram_status: if vram_other.is_some() { "ok".into() } else { "unavailable: PDH counter missing".into() },
            gpu_status: "ok".into(),
            baseline: Some(Sample {
                t_s: -1.0,
                process_count: 210,
                ram_other_mib: 9000.0,
                ram_game_mib: 2000.0,
                ram_available_mib: 20_000.0,
                cpu_other_pct: cpu_other,
                cpu_game_pct: 10.0,
                vram_other_mib: vram_other,
                gpu_other_pct: Some(0.5),
                gpu_game_pct: Some(90.0),
                gpu_contention_pct: Some(0.5),
                windows_system_cpu_pct: Some(0.0),
                windows_memory_compression_cpu_pct: None,
                windows_dwm_cpu_pct: Some(0.0),
            }),
            samples: (0..60)
                .map(|i| Sample {
                    t_s: f64::from(i),
                    process_count: 210 + (i % 3) as u32,
                    ram_other_mib: 9000.0 + f64::from(i),
                    ram_game_mib: 7000.0 + f64::from(i) * 2.0,
                    ram_available_mib: 15_000.0 - f64::from(i),
                    cpu_other_pct: cpu_other + f64::from(i % 5) * 0.1,
                    cpu_game_pct: 35.0,
                    vram_other_mib: vram_other,
                    gpu_other_pct: Some(0.5),
                    gpu_game_pct: Some(92.0),
                    gpu_contention_pct: Some(0.5),
                    windows_system_cpu_pct: Some(0.0),
                    windows_memory_compression_cpu_pct: None,
                    windows_dwm_cpu_pct: Some(0.0),
                })
                .collect(),
            cost_ms: vec![2.0, 3.0],
        }
    }

    #[test]
    fn clean_machine_and_each_elevated_reason() {
        let clean = sample_load(2.1, Some(400.0));
        let (v, r) = clean.cleanliness().unwrap();
        assert_eq!((v, r.len()), (CLEAN, 0));
        assert_eq!(clean.verdict_text(), "CLEAN");

        let busy = sample_load(18.3, Some(400.0));
        let (v, r) = busy.cleanliness().unwrap();
        assert_eq!(v, ELEVATED);
        assert_eq!(r, vec!["background_cpu_avg=18.5%".to_owned()]);

        // 15 % of 16 GiB is 2.4 GiB: 2.1 GiB stays clean, 3 GiB does not.
        assert_eq!(sample_load(1.0, Some(2150.0)).cleanliness().unwrap().0, CLEAN);
        let vram = sample_load(1.0, Some(3072.0)).cleanliness().unwrap();
        assert_eq!(vram, (ELEVATED, vec!["background_vram=3.0 GiB / 16.0 GiB".to_owned()]));

        let mut low_ram = sample_load(1.0, None);
        low_ram.samples[30].ram_available_mib = 700.0;
        let (v, r) = low_ram.cleanliness().unwrap();
        assert_eq!((v, r), (ELEVATED, vec!["ram_available_min=700 MiB".to_owned()]));
        assert_eq!(BackgroundLoad::default().cleanliness(), None);
        assert_eq!(BackgroundLoad::default().verdict_text(), "n/a");
    }

    /// No other program runs, and Windows works for the title (#47).
    #[test]
    fn windows_own_work_for_the_title_is_recorded_and_not_judged() {
        let mut load = sample_load(10.0, Some(400.0));
        for (i, s) in load.samples.iter_mut().chain(&mut load.baseline).enumerate() {
            s.windows_system_cpu_pct = Some(if i % 2 == 0 { 6.0 } else { 4.0 });
            s.windows_memory_compression_cpu_pct = Some(1.0);
            s.windows_dwm_cpu_pct = Some(2.0);
        }
        let s = load.summary();
        assert_eq!((s.cpu_other_avg_pct, s.cpu_other_without_windows_avg_pct), (Some(10.2), Some(2.2)));
        assert_eq!((s.windows_system_cpu_avg_pct, s.windows_system_cpu_peak_pct), (Some(5.0), Some(6.0)));
        assert_eq!(load.verdict_text(), "CLEAN");
        assert_eq!(load.baseline_cleanliness().unwrap().0, CLEAN);
        let v = load.to_json();
        assert_eq!(v["windows_memory_compression_cpu_avg_pct"], json!(1.0));
        assert_eq!((&v["windows_dwm_cpu_avg_pct"], &v["windows_dwm_cpu_peak_pct"]), (&json!(2.0), &json!(2.0)));
        assert_eq!(v["cpu_other_processes_avg_pct"], json!(10.2), "keeps its meaning");
        assert!(check_json(&v).is_empty(), "{:?}", check_json(&v));
        // The verdict comes from the series: an edited share is found.
        let mut bad = v.clone();
        bad["windows_system_cpu_avg_pct"] = json!(1.0);
        bad["windows_dwm_cpu_avg_pct"] = json!(4.0);
        bad["cpu_other_without_windows_avg_pct"] = json!(0.1);
        assert_eq!(check_json(&bad).len(), 3, "{:?}", check_json(&bad));

        // Written before `dwm` was recorded: it counts, and only it.
        let mut before_dwm = v.clone();
        with_columns(&mut before_dwm, COLUMNS_WITHOUT_DWM);
        assert_eq!(before_dwm["series"][0].as_array().unwrap().len(), 13);
        assert_eq!(check_json(&before_dwm), vec!["background.cpu_other_without_windows_avg_pct: json 2.2 vs series 4.2"]);
        before_dwm["cpu_other_without_windows_avg_pct"] = json!(4.2);
        assert!(check_json(&before_dwm).is_empty(), "{:?}", check_json(&before_dwm));
        before_dwm["windows_dwm_cpu_avg_pct"] = json!(2.0);
        assert_eq!(check_json(&before_dwm).len(), 1, "no column for it");

        // Another program on top is still a reason, without Windows' share.
        for s in &mut load.samples {
            s.cpu_other_pct += 10.0;
        }
        assert_eq!(load.cleanliness().unwrap(), (ELEVATED, vec!["background_cpu_avg=12.2%".to_owned()]));
        // No counter: everything counts.
        for s in &mut load.samples {
            (s.windows_system_cpu_pct, s.windows_memory_compression_cpu_pct, s.windows_dwm_cpu_pct) = (None, None, None);
        }
        assert_eq!(load.cleanliness().unwrap().1, vec!["background_cpu_avg=20.2%".to_owned()]);
        assert_eq!(cpu_without_windows(1.0, &[Some(1.5), None]), 0.0, "never negative");
    }

    /// `v` with the members of an older document: `width` is one of
    /// [`COLUMN_COUNTS`].
    pub(crate) fn with_columns(v: &mut Value, width: usize) {
        for row in v["series"].as_array_mut().unwrap() {
            row.as_array_mut().unwrap().truncate(width);
        }
        v["columns"].as_array_mut().unwrap().truncate(width);
        let new = |k: &String| match width {
            COLUMNS_WITHOUT_WINDOWS => k.starts_with("windows_") || k == "cpu_other_without_windows_avg_pct",
            COLUMNS_WITHOUT_DWM => k.starts_with("windows_dwm_"),
            _ => false,
        };
        v["baseline"].as_object_mut().unwrap().retain(|k, _| !new(k));
        v.as_object_mut().unwrap().retain(|k, _| !new(k));
    }

    #[test]
    fn older_documents_keep_their_verdict() {
        let mut v = sample_load(10.0, Some(400.0)).to_json();
        with_columns(&mut v, COLUMNS_WITHOUT_WINDOWS);
        assert_eq!((v["columns"].as_array().unwrap().len(), v["series"][0].as_array().unwrap().len()), (11, 11));
        assert_eq!(v["cleanliness_reasons"], json!(["background_cpu_avg=10.2%"]));
        assert!(check_json(&v).is_empty(), "{:?}", check_json(&v));
        // Such a document cannot claim the new rule, nor mix the two widths.
        let mut claims = v.clone();
        claims["cpu_other_without_windows_avg_pct"] = json!(1.0);
        claims["system_cleanliness"] = json!(CLEAN);
        assert_eq!(check_json(&claims).len(), 2, "{:?}", check_json(&claims));
        let mut mixed = v.clone();
        mixed["columns"] = json!(COLUMNS);
        assert_eq!(check_json(&mixed), vec!["background.series malformed".to_owned()]);
        for width in 0..=COLUMNS.len() + 1 {
            let mut cut = sample_load(1.0, Some(400.0)).to_json();
            cut["columns"] = json!([&COLUMNS[..], &["x"]].concat()[..width]);
            for row in cut["series"].as_array_mut().unwrap() {
                row.as_array_mut().unwrap().resize(width, Value::Null);
            }
            assert_eq!(rows_from_json(&cut).is_some(), COLUMN_COUNTS.contains(&width), "{width} columns");
        }
    }

    #[test]
    fn summary_and_json_are_consistent_and_checkable() {
        let load = sample_load(2.0, Some(512.0));
        let s = load.summary();
        assert_eq!(s.process_count_peak, Some(212.0));
        assert_eq!(s.ram_other_peak_mib, Some(9059.0));
        assert_eq!(s.ram_game_peak_mib, Some(7118.0));
        assert_eq!(s.ram_available_min_mib, Some(14_941.0));
        assert_eq!(s.cpu_other_avg_pct, Some(2.2));
        assert_eq!(s.cpu_other_peak_pct, Some(2.4));
        let v = load.to_json();
        assert_eq!(v["background_process_count"], json!(212));
        assert_eq!(v["system_cleanliness"], json!(CLEAN));
        assert_eq!(v["baseline"]["background_process_count"], json!(210));
        assert_eq!(v["sampling_cost_ms_avg"], json!(2.5));
        assert!(check_json(&v).is_empty(), "{:?}", check_json(&v));

        // An edited peak or verdict is found.
        let mut bad = v.clone();
        bad["cpu_other_processes_peak_pct"] = json!(1.0);
        bad["system_cleanliness"] = json!(ELEVATED);
        let problems = check_json(&bad);
        assert_eq!(problems.len(), 2, "{problems:?}");
    }

    #[test]
    fn unavailable_gpu_counters_are_null_not_zero() {
        let mut load = sample_load(1.0, None);
        for s in &mut load.samples {
            (s.gpu_other_pct, s.gpu_game_pct, s.gpu_contention_pct) = (None, None, None);
        }
        load.gpu_status = "unavailable: PDH counter missing".into();
        let v = load.to_json();
        assert_eq!(v["vram_other_processes_avg_mib"], Value::Null);
        assert_eq!(v["gpu_other_processes_avg_pct"], Value::Null);
        assert_eq!((v["gpu_contention_avg_pct"].clone(), v["gpu_samples"].clone()), (Value::Null, json!(0)));
        assert_eq!(v["system_cleanliness"], json!(CLEAN));
        assert!(check_json(&v).is_empty());
    }

    /// The live case of 2026-12-13: other processes' counters read up to
    /// 99 % of an engine the title was rendering on at full rate. Only the
    /// others' share of the title's engine counts, and only in samples whose
    /// shares add up to a possible total.
    #[test]
    fn gpu_contention_counts_only_consistent_samples_of_the_title_engine() {
        let mut load = sample_load(1.0, Some(400.0));
        // Others busy on an engine the title does not use: no contention.
        for s in &mut load.samples {
            (s.gpu_other_pct, s.gpu_game_pct, s.gpu_contention_pct) = (Some(60.0), Some(95.0), Some(1.0));
        }
        assert_eq!(load.cleanliness().unwrap(), (CLEAN, Vec::new()));
        assert_eq!(load.gpu_attribution_text(), "consistent (60 samples)");
        // Real contention on the title's engine, shares adding up.
        for s in &mut load.samples {
            (s.gpu_game_pct, s.gpu_contention_pct) = (Some(80.0), Some(12.0));
        }
        assert_eq!(
            load.cleanliness().unwrap(),
            (ELEVATED, vec!["background_gpu_on_title_engine_avg=12.0%".to_owned()])
        );
        // Overlapping counters (title 95 % + others 90 %): those samples
        // decide nothing, the consistent rest does.
        for (i, s) in load.samples.iter_mut().enumerate() {
            (s.gpu_game_pct, s.gpu_contention_pct) = if i < 40 { (Some(95.0), Some(90.0)) } else { (Some(93.0), Some(2.0)) };
        }
        let sum = load.summary();
        assert_eq!((sum.gpu_samples, sum.gpu_overlap_samples), (60, 40));
        assert_eq!(sum.gpu_contention_avg_pct, Some(2.0));
        assert_eq!(load.cleanliness().unwrap(), (CLEAN, Vec::new()));
        assert!(load.gpu_attribution_text().starts_with("overlapping in 40 of 60 samples"));
        let v = load.to_json();
        assert_eq!((v["gpu_overlap_samples"].clone(), v["gpu_contention_peak_pct"].clone()), (json!(40), json!(2.0)));
        assert!(check_json(&v).is_empty(), "{:?}", check_json(&v));
        // Every sample overlapping: no GPU criterion at all.
        for s in &mut load.samples {
            (s.gpu_game_pct, s.gpu_contention_pct) = (Some(95.0), Some(90.0));
        }
        assert_eq!(load.summary().gpu_contention_avg_pct, None);
        assert_eq!(load.cleanliness().unwrap(), (CLEAN, Vec::new()));
        // Edited columns or thresholds are found.
        let mut bad = load.to_json();
        bad["thresholds"]["gpu_overlap_max_pct"] = json!(500.0);
        bad["columns"][9] = json!("x");
        assert_eq!(check_json(&bad).len(), 2, "{:?}", check_json(&bad));
    }

    /// The privacy guarantee of the report side: every value of the
    /// background member is a number, a null, a fixed text of this module,
    /// or a reason built from numbers.
    #[test]
    fn background_json_holds_numbers_and_fixed_texts_only() {
        let v = sample_load(30.0, Some(9000.0)).to_json();
        let fixed = [
            v["privacy"].as_str().unwrap(),
            v["excluded"].as_str().unwrap(),
            "ok",
            "unavailable: PDH counter missing",
            CLEAN,
            ELEVATED,
        ];
        fn walk(v: &Value, fixed: &[&str], path: &str) {
            match v {
                Value::String(s) => {
                    let numeric_reason = s.contains('=')
                        && s.split('=').next().is_some_and(|k| k.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
                    assert!(fixed.contains(&s.as_str()) || numeric_reason || COLUMNS.contains(&s.as_str()), "{path}: {s}");
                }
                Value::Array(a) => a.iter().enumerate().for_each(|(i, x)| walk(x, fixed, &format!("{path}[{i}]"))),
                Value::Object(o) => o.iter().for_each(|(k, x)| walk(x, fixed, &format!("{path}.{k}"))),
                _ => {}
            }
        }
        walk(&v, &fixed, "background");
    }
}
