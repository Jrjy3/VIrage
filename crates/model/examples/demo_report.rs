// SPDX-License-Identifier: GPL-3.0-or-later
//! Writes a `report.html` built from SYNTHETIC runs of two fictional ports,
//! to check the page in a browser without any game data:
//!
//! `cargo run -p benchflight-model --example demo_report -- report_demo.html`
//!
//! Every number is generated here (deterministic pseudo-random frame times);
//! the side names and the label say so on the page.

use benchflight_model::config::Config;
use benchflight_model::html::{self, ReportRun};
use benchflight_model::report::{
    BuildInfo, FrameSample, GpuInfo, RouteInfo, RunReport, SystemInfo, Telemetry, TelemetrySample,
    finish_run, sha256_hex,
};
use benchflight_model::route::{ArcSpline, FlightRoute, SHIPPED_ROUTES};
use benchflight_model::verify::{self, RunInputs};

/// Deterministic pseudo-random numbers in [0, 1).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

struct Profile {
    base_ms: f64,
    stutter_every_s: f64,
    stream_every_s: f64,
    compile_at_s: Option<f64>,
    vram: (f64, f64),
    shared: (f64, f64),
}

/// Frames of one flight along the real shipped route: route time advances
/// with every frame except streaming waits, as in the `.asi`.
fn frames(seed: u64, p: &Profile, route: &FlightRoute, spline: &ArcSpline) -> (Vec<FrameSample>, f64) {
    let mut rng = Lcg(seed);
    let speed = route.speed_mps(spline.total_len());
    let (mut t, mut route_t, mut out) = (0.0f64, 0.0f64, Vec::new());
    let (mut next_stutter, mut next_stream, mut compiled) = (p.stutter_every_s, p.stream_every_s, false);
    while route_t < route.duration_s {
        let now = t / 1000.0;
        let mut dt = p.base_ms * (0.94 + 0.12 * rng.next());
        let mut pause = 0u8;
        if now >= next_stutter {
            dt = p.base_ms * (2.4 + rng.next());
            next_stutter += p.stutter_every_s;
        }
        if now >= next_stream {
            dt = 45.0 + 40.0 * rng.next();
            pause = 2;
            next_stream += p.stream_every_s;
        }
        if let Some(c) = p.compile_at_s
            && !compiled
            && now >= c
        {
            dt = 310.0;
            compiled = true;
        }
        let dt = (dt * 1e4).round() / 1e4;
        t += dt;
        if pause == 0 {
            route_t += dt / 1000.0;
        }
        let s = (speed * route_t.min(route.duration_s)).min(spline.total_len());
        out.push(FrameSample {
            elapsed_ms: t,
            dt_ms: dt,
            pos: spline.sample_pos(s),
            sys_pause: pause,
            live: pause == 0,
        });
    }
    (out, route_t)
}

fn telemetry(p: &Profile, seed: u64) -> Telemetry {
    let mut rng = Lcg(seed);
    Telemetry {
        source: "dxgi+psapi".into(),
        adapter: "Synthetic GPU 8 GB".into(),
        vram_budget_mb: Some(7372.0),
        shared_vram_budget_mb: Some(16_300.0),
        samples: (0..120)
            .map(|i| {
                let k = f64::from(i) / 119.0;
                TelemetrySample {
                    t_s: f64::from(i) * 0.5,
                    vram_mb: Some(p.vram.0 + (p.vram.1 - p.vram.0) * k + 20.0 * rng.next()),
                    shared_vram_mb: Some(p.shared.0 + (p.shared.1 - p.shared.0) * k),
                    process_ram_mb: 6100.0 + 300.0 * k + 15.0 * rng.next(),
                    commit_mb: 9400.0 + 500.0 * k,
                }
            })
            .collect(),
    }
}

