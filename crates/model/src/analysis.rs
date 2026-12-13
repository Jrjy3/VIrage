// SPDX-License-Identifier: GPL-3.0-or-later
//! Where and why a run hitched: the worst spikes with flight time and world
//! position, and the cold-cache (shader compile) detector.
//!
//! Everything here is computed from the exact rows of `run_NN.csv` (the
//! `.asi` parses its own CSV back before analysing it), so
//! `BenchFlightRunner verify` recomputes identical values from the CSV.

use crate::math::Vec3;
use crate::report::{FrameSample, StreamingInfo};
use crate::stats;

/// Number of spikes reported.
pub const TOP_SPIKES: usize = 3;
/// Reported spikes are at least this far apart (elapsed time), so a single
/// multi-frame hitch does not fill all three places.
pub const SPIKE_SEPARATION_MS: f64 = 1_000.0;
/// A frame above this is a "massive" spike (shader/PSO compile scale).
pub const COMPILE_SPIKE_MS: f64 = 250.0;
/// Measurement start window checked for compile spikes.
pub const EARLY_WINDOW_MS: f64 = 10_000.0;
/// Start of the warm-up (right after the teleport) ignored by the detector:
/// the destination is streamed in then, warm cache or not.
pub const WARMUP_SETTLE_MS: f64 = 2_000.0;
/// `sys_pause` bit of the streaming wait (Ghidra: reason 2 of the timer).
pub const STREAMING_BIT: u8 = 0x02;

/// One of the worst frames of a run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spike {
    /// 1 = worst.
    pub rank: usize,
    /// Row of `run_NN.csv`.
    pub frame_idx: usize,
    /// Flight time: `elapsed_ms / 1000` of that row (end of the slow frame).
    pub t_s: f64,
    pub dt_ms: f64,
    /// Lower median of the surrounding frames (see `stats::local_medians`).
    pub local_median_ms: f64,
    /// Camera position of that frame on the route.
    pub pos: Vec3,
    pub sys_pause: u8,
}

impl Spike {
    /// The title was waiting for streaming during this frame.
    pub fn streaming(&self) -> bool {
        self.sys_pause & STREAMING_BIT != 0
    }
}

/// The [`TOP_SPIKES`] longest frames, at least [`SPIKE_SEPARATION_MS`]
/// apart, worst first (ties: earlier frame first).
pub fn top_spikes(frames: &[FrameSample]) -> Vec<Spike> {
    let dt: Vec<f64> = frames.iter().map(|f| f.dt_ms).collect();
    let medians = stats::local_medians(&dt);
    let mut order: Vec<usize> = (0..frames.len()).collect();
    order.sort_by(|&a, &b| dt[b].total_cmp(&dt[a]).then(a.cmp(&b)));
    let mut out: Vec<Spike> = Vec::with_capacity(TOP_SPIKES);
    for i in order {
        if out.len() == TOP_SPIKES {
            break;
        }
        let t = frames[i].elapsed_ms;
        if out
            .iter()
            .any(|s| (frames[s.frame_idx].elapsed_ms - t).abs() < SPIKE_SEPARATION_MS)
        {
            continue;
        }
        out.push(Spike {
            rank: out.len() + 1,
            frame_idx: i,
            t_s: t / 1000.0,
            dt_ms: dt[i],
            local_median_ms: medians[i],
            pos: frames[i].pos,
            sys_pause: frames[i].sys_pause,
        });
    }
    out
}

/// Frames above [`COMPILE_SPIKE_MS`] that start within the first
/// [`EARLY_WINDOW_MS`] of the measurement, excluding streaming waits.
pub fn early_compile_spikes(frames: &[FrameSample]) -> usize {
    frames
        .iter()
        .filter(|f| {
            f.elapsed_ms - f.dt_ms < EARLY_WINDOW_MS
                && f.dt_ms > COMPILE_SPIKE_MS
                && f.sys_pause & STREAMING_BIT == 0
        })
        .count()
}

