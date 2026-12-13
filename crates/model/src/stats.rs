// SPDX-License-Identifier: GPL-3.0-or-later
//! Frame-time statistics over the measurement window.
//!
//! Percentiles and jitter match Legend's `larp_gpu::capture::compute_bench_stats`:
//! - percentiles: nearest rank `sorted[round((n - 1) * p)]` of frame times,
//! - `delta_p95_ms`: P95 of `|dt[i] - dt[i-1]|` (frame pacing jitter).
//!
//! Both common "low" definitions are reported, under distinct names, so no
//! number can be mistaken for the other:
//! - `low_X_avg_fps`: average FPS of the slowest `ceil(n * X)` frames (>= 1),
//!   i.e. their count divided by their summed time ("1% low average",
//!   CapFrameX; Legend's `low_1pct_fps`),
//! - `p99_fps` / `p99_9_fps`: `1000 / P99` resp. `1000 / P99.9`, the FPS of
//!   the 99th / 99.9th percentile frame time (percentile definition of the
//!   1 % / 0.1 % low).
//!
//! Adaptive stutter (CapFrameX style): a frame stutters when it takes more
//! than [`STUTTER_FACTOR`] times the lower median of the [`STUTTER_WINDOW`]
//! frames around it. `stutter_pct` is the share of measured *time* spent in
//! such frames. A uniformly slow section raises its own local median and is
//! therefore not stutter; an isolated spike is.