fn run(side: &str, index: u32, prewarm: bool, p: &Profile, seed: u64) -> ReportRun {
    let route_text = SHIPPED_ROUTES[0].1;
    let route = FlightRoute::parse(route_text).expect("shipped route");
    let spline = ArcSpline::build(&route.waypoints).expect("route spline");
    let (samples, route_time_s) = frames(seed, p, &route, &spline);
    let c = Config::default();
    let mut r = RunReport {
        run_index: index,
        is_warmup_run: prewarm,
        runs_planned: 3,
        series_id: format!("20261213-120000Z_city_60s_{side}"),
        started_utc: "2026-12-13T12:00:00Z".into(),
        label: "synthetic-demo".into(),
        // As the .asi writes it: the route file's members and the
        // environment the INI and the route give.
        route: RouteInfo {
            file: "city_60s.flight".into(),
            sha256: sha256_hex(route_text.as_bytes()),
            time_of_day: c.time_of_day.resolve(route.time_of_day),
            weather: c.weather.resolve(route.weather.clone()),
            disable_dof: c.disable_dof.resolve(Some(route.disable_dof)).unwrap_or(false),
            ..RouteInfo::of_route(&route, spline.total_len())
        },
        build: BuildInfo {
            title_build: "synthetic".into(),
            verified: true,
            image_base: 0x1_4000_0000,
            base_source: "preferred".into(),
            pe_timestamp: None,
            sites: Vec::new(),
        },
        system: SystemInfo {
            os: "Synthetic OS".into(),
            os_build: "0".into(),
            cpu: "Synthetic CPU".into(),
            logical_cores: 16,
            ram_mb: 32_768,
            gpus: vec![GpuInfo {
                name: "Synthetic GPU 8 GB".into(),
                vendor_id: 0x10DE,
                device_id: 0,
                driver_version: "31.0.15.5222".into(),
                dedicated_vram_mb: 8192,
                shared_memory_mb: 16_300,
            }],
            host_exe: format!("{side}.exe"),
        },
        valid: true,
        // The prewarm run is the first flight of its process.
        first_flight_in_process: prewarm,
        route_time_s,
        restore_error_m: Some(0.004),
        player_restored: Some(true),
        environment_restored: Some(true),
        telemetry: telemetry(p, seed ^ 0x5eed),
        ..RunReport::default()
    };
    for _ in 0..600 {
        r.warmup.push(16.7, 0);
    }
    r.integrity.route_sha256 = r.route.sha256.clone();
    let (csv, doc) = finish_run(&mut r, &samples, &c).expect("own CSV parses");
    let rows = verify::parse_csv(&csv).expect("own CSV parses");
    let text = doc.to_string();
    let check = verify::verify_run(&RunInputs {
        json: &text,
        csv: Some(csv.as_bytes()),
        route: Some(route_text.as_bytes()),
        ..Default::default()
    });
    if !check.passed() {
        eprintln!("{side} run {index}:\n{}", check.to_text());
    }
    ReportRun {
        group: format!("{side} (synthetic demo)"),
        file: if prewarm { "prewarm.json".into() } else { format!("run_{index:02}.json") },
        doc,
        frames: rows,
        verified: Some(check.passed()),
        collectors: Vec::new(),
    }
}

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "report_demo.html".into());
    let a = Profile {
        base_ms: 16.4,
        stutter_every_s: 9.0,
        stream_every_s: 14.0,
        compile_at_s: None,
        vram: (5200.0, 5450.0),
        shared: (310.0, 330.0),
    };
    let b = Profile {
        base_ms: 14.1,
        stutter_every_s: 1.7,
        stream_every_s: 21.0,
        compile_at_s: None,
        vram: (5050.0, 5120.0),
        shared: (300.0, 3350.0),
    };
    let cold = Profile { compile_at_s: Some(3.5), ..a };
    let runs = vec![
        run("PortA", 0, true, &cold, 11),
        run("PortA", 1, false, &a, 12),
        run("PortA", 2, false, &a, 13),
        run("PortA", 3, false, &a, 14),
        run("PortB", 1, false, &b, 21),
        run("PortB", 2, false, &b, 22),
        run("PortB", 3, false, &b, 23),
    ];
    let html = html::render(&runs, "2026-12-13T12:00:00Z").expect("render");
    std::fs::write(&out, html).expect("write report");
    println!("wrote {out}");
}