/// The route time the engine counted over the measured frames: every frame
/// outside a streaming wait advances the flight by its frame time. The
/// same additions in the same order as the engine, so the sum is identical
/// to the bit when the frame times come from the CSV (written to 0.0001 ms,
/// the engine's own resolution).
pub fn route_time_s(frames: &[FrameSample]) -> f64 {
    frames
        .iter()
        .filter(|f| f.sys_pause & STREAMING_BIT == 0)
        .fold(0.0, |t, f| t + f.dt_ms / 1000.0)
}

/// Streaming-pause episodes of the measured frames: runs of consecutive
/// frames with the streaming bit, their frame count, summed frame time and
/// the longest episode.
pub fn streaming_info(frames: &[FrameSample]) -> StreamingInfo {
    let mut s = StreamingInfo::default();
    let (mut current, mut prev) = (0.0f64, false);
    for f in frames {
        let on = f.sys_pause & STREAMING_BIT != 0;
        if on {
            if !prev {
                s.pauses += 1;
                current = 0.0;
            }
            s.frames += 1;
            s.total_ms += f.dt_ms;
            current += f.dt_ms;
            s.longest_ms = s.longest_ms.max(current);
        }
        prev = on;
    }
    s
}

/// The warm-up (quarantine) phase between teleport and measurement. Its
/// frames never enter the statistics; they are only summarised here.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WarmupSummary {
    pub frames: u64,
    pub duration_ms: f64,
    pub worst_ms: f64,
    /// Compile-scale spikes after the settle time, streaming waits excluded.
    pub settle_spikes: u32,
}

impl WarmupSummary {
    /// Adds one warm-up frame. Allocation-free (called on the frame path).
    pub fn push(&mut self, dt_ms: f64, sys_pause: u8) {
        let start = self.duration_ms;
        self.frames += 1;
        self.duration_ms += dt_ms;
        self.worst_ms = self.worst_ms.max(dt_ms);
        if start >= WARMUP_SETTLE_MS
            && dt_ms > COMPILE_SPIKE_MS
            && sys_pause & STREAMING_BIT == 0
        {
            self.settle_spikes += 1;
        }
    }
}

