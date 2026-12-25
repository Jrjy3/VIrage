# VIrage x BenchFlight — `dev-v1` Architecture & v1.0 TODO

Consolidation guide for **Enzo** (VIrage) and **FiXaFAiL** (BenchFlight),
tracking what is already merged and wired on `dev-v1` and the exact issue
checklist to ship **v1.0** (Discussion #33).

---

## 1. What Is Already Merged & Built on `dev-v1`

### Repository, History & Licensing
- **Preserved dual histories**: both `VIrage` and `BenchFlight` git histories
  are merged cleanly without squashing attribution.
- **Unified license (`GPL-3.0-or-later`)**:
  - Single root `LICENSE` (GNU GPL v3.0-or-later) across the entire workspace
    and Python orchestrator (with third-party MIT/CC-BY-4.0 attributions
    preserved in `CREDITS.md` and `packaging/`), as agreed in Discussion #33.
- **Post-merge fixes landed**:
  - `crates/virage/src/title.rs`: test module placed at end of file
    (`clippy::items_after_test_module` clean).
  - `crates/virage/src/stats.rs`: thread counting uses Toolhelp thread
    snapshots (`TH32CS_SNAPTHREAD`) with zero process-name APIs, passing
    BenchFlight's workspace-wide privacy test (`crates/asi/src/privacy.rs`).
  - `virage/record.py`: `DEFAULT_TOOLS` checks `(ROOT / "tools/virage.dll").is_file()`
    so BenchFlight's `tools/` scripts never shadow `local/tools/`.
  - `pyproject.toml`: ruff excludes `target`, `dist`, `ports`, and `BenchFlight`.

### Unified 5-Crate Rust Workspace (`edition = "2024"`, MSRV `1.88`)
| Crate | Package | Role | Platforms |
| --- | --- | --- | --- |
| `crates/model` | `virage-model` | Routes, INI, statistics, stutter/cold-cache analysis, settings/comparability seal, verifier, offline `report.html` | Windows + Linux |
| `crates/sys` | `virage-sys` | System32-only DLL loader (`system_dll_path`, `system_library`), QPC clock (`qpc_frequency`, `qpc_now`, `qpc_ticks_to_ns`, `qpc_now_ns`), privacy-preserving PDH/Win32 background sampler (`Sampler`, `HostSampler`, `gpu_split_excluding`) | Windows |
| `crates/asi` | `virage-asi` | Port-independent in-game benchmark DLL (`VIrage.asi` / `virage.dll`) with `interactive` default feature vs `--no-default-features` headless build | Windows |
| `crates/gui` | `virage-gui` | Companion CLI `VIrage-App` (`verify`, `report`, `check-ini`, `check-idle`) | Windows + Linux |
| ~~`crates/virage`~~ | ~~`virage`~~ | Removed in v1.0 (#45): the unified DLL (`crates/asi`) does its work; the route scout returns in v1.1 (#106) | |

### Core v1.0 Architectural Seams Built on `dev-v1`
- **Headless vs. interactive feature builds (`crates/asi`)**:
  - Default (`interactive` feature): full Win32 click-through layered status
    overlay + hotkey loop, shipped with `VIrage.ini`.
  - Headless (`--no-default-features`): zero `user32.dll` and zero `gdi32.dll`
    imports, enforced in PE import verification by `tools\package.ps1 -Headless`
    (output: `dist\virage-v<version>-headless-win-x64\`), shipped with
    `VIrage.headless.ini` (`auto_start = true`, `exit_after_run = true`,
    `overlay = off`, `beep = false`, validated by `check-ini` in CI).
- **Unified port entry points & `BootPatcher` extension slot**:
  - `VIrage.asi` exports the named PE entry points `DllMain`,
    `InitializeASI`, `virage_on_title_mapped`, `virage_expect_title_mapped`,
    `virage_register_pre_exit`, `kelvaroq_on_title_mapped`, and
    `victory_on_title_mapped` (verified by `tools\package.ps1`).
  - Unattended exit-after-run sessions register VIrage direct boot through
    `BootPatcher`. Only the mapped callback can install these patches.
    Live validation of the resulting world and script state remains pending.
- **6-DOF / multi-pass engine abstractions (not yet wired in production worker)**:
  - `PoseSource`, `ScenarioPass`, and `ScenarioPlan` exist in `crates/model`
    with unit-tested engine delegation in `crates/asi/src/engine.rs`.
  - Production `worker.rs` currently still passes `pass: None` for `.flight`
    routes; connecting `tracks/*.toml` and camera-only/multi-pass execution is
    tracked in E3 and F2.
- **Monotonic `qpc_ns` collector window**:
  - `virage-sys` and `virage-model` provide 128-bit QPC-to-nanosecond
    conversion and strict run/verifier checks under `run.*`.
  - Reconciling the engine's `(measure_start_qpc, measure_end_qpc]` frame
    interval with `docs/collectors.md`'s `[capture_start_qpc_ns,
    capture_end_qpc_ns)` point-sample convention and `passes[]` structure is
    tracked in E4 / J1.
- **Native privacy-preserving host load checker (`VIrage-App check-idle`)**:
  - Backed by `virage_sys::background::HostSampler` (System32-only
    `pdh.dll`, `K32EnumProcesses`, `GetSystemTimes`/`GetProcessTimes`,
    `GlobalMemoryStatusEx`, multi-PID `--exclude-pid` with
    `PROCESS_QUERY_LIMITED_INFORMATION`, invalid PDH counter filtering).
  - `--game-pid` leaves the game out as well and, once it uses a GPU, judges
    only the load on that GPU (#122); the other GPUs' load is reported beside it.
    It also takes Windows' own `System`, `Memory Compression` and `dwm` load out
    of the CPU total (#47) and reports it; only these three fixed PDH instances
    are read.
  - Emits numeric-only JSON (`virage.idle`) or continuous JSONL
    (`--stream`, `virage.idle.sample`, with legacy `benchflight.idle*` accepted
    across 1.x); dynamic PID exclusion lifecycle
    and field/exit-code alignment with `virage/record.py`'s `LoadMonitor` are
    tracked in E1 / J1.
- **Unified CI (`.github/workflows/ci.yml`)**:
  - `rust-windows` (`windows-2022`): workspace tests, `--no-default-features`
    tests, strict clippy (`-D warnings`) on both feature sets, `tools\package.ps1`
    (default + `-Headless`), and `VIrage-App.exe check-ini` on both
    default and headless packages.
  - `rust-headless-linux` (`ubuntu-24.04`): host-independent cross-platform
    tests + clippy for `virage-model` and `virage-gui`.
  - `python-test`, `package` (preserving the `package` artifact contract for
    `release.yml`), and `check-package` (`windows-2025`), with `workflow_call`
    preserved on `[main, dev, dev-v1]`.

---

## 2. v1.0 Issue Checklist (Discussion #33)

### Enzo — Runner, Tracks, Boot Patches, Collectors & Packaging
- [x] **E1 · Replace `sample-load.ps1` with `VIrage-App check-idle --stream`**:
  Design the two-phase PID exclusion lifecycle (preflight before `game.pid`
  exists + runtime exclusion after launch), align fields/exit codes with
  `LoadMonitor` in `virage/record.py`, and retire `sample-load.ps1` (also
  eliminating foreign process names currently logged in `load.jsonl`'s
  `top_cpu`).
- [ ] **E2 · Port VIrage boot-skip patches into `BootPatcher`**:
  Adapt `crates/virage/src/boot.rs` (direct world boot, startup/prologue skip,
  save-write suppression) to implement `virage-asi`'s `BootPatcher` slot
  triggered via `victory_on_title_mapped` / `kelvaroq_on_title_mapped`:
  - Fix the `XBOX_WORKER` live-patch return-address shift (`0x28D1F49..0x28D1F58`
    16-byte layout keeping `call 0x144DD1900` intact) and disallow call-shifting
    rollbacks without quiescence.
  - Add a dedicated seam primitive for `START_SCRIPT_SLOT` (`0x6C32278`: either
    patching writer site `0x29DEF1C` or an explicit deferred-slot primitive).
  - Bind process-permanent boot patches strictly to unattended exit-after-run
    sessions (never altering interactive user gameplay sessions) and validate
    `story000`/fade/HUD interaction live.
- [ ] **E3 · Multi-pass TOML track & camera-path adapter**:
  Connect `tracks/*.toml` (`virage-reference.toml`, `camera_nudge_s`,
  `camera_path_csv`) to the `ScenarioPass` / `PoseSource` runtime contract in
  `worker.rs`, add backend capability checks for traffic/ped density, validate
  `EnvSchedule` ordering at construction, and define versioned roll/FOV
  semantics.
- [x] **E4 · External collector pipeline (`BENCHMARK_METRICS_DIR`)**:
  Ensure every unified run exports `BENCHMARK_METRICS_DIR`, records
  `capture_start_qpc_ns` / `capture_end_qpc_ns` per pass and overall, aligns
  boundary conventions with `docs/collectors.md`, and preserves raw
  `metrics/<collector>.jsonl` files.
- [x] **E5 · Unified Python/wheel/zip packaging**:
  Integrate `VIrage-App.exe` and the converged in-game DLL into
  `prepare_tools.py`, `package.py`, `pyproject.toml`, `release.yml`, and
  `tests/check_package.py` without breaking `uvx virage-bench`.

### FiXaFAiL — In-Game Engine, Model/Verifier, Telemetry & Reports
- [ ] **F1 · Live-game verification & hook/lifecycle hardening**:
  Validate `BenchFlight.asi` (default interactive and `--no-default-features`
  headless builds) across ports (`Legend`, `Victory`, `Kelvaroq`, `MiniXS`),
  confirming `*_on_title_mapped`, overlay `on` vs `between_runs`, and zero
  DXGI/D3D12 hook interference; harden `hook.rs` (fail-closed thread
  suspension, full-thunk unwind table, mandatory `VirtualProtect` restore),
  remove `DLL_PROCESS_DETACH` I/O, require pin before worker start, and make
  `Title::threads()` / `player` vehicle state tri-state (`Complete | Partial |
  Unavailable` and `OnFoot | Seated | Unknown`) plus `script_faulted` wakeup.
- [ ] **F2 · Complete 6-DOF camera-only & static-camera `PoseSource` runtime + full weather restore**:
  Wire camera-only flight (`motion = "camera"`), static-camera benchmarks
  (`static_gpu_30s.flight`), and F8 pinned weather/time (`night_fog_60s.flight`)
  on top of `PoseSource` / `ScenarioPass`, and extend `WeatherState` restore
  to cover the full binary weather transition fields (`0x14AB461AC..C8`) or
  refuse locking over an active transition.
- [ ] **F3 · Multi-pass, verifier exit-contract & collector support in `virage-model` & `report.html`**:
  Extend `verify`, `series`, and offline `html` rendering to summarize
  multi-pass runs and optional `metrics/*.jsonl` collector series, wire
  schema/verifier failures into the run exit contract, derive cumulative
  `elapsed_ms` directly from `current_qpc - start_qpc` before rounding, and
  export `story_intro` cleanly in `html.rs` / comparability gates.
- [ ] **F4 · Upscaler detection (F9) & post-run verification snapshots (F6.5)**:
  Record loaded upscaler runtimes inside the title's own process (fixed module
  names only, privacy-test compliant) and implement non-invasive post-run proof
  snapshots.
- [ ] **F5 · Companion runner UX (F3)**:
  Build port profiles, non-destructive mod installation with INI backup,
  fresh-process-per-run & prewarm-restart orchestration, and one-click compare
  reports on top of `VIrage-App`.

### Joint (Enzo + FiXaFAiL) — v1.0 Contract & Release Gate
- [ ] **J1 · Unified v1.0 result schema & exit-code contract**:
  Reconcile VIrage `run.json` (`passes[]`, `capture_*_qpc_ns`, `failure.code`,
  `docs/failures.md` exit codes) and BenchFlight `run_NN.json` /
  `series_summary.json` (`integrity`, `background`, `frame_generation`,
  `settings` seal, exit codes `0/2/3`, QPC interval boundaries, JSON >2^53
  integer precision, schema strictness matching validator) into a single
  documented v1.0 schema with verifier coverage.
- [ ] **J2 · Single in-game DLL convergence**:
  Retire duplicate hook/flight/stats logic (and `crates/virage`'s RWX/loader-lock/no-pin
  code paths, plus unify `windows-sys` workspace dependency) once `BootPatcher`,
  `ScenarioPass`, `PoseSource`, and `stats` collectors live cleanly in one
  converged DLL, preserving privacy-by-construction across every crate.
- [ ] **J3 · Release & PE/provenance compliance gate**:
  Harden `tools/package.ps1` PE verification (COFF `Machine`, full Export
  Address Table including ordinals, case-sensitive export comparison, strict
  raw vs virtual bounds, runner import contract), publish BenchFlight dists in
  `release.yml`, and verify binary privacy scans for both interactive and
  headless distributions.
- [ ] **J4 · End-to-end live-game acceptance gate**:
  Run full `virage-reference` and `city_60s.flight` A/B validation (interactive,
  `between_runs`, and headless) on real hardware and verify every artifact with
  `VIrage-App verify` and `tests/check_package.py` before tagging `v1.0.0`.

---

## 3. Local Verification Commands

Run on Windows (x64 MSVC, Rust 1.88+, `uv`):

```powershell
cargo test --workspace --locked
cargo test -p virage-asi --no-default-features --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p virage-asi --no-default-features --all-targets --locked -- -D warnings
powershell -ExecutionPolicy Bypass -File tools\package.ps1
powershell -ExecutionPolicy Bypass -File tools\package.ps1 -Headless
uv run --locked ruff check
uv run --locked ruff format --check
uv run --locked pytest
```

Run on Linux (cross-platform headless crates):

```bash
cargo test -p virage-model -p virage-gui --locked
cargo clippy -p virage-model -p virage-gui --all-targets --locked -- -D warnings
```
