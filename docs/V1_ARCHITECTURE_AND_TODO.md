# VIrage x BenchFlight — `dev-v1` Architecture & v1.0 TODO

Consolidation guide for **Enzo** (VIrage) and **FiXaFAiL** (BenchFlight),
tracking what is already merged and wired on `dev-v1` and the exact issue
checklist to ship **v1.0** (Discussion #33).

---

## 1. What Is Already Merged & Wired on `dev-v1`

### Repository, History & Licensing
- **Preserved dual histories**: both `VIrage` and `BenchFlight` git histories
  are merged cleanly without squashing attribution.
- **License layout**:
  - `LICENSE` (GPL-3.0-or-later): workspace crates (`crates/model`,
    `crates/sys`, `crates/asi`, `crates/gui`) and BenchFlight tooling.
  - `LICENSE-VIRAGE` (MIT): `crates/virage` and the Python runner (`virage/`,
    `package.py`, `pyproject.toml`, `CREDITS.md`).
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
| `crates/model` | `benchflight-model` | Routes, INI, statistics, stutter/cold-cache analysis, settings/comparability seal, verifier, offline `report.html` | Windows + Linux |
| `crates/sys` | `benchflight-sys` | System32-only DLL loader (`system_dll_path`, `system_library`), QPC clock (`qpc_frequency`, `qpc_now`, `qpc_ticks_to_ns`, `qpc_now_ns`), privacy-preserving PDH/Win32 background sampler (`Sampler`, `HostSampler`, `gpu_split_excluding`) | Windows |
| `crates/asi` | `benchflight-asi` | Port-independent in-game benchmark DLL (`BenchFlight.asi`) with `interactive` default feature vs `--no-default-features` headless build | Windows |
| `crates/gui` | `benchflight-gui` | Companion CLI `BenchFlightRunner` (`verify`, `report`, `check-ini`, `check-idle`) | Windows + Linux |
| `crates/virage` | `virage` | VIrage v0.7 in-game DLL (`virage.dll`: boot patches, script tick, multi-pass flyover, present capture, process stats, scout) | Windows |

### Core v1.0 Architectural Seams Wired on `dev-v1`
- **Headless vs. interactive feature builds (`crates/asi`)**:
  - Default (`interactive` feature): full Win32 click-through layered status
    overlay + hotkey loop.
  - Headless (`--no-default-features`): zero `user32.dll` and zero `gdi32.dll`
    imports, enforced in PE header verification by `tools\package.ps1 -Headless`
    (output: `dist\BenchFlight-<version>-headless\`).
- **Unified port entry points & `BootPatcher` slot**:
  - `BenchFlight.asi` exports exactly `DllMain`, `InitializeASI`,
    `kelvaroq_on_title_mapped`, and `victory_on_title_mapped` (verified by
    `tools\package.ps1`).
  - `BootPatcher` trait/slot provides the clean insertion point for early
    mapped-title boot-skip patches before the title's code executes.
- **6-DOF / multi-pass engine abstractions**:
  - `PoseSource` and `ScenarioPass` traits decouple the flight engine from
    fixed 3-DOF single-pass splines so arc-length `.flight` routes, camera-path
    6-DOF tracks, static-camera routes, and multi-pass sessions share one
    deterministic measurement loop.
- **Monotonic `qpc_ns` collector window**:
  - `benchflight-sys` provides `u128` QPC-to-nanosecond conversion matching
    `docs/collectors.md` (`[capture_start_qpc_ns, capture_end_qpc_ns)`), letting
    external probes write `metrics/<collector>.jsonl` aligned with in-game
    frame captures.
- **Native privacy-preserving host load checker (`BenchFlightRunner check-idle`)**:
  - Backed by `benchflight_sys::background::HostSampler` (System32-only
    `pdh.dll`, `K32EnumProcesses`, `GetSystemTimes`/`GetProcessTimes`,
    `GlobalMemoryStatusEx`, multi-PID `--exclude-pid` with
    `PROCESS_QUERY_LIMITED_INFORMATION`, invalid PDH counter filtering).
  - Emits numeric-only JSON (`benchflight.idle`) or continuous JSONL
    (`--stream`, `benchflight.idle.sample`) with exit codes `0` (idle / clean
    stream exit), `1` (busy / timeout), and `2` (usage / fatal counter error).
- **Unified CI (`.github/workflows/ci.yml`)**:
  - `rust-windows` (`windows-2022`): workspace tests, `--no-default-features`
    tests, strict clippy (`-D warnings`) on both feature sets, `tools\package.ps1`
    (default + `-Headless`), and `BenchFlightRunner.exe check-ini`.
  - `rust-headless-linux` (`ubuntu-24.04`): cross-platform tests + clippy for
    `benchflight-model` and `benchflight-gui`.
  - `python-test`, `package` (preserving the `package` artifact contract for
    `release.yml`), and `check-package` (`windows-2025`), with `workflow_call`
    preserved on `[main, dev, dev-v1]`.

---

## 2. v1.0 Issue Checklist (Discussion #33)

### Enzo — Runner, Tracks, Boot Patches, Collectors & Packaging
- [ ] **E1 · Replace `sample-load.ps1` with `BenchFlightRunner check-idle --stream`**:
  Update `LoadMonitor` in `virage/record.py` to consume `benchflight.idle.sample`
  JSONL from `BenchFlightRunner check-idle --stream --timeout 0 --exclude-pid <pid>`
  (removing PowerShell startup latency and process-name enumeration while
  preserving `host_busy` / `contaminated` exit contracts and tests).
- [ ] **E2 · Port VIrage boot-skip patches into `BootPatcher`**:
  Adapt `crates/virage/src/boot.rs` (direct world boot, startup/prologue skip,
  save-write suppression) to implement `benchflight-asi`'s `BootPatcher` slot
  triggered via `victory_on_title_mapped` / `kelvaroq_on_title_mapped` (plus
  safe load-time fallback when a port makes no mapped-title call).
- [ ] **E3 · Multi-pass TOML track & camera-path adapter**:
  Connect `tracks/*.toml` (`virage-reference.toml` and `camera_path_csv`
  records) to the `ScenarioPass` / `PoseSource` runtime contract so both
  `.toml` tracks and `.flight` routes execute through one engine.
- [ ] **E4 · External collector pipeline (`BENCHMARK_METRICS_DIR`)**:
  Ensure every unified run exports `BENCHMARK_METRICS_DIR`, records
  `capture_start_qpc_ns` / `capture_end_qpc_ns` per pass and overall, and
  preserves raw `metrics/<collector>.jsonl` files per `docs/collectors.md`.
- [ ] **E5 · Unified Python/wheel/zip packaging**:
  Integrate `BenchFlightRunner.exe` and the converged in-game DLL into
  `prepare_tools.py`, `package.py`, `pyproject.toml`, and `tests/check_package.py`
  without breaking `release.yml` or `uvx virage-bench`.

### FiXaFAiL — In-Game Engine, Model/Verifier, Telemetry & Reports
- [ ] **F1 · Live-game verification of `dev-v1` builds & entry points**:
  Validate `BenchFlight.asi` (both default interactive and `--no-default-features`
  headless builds) across ports (`Legend`, `Victory`, `Kelvaroq`, `MiniXS`),
  confirming `*_on_title_mapped`, overlay `on` vs `between_runs`, and zero
  DXGI/D3D12 hook interference.
- [ ] **F2 · Complete 6-DOF camera-only & static-camera `PoseSource` runtime**:
  Wire camera-only flight (`motion = "camera"`), static-camera benchmarks
  (`static_gpu_30s.flight`), and F8 pinned weather/time (`night_fog_60s.flight`
  with verified `am_fog` and blend/wetness locks) on top of `PoseSource` /
  `ScenarioPass`.
- [ ] **F3 · Multi-pass & collector support in `benchflight-model` & `report.html`**:
  Extend `verify`, `series`, and offline `html` rendering to summarize
  multi-pass runs and optional `metrics/*.jsonl` collector series while keeping
  the existing CSV/JSON/SHA-256 verification and settings-fingerprint seals
  intact.
- [ ] **F4 · Upscaler detection (F9) & post-run verification snapshots (F6.5)**:
  Record loaded upscaler runtimes inside the title's own process (fixed module
  names only, privacy-test compliant) and implement non-invasive post-run proof
  snapshots.
- [ ] **F5 · Companion runner UX (F3)**:
  Build port profiles, non-destructive mod installation with INI backup,
  fresh-process-per-run & prewarm-restart orchestration, and one-click compare
  reports on top of `BenchFlightRunner`.

### Joint (Enzo + FiXaFAiL) — v1.0 Contract & Release Gate
- [ ] **J1 · Unified v1.0 result schema & exit-code contract**:
  Reconcile VIrage `run.json` (`passes[]`, `capture_*_qpc_ns`, `failure.code`,
  `docs/failures.md` exit codes) and BenchFlight `run_NN.json` /
  `series_summary.json` (`integrity`, `background`, `frame_generation`,
  `settings` seal) into a single documented v1.0 schema with verifier coverage.
- [ ] **J2 · Single in-game DLL convergence**:
  Retire duplicate hook/flight/stats logic once `BootPatcher`, `ScenarioPass`,
  `PoseSource`, and `stats` collectors live cleanly in one converged DLL,
  preserving privacy-by-construction across every crate.
- [ ] **J3 · Licensing & release compliance audit**:
  Confirm final v1.0 license notices (`LICENSE`, `LICENSE-VIRAGE`, `CREDITS.md`,
  `SOURCE.txt`, `SHA256SUMS`), binary privacy scan (no local paths or usernames),
  and PE import/export gates for both interactive and headless distributions.
- [ ] **J4 · End-to-end live-game acceptance gate**:
  Run full `virage-reference` and `city_60s.flight` A/B validation (interactive,
  `between_runs`, and headless) on real hardware and verify every artifact with
  `BenchFlightRunner verify` and `tests/check_package.py` before tagging `v1.0.0`.

---

## 3. Local Verification Commands

Run on Windows (x64 MSVC, Rust 1.88+, `uv`):

```powershell
cargo test --workspace --locked
cargo test -p benchflight-asi --no-default-features --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p benchflight-asi --no-default-features --all-targets --locked -- -D warnings
powershell -ExecutionPolicy Bypass -File tools\package.ps1
powershell -ExecutionPolicy Bypass -File tools\package.ps1 -Headless
uv run --locked ruff check
uv run --locked ruff format --check
uv run --locked pytest
```

Run on Linux (cross-platform headless crates):

```bash
cargo test -p benchflight-model -p benchflight-gui --locked
cargo clippy -p benchflight-model -p benchflight-gui --all-targets --locked -- -D warnings
```