/// Cold-cache verdict: a compile-scale spike that is not a streaming wait,
/// early in the measurement or in the settled part of the warm-up.
pub fn suspected_cold_cache(early_spikes: usize, warmup_settle_spikes: u32) -> bool {
    early_spikes > 0 || warmup_settle_spikes > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames with the given times, elapsed = cumulative sum, x = frame index.
    fn frames(dts: &[f64]) -> Vec<FrameSample> {
        let mut t = 0.0;
        dts.iter()
            .enumerate()
            .map(|(i, dt)| {
                t += dt;
                FrameSample {
                    elapsed_ms: t,
                    dt_ms: *dt,
                    pos: Vec3::new(i as f32, 2.0 * i as f32, 5.5),
                    sys_pause: 0,
                    live: true,
                }
            })
            .collect()
    }

    #[test]
    fn top_spikes_report_time_position_and_local_context() {
        // 20 s at 10 ms with spikes at frames 300 (80 ms), 1200 (120 ms), 1500 (60 ms).
        let mut d = vec![10.0; 2000];
        d[300] = 80.0;
        d[1200] = 120.0;
        d[1500] = 60.0;
        let f = frames(&d);
        let s = top_spikes(&f);
        assert_eq!(s.len(), 3);
        assert_eq!(
            s.iter().map(|x| x.frame_idx).collect::<Vec<_>>(),
            vec![1200, 300, 1500]
        );
        assert_eq!(s.iter().map(|x| x.rank).collect::<Vec<_>>(), vec![1, 2, 3]);
        let worst = s[0];
        assert!((worst.dt_ms - 120.0).abs() < 1e-9 && (worst.local_median_ms - 10.0).abs() < 1e-9);
        // elapsed at the end of frame 1200 = 1200 x 10 ms + 120 ms + 70 + 50 (the earlier spikes).
        assert!((worst.t_s - (1200.0 * 10.0 + 120.0 + 70.0) / 1000.0).abs() < 1e-9);
        assert_eq!(worst.pos, Vec3::new(1200.0, 2400.0, 5.5));
        assert!(!worst.streaming());
    }

    #[test]
    fn one_long_hitch_does_not_fill_all_places() {
        // Frames 100..105 are all slow (one multi-frame hitch), plus two later spikes.
        let mut d = vec![10.0; 1000];
        for (k, v) in [200.0, 190.0, 180.0, 170.0, 160.0].iter().enumerate() {
            d[100 + k] = *v;
        }
        d[600] = 40.0;
        d[900] = 30.0;
        let s = top_spikes(&frames(&d));
        assert_eq!(
            s.iter().map(|x| x.frame_idx).collect::<Vec<_>>(),
            vec![100, 600, 900]
        );
        // Fewer frames than places, and ties resolved by the earlier frame.
        assert_eq!(top_spikes(&frames(&[5.0, 5.0])).len(), 1);
        assert!(top_spikes(&[]).is_empty());
        let tie = top_spikes(&frames(&[10.0; 300]));
        assert_eq!(tie[0].frame_idx, 0);
        assert!(tie.windows(2).all(|w| w[1].t_s - w[0].t_s >= 1.0 - 1e-9));
    }

    #[test]
    fn cold_cache_detector_ignores_streaming_and_late_spikes() {
        let mut d = vec![16.0; 1500];
        d[100] = 300.0; // early compile spike
        let mut f = frames(&d);
        assert_eq!(early_compile_spikes(&f), 1);
        f[100].sys_pause = STREAMING_BIT; // same spike while streaming
        assert_eq!(early_compile_spikes(&f), 0);
        let mut late = vec![16.0; 1500];
        late[1000] = 400.0; // starts after 16 s
        assert_eq!(early_compile_spikes(&frames(&late)), 0);
        let mut edge = vec![10.0; 1100];
        edge[999] = 260.0; // starts at 9.99 s: still early
        assert_eq!(early_compile_spikes(&frames(&edge)), 1);
        assert!(suspected_cold_cache(1, 0) && suspected_cold_cache(0, 1));
        assert!(!suspected_cold_cache(0, 0));
    }

    #[test]
    fn streaming_episodes_from_the_rows() {
        let mut f = frames(&[10.0, 40.0, 50.0, 10.0, 30.0, 10.0, 70.0]);
        for i in [1, 2, 4, 6] {
            f[i].sys_pause = STREAMING_BIT | 0x04;
        }
        f[3].sys_pause = 0x01; // another pause reason does not join episodes
        let s = streaming_info(&f);
        assert_eq!((s.pauses, s.frames), (3, 4));
        assert!((s.total_ms - 190.0).abs() < 1e-9 && (s.longest_ms - 90.0).abs() < 1e-9);
        assert_eq!(streaming_info(&[]), StreamingInfo::default());
    }

    #[test]
    fn warmup_summary_quarantines_the_teleport() {
        let mut w = WarmupSummary::default();
        w.push(900.0, 0); // teleport stall at 0 s: ignored
        w.push(500.0, 0); // starts at 0.9 s: still settling
        for _ in 0..60 {
            w.push(16.0, 0);
        }
        assert_eq!(w.settle_spikes, 0);
        w.push(300.0, STREAMING_BIT); // streaming wait: not a compile spike
        assert_eq!(w.settle_spikes, 0);
        w.push(260.0, 0);
        assert_eq!(w.settle_spikes, 1);
        assert_eq!(w.frames, 64);
        assert!((w.worst_ms - 900.0).abs() < 1e-9);
        assert!((w.duration_ms - (900.0 + 500.0 + 960.0 + 300.0 + 260.0)).abs() < 1e-9);
    }
}
