// SPDX-License-Identifier: GPL-3.0-or-later
//! Load of every other process on the machine during a run, as plain
//! numbers: no process name, window title, path or user name is ever read,
//! kept or written (the `.asi` reads process IDs only to leave out the
//! title's process and the BenchFlight Runner, and counts the rest).
//!
//! Sampled once a second during the measured window, plus a pre-run
//! baseline. This module holds the samples, the derived averages and peaks
//! and the `system_cleanliness` verdict, computed the same way for the
//! `.asi` and the verifier.

use serde_json::{Value, json};

use crate::report::round;

/// Sampling period during the measurement.
pub const INTERVAL_S: f64 = 1.0;
/// `CLEAN` needs the other processes' CPU average below this.
pub const CPU_OTHER_AVG_MAX_PCT: f64 = 5.0;
/// ... their GPU engine average below this.
pub const GPU_OTHER_AVG_MAX_PCT: f64 = 5.0;
/// ... their dedicated VRAM average below the larger of this ...
pub const VRAM_OTHER_AVG_MAX_MIB: f64 = 1024.0;
/// ... and this share of the card's dedicated VRAM.
pub const VRAM_OTHER_AVG_MAX_SHARE: f64 = 0.15;
/// ... and the available RAM never below this.
pub const RAM_AVAILABLE_MIN_MIB: f64 = 1024.0;

/// `system_cleanliness` values.
pub const CLEAN: &str = "CLEAN";
pub const ELEVATED: &str = "ELEVATED_BACKGROUND_LOAD";

/// One sample: totals of every process except the title's and the
/// Runner's. `None` where the source is unavailable.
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
    pub gpu_other_pct: Option<f64>,
}

/// Columns of `background.series`.
pub const COLUMNS: [&str; 9] = [
    "t_s",
    "process_count",
    "ram_other_mib",
    "ram_game_mib",
    "ram_available_mib",
    "cpu_other_pct",
    "cpu_game_pct",
    "vram_other_mib",
    "gpu_other_pct",
];

/// One rounded series row, as in the JSON.
pub type Row = [Option<f64>; 9];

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
    pub cpu_game_avg_pct: Option<f64>,
    pub vram_other_avg_mib: Option<f64>,
    pub vram_other_peak_mib: Option<f64>,
    pub gpu_other_avg_pct: Option<f64>,
    pub gpu_other_peak_pct: Option<f64>,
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
    Summary {
        process_count_avg: r(avg(&column(rows, 1)), 1),
        process_count_peak: max(&column(rows, 1)),
        ram_other_avg_mib: r(avg(&column(rows, 2)), 1),
        ram_other_peak_mib: max(&column(rows, 2)),
        ram_game_peak_mib: max(&column(rows, 3)),
        ram_available_min_mib: min(&column(rows, 4)),
        cpu_other_avg_pct: r(avg(&column(rows, 5)), 2),
        cpu_other_peak_pct: max(&column(rows, 5)),
        cpu_game_avg_pct: r(avg(&column(rows, 6)), 2),
        vram_other_avg_mib: r(avg(&column(rows, 7)), 1),
        vram_other_peak_mib: max(&column(rows, 7)),
        gpu_other_avg_pct: r(avg(&column(rows, 8)), 2),
        gpu_other_peak_pct: max(&column(rows, 8)),
    }
}

fn gib(mib: f64) -> String {
    format!("{:.1} GiB", mib / 1024.0)
}

/// The verdict and its reasons (numbers only), from a summary. Without
/// samples there is no verdict.
pub fn cleanliness(s: &Summary, vram_total_mib: Option<f64>) -> Option<(&'static str, Vec<String>)> {
    let cpu = s.cpu_other_avg_pct?;
    let mut reasons = Vec::new();
    if cpu >= CPU_OTHER_AVG_MAX_PCT {
        reasons.push(format!("background_cpu_avg={cpu:.1}%"));
    }
    if let Some(gpu) = s.gpu_other_avg_pct
        && gpu >= GPU_OTHER_AVG_MAX_PCT
    {
        reasons.push(format!("background_gpu_avg={gpu:.1}%"));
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
            "excluded": "the title's process (with BenchFlight inside it) and the BenchFlight Runner",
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
            "cpu_game_avg_pct": s.cpu_game_avg_pct,
            "vram_total_mib": self.vram_total_mib.map(|v| round(v, 0)),
            "vram_status": self.vram_status,
            "vram_other_processes_avg_mib": s.vram_other_avg_mib,
            "vram_other_processes_peak_mib": s.vram_other_peak_mib,
            "gpu_status": self.gpu_status,
            "gpu_other_processes_avg_pct": s.gpu_other_avg_pct,
            "gpu_other_processes_peak_pct": s.gpu_other_peak_pct,
            "sampling_cost_ms_avg": cost_avg,
            "sampling_cost_ms_max": cost_max,
            "system_cleanliness": verdict.as_ref().map(|(v, _)| *v),
            "cleanliness_reasons": verdict.map(|(_, r)| r).unwrap_or_default(),
            "thresholds": {
                "cpu_other_avg_pct": CPU_OTHER_AVG_MAX_PCT,
                "gpu_other_avg_pct": GPU_OTHER_AVG_MAX_PCT,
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

/// Reads `background.series` back (the verifier).
pub fn rows_from_json(v: &Value) -> Option<Vec<Row>> {
    v.get("series")?
        .as_array()?
        .iter()
        .map(|row| {
            let a = row.as_array().filter(|a| a.len() == COLUMNS.len())?;
            let mut out: Row = [None; 9];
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
    let expect: [(&str, Value); 15] = [
        ("background_process_count", s.process_count_peak.map_or(Value::Null, |x| json!(x as u64))),
        ("background_process_count_avg", n(s.process_count_avg)),
        ("ram_other_processes_avg_mib", n(s.ram_other_avg_mib)),
        ("ram_other_processes_peak_mib", n(s.ram_other_peak_mib)),
        ("ram_game_peak_mib", n(s.ram_game_peak_mib)),
        ("ram_available_min_mib", n(s.ram_available_min_mib)),
        ("cpu_other_processes_avg_pct", n(s.cpu_other_avg_pct)),
        ("cpu_other_processes_peak_pct", n(s.cpu_other_peak_pct)),
        ("cpu_game_avg_pct", n(s.cpu_game_avg_pct)),
        ("vram_other_processes_avg_mib", n(s.vram_other_avg_mib)),
        ("vram_other_processes_peak_mib", n(s.vram_other_peak_mib)),
        ("gpu_other_processes_avg_pct", n(s.gpu_other_avg_pct)),
        ("gpu_other_processes_peak_pct", n(s.gpu_other_peak_pct)),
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
            s.gpu_other_pct = None;
        }
        load.gpu_status = "unavailable: PDH counter missing".into();
        let v = load.to_json();
        assert_eq!(v["vram_other_processes_avg_mib"], Value::Null);
        assert_eq!(v["gpu_other_processes_avg_pct"], Value::Null);
        assert_eq!(v["system_cleanliness"], json!(CLEAN));
        assert!(check_json(&v).is_empty());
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
