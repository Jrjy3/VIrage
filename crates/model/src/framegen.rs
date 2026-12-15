// SPDX-License-Identifier: GPL-3.0-or-later
//! Frame-generation check: the presents of the title's process over the
//! measured window against the title's own frames (the CSV rows).
//!
//! BenchFlight's frame rate is never inflated by generated pictures (it
//! counts the title's frames), but a generator costs GPU time, so a run with
//! one is not comparable with a run without. The `.asi` counts the presents
//! from the DXGI runtime's ETW events (no hook); this module turns the two
//! numbers into the verdict, the same way for the `.asi` and the verifier.

use serde_json::{Value, json};

/// Method name in the report.
pub const METHOD: &str = "etw_dxgi_present_events";
/// A presented/title ratio at or above this means generated pictures:
/// without a generator every title frame is presented at most once, with
/// the smallest one (one picture per frame) twice.
pub const FG_RATIO_THRESHOLD: f64 = 1.5;

/// The verdict for one window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameGenEstimate {
    pub presented: u64,
    pub title_frames: u64,
    pub ratio: f64,
    /// Presented pictures per title frame, rounded (1 = none generated).
    pub multiplier: u32,
    pub detected: bool,
}

/// The verdict, `None` without title frames.
pub fn estimate(presented: u64, title_frames: u64) -> Option<FrameGenEstimate> {
    if title_frames == 0 {
        return None;
    }
    let ratio = presented as f64 / title_frames as f64;
    let detected = ratio >= FG_RATIO_THRESHOLD;
    let multiplier = if detected { ratio.round().max(2.0) as u32 } else { 1 };
    Some(FrameGenEstimate { presented, title_frames, ratio, multiplier, detected })
}

/// The `frame_generation` member of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameGenCheck {
    /// `ok`, or `unavailable: <why>` (no ETW rights, no DXGI presents seen,
    /// not measured).
    pub status: String,
    /// Presents of the busiest swap chain in the measured window.
    pub presented: Option<u64>,
    /// Swap chains of the process that presented in the window.
    pub swap_chains: Option<u32>,
    /// The title's frames in the window (= CSV rows).
    pub title_frames: Option<u64>,
}

impl Default for FrameGenCheck {
    /// A run that was never measured.
    fn default() -> Self {
        Self::unavailable("not measured")
    }
}

impl FrameGenCheck {
    pub fn unavailable(why: impl Into<String>) -> Self {
        let why = why.into();
        Self {
            status: if why.starts_with("unavailable") { why } else { format!("unavailable: {why}") },
            presented: None,
            swap_chains: None,
            title_frames: None,
        }
    }

    /// A measured window. No presents at all (the port presents without
    /// DXGI, or the events did not arrive) is no verdict.
    pub fn measured(presented: u64, swap_chains: u32, title_frames: u64) -> Self {
        if presented == 0 || title_frames == 0 {
            return Self {
                status: "unavailable: no DXGI present events of this process in the measured window".into(),
                presented: Some(presented),
                swap_chains: Some(swap_chains),
                title_frames: Some(title_frames),
            };
        }
        Self {
            status: "ok".into(),
            presented: Some(presented),
            swap_chains: Some(swap_chains),
            title_frames: Some(title_frames),
        }
    }

    pub fn ok(&self) -> bool {
        self.status == "ok"
    }

    pub fn estimate(&self) -> Option<FrameGenEstimate> {
        if !self.ok() {
            return None;
        }
        estimate(self.presented?, self.title_frames?)
    }

    /// `Some(true)` generated pictures, `Some(false)` none, `None` unknown.
    pub fn detected(&self) -> Option<bool> {
        self.estimate().map(|e| e.detected)
    }

    /// One line for the CSV header and the TXT summary, e.g.
    /// `FG:Off (presented 3598 / 3600 title frames = 0.9994)` or
    /// `FG:? (unavailable: access denied ...)`.
    pub fn describe(&self) -> String {
        match self.estimate() {
            Some(e) => format!(
                "{} (presented {} / {} title frames = {:.4})",
                self.short(),
                e.presented,
                e.title_frames,
                crate::report::round(e.ratio, 4)
            ),
            None => format!("{} ({})", self.short(), self.status),
        }
    }

    /// `FG:Off`, `FG:x2`, `FG:?`.
    pub fn short(&self) -> String {
        match self.estimate() {
            Some(e) if e.detected => format!("FG:x{}", e.multiplier),
            Some(_) => "FG:Off".into(),
            None => "FG:?".into(),
        }
    }

    pub fn to_json(&self) -> Value {
        let e = self.estimate();
        json!({
            "method": METHOD,
            "status": self.status,
            "presented_frames": self.presented,
            "swap_chains": self.swap_chains,
            "title_frames": self.title_frames,
            "ratio": e.map(|e| crate::report::round(e.ratio, 4)),
            "multiplier_est": e.map(|e| e.multiplier),
            "fg_detected": e.map(|e| e.detected),
            "threshold": FG_RATIO_THRESHOLD,
        })
    }

    /// Reads the member back (the verifier).
    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            status: v.get("status")?.as_str()?.to_owned(),
            presented: v.get("presented_frames").and_then(Value::as_u64),
            swap_chains: v.get("swap_chains").and_then(Value::as_u64).map(|n| n as u32),
            title_frames: v.get("title_frames").and_then(Value::as_u64),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_rounds_to_whole_multipliers() {
        assert_eq!(estimate(10, 0), None);
        let none = estimate(3590, 3600).unwrap();
        assert!(!none.detected && none.multiplier == 1);
        let dropped = estimate(3000, 3600).unwrap();
        assert!(!dropped.detected && dropped.multiplier == 1);
        let x2 = estimate(7190, 3600).unwrap();
        assert!(x2.detected && x2.multiplier == 2, "{x2:?}");
        assert_eq!(estimate(10_750, 3600).unwrap().multiplier, 3);
        assert_eq!(estimate(14_380, 3600).unwrap().multiplier, 4);
        // Just over the threshold counts as the smallest generator.
        assert_eq!(estimate(5400, 3600).unwrap().multiplier, 2);
    }

    #[test]
    fn json_round_trip_and_unknown_states() {
        let c = FrameGenCheck::measured(7190, 1, 3600);
        assert!(c.ok());
        assert_eq!(c.short(), "FG:x2");
        let v = c.to_json();
        assert_eq!(v["fg_detected"], json!(true));
        assert_eq!(v["multiplier_est"], json!(2));
        assert_eq!(v["ratio"], json!(1.9972));
        assert_eq!(FrameGenCheck::from_json(&v).unwrap(), c);

        let none = FrameGenCheck::measured(0, 0, 3600);
        assert!(!none.ok());
        assert_eq!(none.detected(), None);
        assert_eq!(none.short(), "FG:?");
        let denied = FrameGenCheck::unavailable("access denied");
        assert_eq!(denied.status, "unavailable: access denied");
        assert_eq!(denied.to_json()["fg_detected"], Value::Null);
        assert_eq!(FrameGenCheck::measured(3601, 1, 3600).short(), "FG:Off");
    }
}