/// A frame stutters above `STUTTER_FACTOR` x its local median.
pub const STUTTER_FACTOR: f64 = 2.0;
/// Frames in the local median window (the frame itself and 15 on each side;
/// shifted inward at the ends of the recording).
pub const STUTTER_WINDOW: usize = 31;
/// Hitch thresholds: frames strictly longer than these are counted.
pub const HITCH_THRESHOLDS_MS: [f64; 3] = [50.0, 100.0, 250.0];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameStats {
    pub frames: usize,
    pub duration_s: f64,
    pub avg_fps: f64,
    pub avg_ms: f64,
    pub best_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub p99_9_ms: f64,
    pub worst_ms: f64,
    /// Mean FPS of the slowest 1 % of frames.
    pub low_1pct_avg_fps: f64,
    /// Mean FPS of the slowest 0.1 % of frames.
    pub low_0_1pct_avg_fps: f64,
    /// `1000 / p99_ms`.
    pub p99_fps: f64,
    /// `1000 / p99_9_ms`.
    pub p99_9_fps: f64,
    pub delta_p95_ms: f64,
    /// Share of the measured time spent in stutter frames, in percent.
    pub stutter_pct: f64,
    pub stutter_frames: usize,
    pub hitches_50ms: usize,
    pub hitches_100ms: usize,
    pub hitches_250ms: usize,
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    let i = (((sorted.len() - 1) as f64) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

/// Lower median of the [`STUTTER_WINDOW`] frames around every frame. With
/// fewer frames than the window, every frame gets the median of all frames.
pub fn local_medians(dt_ms: &[f64]) -> Vec<f64> {
    let n = dt_ms.len();
    let w = STUTTER_WINDOW.min(n);
    let mut buf = Vec::with_capacity(w);
    (0..n)
        .map(|i| {
            let lo = i.saturating_sub(w / 2).min(n - w);
            buf.clear();
            buf.extend_from_slice(&dt_ms[lo..lo + w]);
            *buf.select_nth_unstable_by((w - 1) / 2, f64::total_cmp).1
        })
        .collect()
}

/// Statistics for frame times in milliseconds (in presentation order).
/// `None` for an empty window or one without positive total time.
pub fn compute(dt_ms: &[f64]) -> Option<FrameStats> {
    if dt_ms.is_empty() || dt_ms.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return None;
    }
    let frames = dt_ms.len();
    let total_ms: f64 = dt_ms.iter().sum();
    if total_ms <= 0.0 {
        return None;
    }
    let mut sorted = dt_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    let low_avg_fps = |frac: f64| {
        let k = ((frames as f64) * frac).ceil().max(1.0) as usize;
        let tail = &sorted[frames - k.min(frames)..];
        let sum: f64 = tail.iter().sum();
        if sum > 0.0 {
            tail.len() as f64 * 1000.0 / sum
        } else {
            0.0
        }
    };
    let inv = |ms: f64| if ms > 0.0 { 1000.0 / ms } else { 0.0 };
    let delta_p95_ms = if frames >= 2 {
        let mut steps: Vec<f64> = dt_ms.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
        steps.sort_by(f64::total_cmp);
        pct(&steps, 0.95)
    } else {
        0.0
    };
    let (mut stutter_ms, mut stutter_frames) = (0.0f64, 0usize);
    for (dt, median) in dt_ms.iter().zip(local_medians(dt_ms)) {
        if *dt > STUTTER_FACTOR * median {
            stutter_ms += dt;
            stutter_frames += 1;
        }
    }
    let hitches = |limit: f64| dt_ms.iter().filter(|v| **v > limit).count();
    let (p99_ms, p99_9_ms) = (pct(&sorted, 0.99), pct(&sorted, 0.999));
    Some(FrameStats {
        frames,
        duration_s: total_ms / 1000.0,
        avg_fps: frames as f64 * 1000.0 / total_ms,
        avg_ms: total_ms / frames as f64,
        best_ms: sorted[0],
        p50_ms: pct(&sorted, 0.50),
        p95_ms: pct(&sorted, 0.95),
        p99_ms,
        p99_9_ms,
        worst_ms: sorted[frames - 1],
        low_1pct_avg_fps: low_avg_fps(0.01),
        low_0_1pct_avg_fps: low_avg_fps(0.001),
        p99_fps: inv(p99_ms),
        p99_9_fps: inv(p99_9_ms),
        delta_p95_ms,
        stutter_pct: stutter_ms / total_ms * 100.0,
        stutter_frames,
        hitches_50ms: hitches(HITCH_THRESHOLDS_MS[0]),
        hitches_100ms: hitches(HITCH_THRESHOLDS_MS[1]),
        hitches_250ms: hitches(HITCH_THRESHOLDS_MS[2]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn matches_the_legend_reference_case() {
        // Legend capture.rs test: 95 x 20 ms + 5 spaced 40 ms spikes.
        let mut s = vec![20.0; 100];
        for i in [10, 30, 50, 70, 90] {
            s[i] = 40.0;
        }
        let m = compute(&s).unwrap();
        assert_eq!(m.frames, 100);
        assert!(close(m.duration_s, 2.1));
        assert!(close(m.avg_ms, 21.0));
        assert!(close(m.avg_fps, 100.0 / 2.1));
        assert!(close(m.best_ms, 20.0) && close(m.p50_ms, 20.0));
        assert!(close(m.p99_ms, 40.0) && close(m.worst_ms, 40.0));
        assert!(close(m.low_1pct_avg_fps, 25.0) && close(m.low_0_1pct_avg_fps, 25.0));
        assert!(close(m.p99_fps, 25.0) && close(m.p99_9_fps, 25.0));
        assert!(close(m.delta_p95_ms, 20.0));
        // Exactly 2x the local median is not "more than" 2x: no stutter.
        assert_eq!((m.stutter_frames, m.stutter_pct), (0, 0.0));
        assert_eq!((m.hitches_50ms, m.hitches_100ms, m.hitches_250ms), (0, 0, 0));
    }

    #[test]
    fn percentiles_and_both_low_definitions_on_a_ramp() {
        // 1..=1000 ms in order: nearest-rank percentiles are exact.
        let s: Vec<f64> = (1..=1000).map(f64::from).collect();
        let m = compute(&s).unwrap();
        assert!(close(m.p50_ms, 501.0)); // round(999 * 0.5) = 500 -> 501
        assert!(close(m.p95_ms, 950.0)); // round(949.05) = 949 -> 950
        assert!(close(m.p99_ms, 990.0));
        assert!(close(m.p99_9_ms, 999.0));
        // Average definition: slowest 10 frames 991..=1000 ms, mean 995.5 ms.
        assert!(close(m.low_1pct_avg_fps, 1000.0 / 995.5));
        assert!(close(m.low_0_1pct_avg_fps, 1.0));
        // Percentile definition: 1000 / P99 and 1000 / P99.9.
        assert!(close(m.p99_fps, 1000.0 / 990.0));
        assert!(close(m.p99_9_fps, 1000.0 / 999.0));
        assert!(m.p99_fps > m.low_1pct_avg_fps, "definitions differ");
        assert!(close(m.delta_p95_ms, 1.0));
        // A smooth ramp never exceeds twice its local median: no stutter.
        assert_eq!(m.stutter_frames, 0);
        assert_eq!(m.hitches_250ms, 750);
    }

    #[test]
    fn steady_60_fps_and_edge_cases() {
        let m = compute(&[1000.0 / 60.0; 3600]).unwrap();
        assert!((m.avg_fps - 60.0).abs() < 1e-9 && (m.duration_s - 60.0).abs() < 1e-9);
        assert!(close(m.delta_p95_ms, 0.0) && close(m.stutter_pct, 0.0));
        assert_eq!(compute(&[]), None);
        assert_eq!(compute(&[0.0, 0.0]), None);
        assert_eq!(compute(&[16.0, f64::NAN]), None);
        assert_eq!(compute(&[16.0, -1.0]), None);
        let one = compute(&[10.0]).unwrap();
        assert!(close(one.low_1pct_avg_fps, 100.0) && close(one.p99_fps, 100.0));
        assert!(close(one.delta_p95_ms, 0.0) && one.stutter_frames == 0);
    }

    #[test]
    fn order_matters_only_for_jitter_and_stutter() {
        // Same 60 frame times: every third frame slow (stutter) vs. one step.
        let a: Vec<f64> = (0..60)
            .map(|i| if i % 3 == 2 { 30.0 } else { 10.0 })
            .collect();
        let b: Vec<f64> = (0..60).map(|i| if i < 40 { 10.0 } else { 30.0 }).collect();
        let (ma, mb) = (compute(&a).unwrap(), compute(&b).unwrap());
        assert!(close(ma.p95_ms, mb.p95_ms) && close(ma.avg_fps, mb.avg_fps));
        assert!(close(ma.delta_p95_ms, 20.0) && close(mb.delta_p95_ms, 0.0));
        // Local median 10 everywhere, so every 30 ms frame is > 2 x 10.
        assert_eq!(ma.stutter_frames, 20);
        assert!(close(ma.stutter_pct, 600.0 / 1000.0 * 100.0));
        // A step to a constantly lower frame rate is not stutter.
        assert_eq!(mb.stutter_frames, 0);
    }

    #[test]
    fn stutter_separates_spikes_from_constantly_low_fps() {
        // 100 x 10 ms with 5 isolated 25 ms spikes, then 100 x 30 ms (slow but even).
        let mut s = vec![10.0; 100];
        for i in [10, 30, 50, 70, 90] {
            s[i] = 25.0;
        }
        s.extend(std::iter::repeat_n(30.0, 100));
        let m = compute(&s).unwrap();
        assert_eq!(m.stutter_frames, 5);
        let total = 95.0 * 10.0 + 5.0 * 25.0 + 100.0 * 30.0;
        assert!(close(m.stutter_pct, 125.0 / total * 100.0));
        // The slow section has the worst frame times but contributes nothing.
        assert!(close(m.worst_ms, 30.0));
    }

    #[test]
    fn hitch_thresholds_are_strict() {
        let mut s = vec![10.0; 100];
        s.extend([50.0, 50.1, 100.0, 100.5, 250.0, 300.0]);
        let m = compute(&s).unwrap();
        assert_eq!((m.hitches_50ms, m.hitches_100ms, m.hitches_250ms), (5, 3, 1));
        assert_eq!(m.stutter_frames, 6, "all six are > 2 x the 10 ms median");
    }

    #[test]
    fn local_median_windows() {
        assert_eq!(local_medians(&[5.0, 1.0, 4.0, 2.0, 3.0]), vec![3.0; 5]);
        assert_eq!(local_medians(&[4.0, 1.0, 3.0, 2.0]), vec![2.0; 4], "lower median");
        assert!(local_medians(&[]).is_empty());
        // Long series: windows are centred and shifted inward at both ends.
        let s: Vec<f64> = (0..100).map(f64::from).collect();
        let m = local_medians(&s);
        assert_eq!((m[0], m[15], m[50], m[84], m[99]), (15.0, 15.0, 50.0, 84.0, 84.0));
    }
}
