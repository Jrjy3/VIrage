// SPDX-License-Identifier: GPL-3.0-or-later
//! Memory telemetry during the measurement, sampled by the worker thread
//! every `TELEMETRY_INTERVAL_S` (0.5 s): process-local VRAM and shared GPU
//! memory (DXGI `QueryVideoMemoryInfo` of the adapter the title uses), the
//! working set and the private commit (`K32GetProcessMemoryInfo`). Read-only
//! queries; nothing in the title's render path is touched.

use benchflight_model::report::{TELEMETRY_INTERVAL_S, Telemetry, TelemetrySample};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::sysinfo::{Adapter, Dxgi};

const MB: f64 = 1024.0 * 1024.0;

/// `(working set MB, private commit MB)` of this process.
pub fn process_memory() -> Option<(f64, f64)> {
    // SAFETY: POD out-struct with its size passed.
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    let cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    c.cb = cb;
    // SAFETY: the EX struct starts with PROCESS_MEMORY_COUNTERS; cb tells the
    // OS which layout it may fill.
    let ok = unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), (&mut c as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(), cb)
    };
    (ok != 0).then(|| (c.WorkingSetSize as f64 / MB, c.PrivateUsage as f64 / MB))
}

/// Collects the samples of one run.
pub struct Sampler {
    adapter: Option<Adapter>,
    telemetry: Telemetry,
    next_t: f64,
}

impl Sampler {
    /// Picks the adapter on which this process (the title) holds the most
    /// dedicated memory: that is the GPU it renders with.
    pub fn new(dxgi: Option<&Dxgi>) -> Self {
        let mut best: Option<(u64, Adapter)> = None;
        for a in dxgi.map(Dxgi::adapters).unwrap_or_default() {
            let used = a.memory().map_or(0, |(l, _)| l.current_usage);
            if a.memory().is_some() && best.as_ref().is_none_or(|(u, _)| used > *u) {
                best = Some((used, a));
            }
        }
        let adapter = best.map(|(_, a)| a);
        let source = if adapter.is_some() { "dxgi+psapi" } else { "psapi" };
        let telemetry = Telemetry {
            source: source.to_owned(),
            adapter: adapter.as_ref().map(|a| a.info.name.clone()).unwrap_or_default(),
            ..Telemetry::default()
        };
        Self {
            adapter,
            telemetry,
            next_t: 0.0,
        }
    }

    /// LUID and dedicated VRAM (MiB) of the adapter the title renders with
    /// (for the background sampler: other processes on the same GPU).
    pub fn adapter_identity(&self) -> Option<((u32, i32), f64)> {
        self.adapter.as_ref().map(|a| (a.luid, a.info.dedicated_vram_mb as f64))
    }

    /// Takes a sample if `t_s` (seconds since the measurement start) has
    /// reached the next 0.5 s slot.
    pub fn poll(&mut self, t_s: f64) {
        if t_s + 1e-9 < self.next_t {
            return;
        }
        self.sample(t_s);
        // Next slot on the 0.5 s grid (skipped slots are not back-filled).
        self.next_t = ((t_s / TELEMETRY_INTERVAL_S).floor() + 1.0) * TELEMETRY_INTERVAL_S;
    }

    pub fn sample(&mut self, t_s: f64) {
        let Some((ram, commit)) = process_memory() else { return };
        let gpu = self.adapter.as_ref().and_then(Adapter::memory);
        if let Some((local, shared)) = gpu {
            let t = &mut self.telemetry;
            t.vram_budget_mb = Some(local.budget as f64 / MB);
            t.shared_vram_budget_mb = Some(shared.budget as f64 / MB);
        }
        self.telemetry.samples.push(TelemetrySample {
            t_s,
            vram_mb: gpu.map(|(l, _)| l.current_usage as f64 / MB),
            shared_vram_mb: gpu.map(|(_, s)| s.current_usage as f64 / MB),
            process_ram_mb: ram,
            commit_mb: commit,
        });
    }

    pub fn finish(self) -> Telemetry {
        self.telemetry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_memory_is_real_and_grows_with_an_allocation() {
        let (ws, commit) = process_memory().unwrap();
        assert!(ws > 1.0 && commit > 1.0, "{ws} {commit}");
        // Other test threads of this process allocate and free at the same
        // time, so one reading pair can be off: up to five tries.
        let mut seen = Vec::new();
        for _ in 0..5 {
            let (_, before) = process_memory().unwrap();
            let big = std::hint::black_box(vec![1u8; 128 << 20]);
            let (_, after) = process_memory().unwrap();
            drop(big);
            seen.push(after - before);
            if after >= before + 120.0 {
                return;
            }
        }
        panic!("a 128 MiB allocation never showed in the commit charge: {seen:?} MiB");
    }

    #[test]
    fn sampler_follows_the_half_second_grid() {
        let dxgi = Dxgi::open();
        let mut s = Sampler::new(dxgi.as_ref());
        for t in [0.0, 0.1, 0.49, 0.5, 0.74, 1.01, 2.6, 2.7, 3.0] {
            s.poll(t);
        }
        let tel = s.finish();
        let times: Vec<f64> = tel.samples.iter().map(|x| x.t_s).collect();
        assert_eq!(times, vec![0.0, 0.5, 1.01, 2.6, 3.0]);
        assert!(tel.source == "dxgi+psapi" || tel.source == "psapi");
        if tel.source == "dxgi+psapi" {
            assert!(!tel.adapter.is_empty());
            assert!(tel.samples.iter().all(|x| x.vram_mb.is_some() && x.shared_vram_mb.is_some()));
            assert!(tel.vram_budget_mb.is_some());
        }
        assert!(tel.samples.iter().all(|x| x.process_ram_mb > 0.0 && x.commit_mb > 0.0));
    }
}
