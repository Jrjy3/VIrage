# BenchFlight roadmap

All work orders for BenchFlight in one place, with their status. Rules that
apply to every item:

- No game start by the developer. Everything is planned, built warning-free and
  proven with offline unit tests (synthetic data, synthetic PE images,
  in-process hook tests). The first live test is done by testers.
- Read-only references: `Legend-launcher`, the game folder, the Ghidra database
  (no renames, comments or writes) and the map tool folder.
- No placeholders, no stubs, no half-finished functions: an item is only
  marked done when its behaviour is covered by tests that are named here.
- No game files, game assets or proprietary SDKs in the repository.
  GPL-3.0-or-later.

Status: **done** (implemented and tested), **in progress**, **open**,
**planned** (scheduled after the base build and its audit).

## Base build (phases 1-4)

| # | Item | Status |
|---|------|--------|
| 1 | Research, Ghidra verification of every RVA/prologue, `docs/ARCHITECTURE.md` with the stack decision | done: `docs/ARCHITECTURE.md` (stack decision, design, section 12 "Binary verification": PE identity and every code site re-read byte for byte in Ghidra on 2026-12-13) |
| 2a | Model crate: route parser, Catmull-Rom spline, 32 m sector pack/unpack, statistics, INI parser, CSV/JSON/TXT writers, JSON schema + validator | done (`cargo test -p benchflight-model`) |
| 2b | `BenchFlight.asi`: image discovery (preferred base, region scan, anchor scan), hook engine with collision detection, frame clock, deterministic flight, pause handling, restore, harness mode, exit codes | done (`image::*`, `hook::*`, `engine::*`, `script::*`, `player::*`, `envlock::*`, `runtime::hook_callbacks_drive_a_whole_run_through_the_runtime`, `worker::*`) |
| 2c | Release build produces `BenchFlight.asi` with static CRT, zero warnings, zero clippy findings | done: `tools/package.ps1` (static CRT, remapped source paths, privacy scan of the binaries, import/export check, `dist\BenchFlight-<version>\` with `SHA256SUMS.txt`); `cargo clippy --workspace --all-targets -D warnings` clean |
| 3 | Self-audit `docs/AUDIT.md` (DllMain/loader lock, races, unsafe/SEH, hook collisions, leaks over repeated F8 runs, missing INI/route, Unicode paths, warnings) | done: `docs/AUDIT.md` (22 findings, all fixed, with their tests; checklist; known limits) |
| 4 | Fix all findings, re-verify, player + developer `README.md` (schema docs, legal notice), local commit (no push before review) | done: findings fixed and re-verified (143 tests), `README.md` with legal notice; local commit, not pushed |

## Follow-up orders

| # | Item | Status |
|---|------|--------|
| F1 | More, different routes | 5 routes shipped and tested; 9 road-graph candidates (downtown, Ocean Beach, beach track, freeway, causeway, port, swamp edge, Keys bridge, suburbs) waiting to be added as route files |
| F2 | `runs = N`, `between_runs_pause_s`, per-run `run_NN.*`, `series_summary.json/.txt` (mean, median, min/max, spread %), runner modes "same session" / "fresh process per run", A/B and ABBA | model and `.asi` series loop done (`series::*`, `worker::simulated_series_writes_files_that_pass_the_verifier`); runner modes open (F3) |
| F2b | Prewarm run: `warmup_runs = auto \| 0 \| 1` next to `measured_runs = N` (auto = 1 for a series, 0 for a single run; GUI checkbox "1 prewarm run first, not measured"). The prewarm run flies the whole route so shaders, PSOs and assets are cached, is written as `prewarm.*` with `"is_warmup_run": true` and is never part of `series_summary` (listed there under `prewarm`). Overlay text `Prewarm Run (not measured) · 34.2 / 60.0 s · Next: Measured Run 1 / 2` (stage C). Runner option `restart_after_warmup = true`: restarts the port executable after the prewarm so the measured runs use a fresh process with a warm cache (prewarm-only process via `BENCHFLIGHT_RUNS=0` + `BENCHFLIGHT_WARMUP_RUNS=1`) | model and `.asi` loop done (`config::prewarm_runs_and_run_plan`, `series::prewarm_run_is_listed_but_never_aggregated`, `worker::simulated_series_writes_files_that_pass_the_verifier`); runner and overlay open |
| F3 | Companion GUI `BenchFlightRunner` (egui, same workspace, no runtime DLLs): persistent `benchflight_gui.json`, port profiles, read-only game folder, non-destructive install with INI backup, results table | open |
| F4 | Integrity block (`mod_sha256`, `port_binary_sha256`, `route_sha256`, `csv_sha256`, `report_sha256`) in run and series JSON, `verify` library + runner CLI, honest README section (what it protects, what it cannot) | library and README section done (`verify::*`); CLI open (part of the runner, F3) |
| F5 | Adaptive stutter %, hitch counters, top-3 spikes with flight second and position, both low definitions, DXGI/PSAPI telemetry, `native_engine_fps`, warm-up quarantine, `suspected_cold_cache`, offline HTML report | see B1-B4 below |
| F6 | **Standard benchmark profiles, settings fingerprint and comparability seal.** (1) In-memory RAGE-9 settings reader (0x6F8 settings block, Ghidra-verified): graphics state at measurement start and end; frame generation detected without a DXGI hook (`fg_detected` + multiplier); optional `enforce_preset = true \| false` that applies the preset fields through the title's own settings manager before the warm-up and never writes the user's settings file. (2) Presets `1080p-standard` (1920x1080, Series S base values, motion blur off, FG off), `1440p-high` (2560x1440, Series X base values, motion blur off, FG off), `custom` (always `CUSTOM / UNRANKED`); checks before the measurement: output resolution, render resolution / scale, FG off, warm-up done, no change during the run. (3) Seal in JSON, CSV header, TXT and HTML: `VALIDATED · 1080P-STANDARD`, `VALIDATED · 1440P-HIGH` or `CUSTOM (NON-COMPLIANT: <reasons>)`. (4) `settings_fingerprint`: SHA-256 short hash + label (`1440p \| Render 1712x960 \| RT:Low \| Hair:On \| FG:Off \| cfg#...`), covered by the report hash; `compare` of 2+ reports gives `FAIR MATCH (Identical Settings)` or `SETTINGS MISMATCH` with the exact field differences. (5) `proof_screenshots = true` (default): two JPEGs at fixed camera poses in a 1-2 s `SNAPSHOTS` phase after the measurement (never inside the 60 s), non-invasive capture without a DXGI hook, hashes in the report. (6) Runner: preset choice, `Enforce In-Game Preset`, `Post-Run Verification Snapshots`, seal and diff view; overlay: preset, live compliance warnings, `VERIFYING SNAPSHOTS` phase | frame-generation check done (ETW, `presents.rs`, hardware test); settings manager located (Ghidra agent report, own byte verification open); reader, presets, seal, fingerprint, compare, snapshots, runner and overlay parts open |
| F7 | **Anonymized background load, no process names.** `background_process_count`; RAM (`ram_total_mib`, `ram_other_processes_avg/peak_mib`, `ram_game_peak_mib`, `ram_available_min_mib`); CPU on a 1 s grid (`cpu_other_processes_avg/peak_pct`, `cpu_game_avg_pct`); VRAM / GPU through PDH (`vram_total_mib`, `vram_other_processes_avg/peak_mib`, `gpu_other_processes_avg_pct`, `null` + status when unavailable); `system_cleanliness` = `CLEAN` or `ELEVATED_BACKGROUND_LOAD` with numeric reasons, also shown before the run in the overlay; in runner, JSON, CSV header, TXT, HTML and the report hash. Privacy is an audit criterion with a unit test | `.asi` sampler, run JSON / CSV header / TXT, verifier and privacy tests done (`background::*`, `privacy::*`, `worker::simulated_series_writes_files_that_pass_the_verifier`); series aggregation, HTML section, overlay and runner open |
| F8 | **Weather settings and time of day.** Route and INI choose a verified weather type and a time of day; both are pinned for the whole run and restored afterwards, and the report names them. Extend the current lock (weather type via `SET_WEATHER_TYPE` + `ClearOverride`, wetness accumulators, `CClock::SetTime` + script clock pause; see `title.rs`) by: (a) the weather blend state (`m_interp`, the "over" type) pinned so no transition runs during the measurement; (b) wetness, puddle and snow levels pinned through the title's own override values instead of only "dry"; (c) lightning: random strikes are taken out of the measured window or made deterministic, so a storm route stays comparable; (d) a validated list of weather names (runtime-confirmed so far: `am_clear`, `am_sunny`, `am_misty`, `am_fog`, `am_clouds`, `am_overcast`, `am_haze`, `am_heavyrain`, `am_rain` and their aliases), unknown names refused with a clear message; (e) time of day with minutes and an optional frozen clock, written into the run JSON as `environment` (weather hash + name, blend, time). Enables B5 (`night_fog_60s.flight` with `am_fog`). Reference: `c:\0-gta6multiplayer\docs\ghidra\rage9_weather_lightning_snow.md` (read-only); every address from it is verified again in Ghidra before use | registered 2026-12-13; open |

## Stage A - ports without their own `mods\` loader

| # | Item | Status |
|---|------|--------|
| A1 | Patient, CPU-friendly image polling: the worker waits in the background (backing off to one probe per second) until the verified 1.0.2.1 image is mapped, at any base and without a PEB/module entry, and only then installs hooks. `image_wait_s = 0` waits forever. | done (`image::patient_polling_waits_for_late_code_and_times_out_cleanly`, `image::real_process_scan_finds_a_synthetic_title_in_reserved_memory`) |
| A2 | Clean loading without a remote-thread injector (explicitly **no** `CreateRemoteThread`, to avoid antivirus false positives): an optional, separate standard DLL proxy shim (`version.dll` or `dinput8.dll`) that forwards every export to the original in `System32` and loads `mods\BenchFlight.asi`; selectable per port profile in the runner as load mode `mods_folder` or `proxy_shim`, never installed or overwritten without asking | planned |
| A3 | README section for port developers: native support with a three-line `LoadLibraryW` call | done (`README.md`, "For port developers") |

## Stage B - professional benchmark features

| # | Item | Status |
|---|------|--------|
| B1 | Stutter and hitch analysis on top of avg/P50/P95/P99/dP95: adaptive stutter % (time share of `dt_ms > 2 x` rolling local median), hitch counters (> 50/100/250 ms), top-3 spikes with exact flight second and `(x, y, z)`, both low definitions named in the JSON: percentile (`p99_fps`, `p99_9_fps`) and average of the slowest frames (`low_1pct_avg_fps`, `low_0_1pct_avg_fps`) | done (`stats::*`, `analysis.rs`, `report::new_metrics_appear_with_their_values`) |
| B2 | Hardware, driver and live memory telemetry via Win32/DXGI (`IDXGIAdapter3::QueryVideoMemoryInfo`, `GetProcessMemoryInfo`): GPU name, exact driver version, CPU, RAM, Windows build, VRAM budget, 0.5 s sampling of `vram_peak_mb`, `shared_vram_peak_mb`, `process_ram_peak_mb`, `commit_peak_mb` | done (`telemetry.rs`, `sysinfo.rs`, `telemetry::*`, `sysinfo::this_machine_reports_real_values`) |
| B3 | Cold-cache detector and frame generation honesty: `native_engine_fps`, warm-up frames separated, `suspected_cold_cache: true` on early compile spikes | done (engine warm-up summary, `analysis::*`, `worker::simulated_series_writes_files_that_pass_the_verifier`); frame-generation detection itself: F6 |
| B4 | One-click offline `report.html` from `run_*.json` + `run_*.csv`: interactive frame-time graph and side-by-side comparison of two ports | renderer done (`html::*`, `crates/model/examples/demo_report.rs`); the one click (runner button, automatic `report.html` after a series) open |
| B5 | Preset route set: besides `city_60s.flight` (day, mixed), `night_fog_60s.flight` (night, fog, lights) and `static_gpu_30s.flight` (standing camera, minimal streaming noise). Needs a verified fog weather name from the title's weather table and a static camera mode in the route format. | planned; fog weather via F8 (`am_fog` runtime-confirmed in the F8 reference, own verification open) |

## Stage C - compact live status overlay (default position: top right)

Goal: testers always see what is happening, without colliding with port,
RTSS or F9 HUDs (which almost always sit top left).

| # | Item | Status |
|---|------|--------|
| C1 | Overlay content (slim, dark, readable): title line `BenchFlight vX.Y` + route; the current phase in plain text (`Ready · Press F8 to start (3 runs)`, `Warm-up · 6.2 / 10.0 s (not measured)`, `Recording · Run 2 / 3 · 38.4 / 60.0 s` with a compact progress bar and the remaining series time, `Settling · Next: Run 3 / 3 in 3.2 s`, `Restoring player & writing CSV / JSON...`, `Done! Avg 35.8 FPS · 1% Low 26.4 · Saved to results/`); what comes next (`Next: Run 3/3 (warm)`, `Next: Restore player & finish`) and the cancel hint (`F8 = Cancel`); optionally one live line (FPS, streaming pauses) | planned |
| C2 | Architecture rule, critical for every port: **never** hook DXGI `Present` or D3D12 queues from `BenchFlight.asi` (collides with Streamline DLSS-G, FSR frame generation, HDR10 and swapchain proxies). Instead a lightweight Win32 click-through topmost layered window (`WS_EX_TOPMOST \| WS_EX_LAYERED \| WS_EX_TRANSPARENT \| WS_EX_NOACTIVATE \| WS_EX_TOOLWINDOW`), refreshed at 4 Hz, aligned to the top-right corner of the game window via `GetWindowRect`, no focus stealing, no click blocking; fed by a tiny live status snapshot (atomic status struct or shared memory) from `BenchFlight.asi`, drawn by its own light UI thread (or by the runner) | planned |
| C3 | Benchmark cleanliness (DWM / independent flip, MPO): three modes in `BenchFlight.ini` and the runner: `overlay = on` (default for interactive runs, always visible), `overlay = between_runs` (hidden during the measurement window, shown for start, warm-up, pauses and result: zero DWM influence on the measured frames), `overlay = off` (headless / CI). Documented per run as `overlay_mode` in `run_XX.json` | planned |
