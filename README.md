<h1 align="center">VIrage v1.0 (dev-v1) — VIrage × BenchFlight</h1>
<p align="center"><img src="assets/brand/virage-wordmark.png" alt="VIrage" width="520"></p>
<p align="center">
  <img src="assets/bench/fast-road.gif" alt="The camera drives the fast road at 150 km/h" width="49%">
  <img src="assets/bench/jason-house.gif" alt="The camera walks through Jason's house" width="49%">
</p>
<p align="center"><sub>Two zones of the <a href="tracks/virage-reference.toml">reference track</a>: the fast road at 150 and 220 km/h and a walk through Jason's house, both replayed the same way on every run.</sub></p>
<p align="center"><strong>One fair, reproducible in-game benchmark across every compatibility layer — no terminal, no Python, and no save files needed.</strong></p>

> **Branch note (`dev-v1`):** This is the unified **VIrage v1.0** branch consolidating [VIrage](docs/VIRAGE.md) and BenchFlight. The v1.0 rename ([#49](https://github.com/VIrage-bench/VIrage/issues/49)) and UI/report redesign ([#96](https://github.com/VIrage-bench/VIrage/issues/96)) are complete: player files (`VIrage.asi`, `VIrage.ini`, `VIrage\`), environment overrides (`VIRAGE_*`), document schemas (`virage.*`, version `1.0.0`), overlay, companion app, and `report.html` all use VIrage naming, while legacy `BenchFlight.*` / `BENCHFLIGHT_*` / `benchflight.*` files and documents stay accepted across 1.x.

---

## Quick Start for Players (Install & Run — No Terminal Needed)

You do **not** need Cargo, Rust, Python, Git, or PowerShell. Everything works through a normal Windows app.

### 1. Download
1. Open the [Releases page](https://github.com/VIrage-bench/VIrage/releases) *(or download the latest `package` artifact from GitHub Actions while `dev-v1` is in pre-release)*.
2. Download the bundle that includes **`VIrage-App.exe` and `mods\VIrage.asi`** so one-click install works in Step 4:
   - **`virage-v<version>-headless-win-x64.zip`** — ready-to-use automated bundle (`VIrage-App.exe`, `mods\VIrage.asi`, `mods\VIrage.ini`, and `mods\routes\`; starts automatically and exits after the run, without F6 or the live overlay).
   - *(The interactive **F6 + live overlay** `VIrage.asi` is not part of the v1.0.0 downloads; it is planned for v1.0.1, see [#145](https://github.com/VIrage-bench/VIrage/issues/145). Until then you can build `dist\VIrage-<version>\` yourself with `tools\package.ps1`, see [Building from Source](#building-from-source). If you instead want the command-line multi-zone track runner `virage.exe`, grab `virage-v<version>-win-x64.zip` — see [docs/usage.md](docs/usage.md).)*

### 2. Unpack (and where to put it)
1. Right-click the ZIP file → **Extract All…**
2. Extract it into **any normal folder on your PC** — for example `C:\VIrage`, `D:\VIrage`, or a folder on your Desktop.
   - **Do NOT extract it into your game folder** (keep your game files untouched).
   - Keep all extracted files together in that folder (`VIrage-App.exe`, `mods\`, etc.).

### 3. Open the App
1. Open the extracted folder and double-click **`VIrage-App.exe`**.
   - *Windows SmartScreen notice:* Because this is an unsigned open-source tool, Windows may show *"Windows protected your PC"*. Click **More info** → **Run anyway**.
2. The native Windows Companion App opens in **Simple** mode (a clean 4-step workflow: Setup → Install → Run → Result, Dark mode by default with Light toggle in the header, and **`?`** help icons next to settings and metrics). Switch to **Advanced** in the header anytime for multi-profile management, the Benchmark Queue, live A/B settings diff, the Excel/CSV comparison table, and About/Credits.

### 4. Install the Mod (one click)
1. In the **Profiles** tab, select:
   - your port's **`.exe`** (for example `kelvaroq.exe`, `vodka.exe`, `victory.exe`, or `Legend.exe`), and
   - your port's **`mods\`** folder.
2. Click **`Install / Update Mod + Routes + INI`**.

*Safe by design:* the app refuses to write into your game folder, backs up any existing `VIrage.ini`, and preserves custom/edited routes and hand-edited `VIrage.ini` files when you uninstall later.

### 5. Start a Benchmark
Don't touch mouse or keyboard while the flight is running:

- **Option A — Launch straight from the app:**
  1. Open the **Benchmark** tab, choose a route (default: 60-second city flight) and preset, and click **`Start Benchmark Series`** — or queue several runs in the **Benchmark Queue** panel using **`Add to Queue`** and **`Run Queue`**.
  2. *(Optional: the app waits until your PC is idle so background programs don't ruin your FPS.)*
- **Option B — Start inside the game with F6** *(not in the v1.0.0 downloads: only with an interactive `VIrage.asi` you built yourself, planned for v1.0.1)*:
  1. Start your port normally and load into the game world (standing on foot, not in a car, no menu open).
  2. Press **F6** (change the key anytime in the app or `VIrage.ini`).
  3. Wait ~10 s for warm-up, then let the 60 s flight finish (short beeps mark start and end).
  4. Press **F6** again anytime to cancel — your character, camera, time of day, and weather are put back automatically.

### 6. View Your Results (or Uninstall)
- **Results:** Open the **Results** tab, select one or more run folders, and click **`Build & Open report.html (N)`** (or double-click `mods\VIrage\results\<date>_<route>\report.html`) to view FPS graphs, 1% and 0.1% lows, your Settings Seal, A/B comparisons, and the side-by-side Excel/CSV comparison table.
- **Uninstall cleanly:** Open the **Profiles** tab in **`VIrage-App.exe`** and click **`Uninstall Mod`** — it removes only the benchmark files, restores your original `VIrage.ini` backup (or preserves an edited `VIrage.ini` if no backup exists), and leaves your custom/edited routes untouched.

<details>
<summary><strong>Manual install / uninstall (without opening the Companion App)</strong></summary>

1. Open the extracted ZIP's `mods\` folder and copy `VIrage.asi`, `VIrage.ini`, and the `routes\` folder into your port's `mods\` folder.
2. Start the game. The benchmark starts by itself about 10 seconds after the world is live, and the game closes when the results are written. *(With an interactive build you made yourself: load into the world on foot and press **F6**.)*
3. Results are saved in `mods\VIrage\results\<timestamp>_<route>\` — double-click `report.html` inside that folder.
4. To uninstall manually, delete `VIrage.asi`, `VIrage.ini`, `routes\`, and `VIrage\` from your port's `mods\` folder.

</details>

---

## Which ports work

VIrage works on Windows 10/11 x64 with title build **1.0.2.1** (`game_scarlett_master.exe`) across compatibility layers — without modifying game files:

| Port | Status on `dev-v1` | Direct boot (no save needed) |
|---|---|---|
| **Kelvaroq** | Actively live-validated | Yes (`kelvaroq_on_title_mapped`) |
| **VODKA** | Actively live-validated | Yes (automatic one-shot entry gate, no save files written) |
| **Victory** | Supported (no longer actively tested) | Yes (`victory_on_title_mapped`) |
| **Legend** | Interactive F6, which is not in the v1.0.0 downloads (no longer actively tested) | Save-based interactive mode |
| **Other 1.0.2.1 ports** | Supported via `mods\` or `*_LOAD_DLLS` | Automatic entry gate or save-based fallback |

> **Tip for first-time interactive runs (F6, not in the v1.0.0 downloads):** If you launch into a brand-new save interactively (without unattended Direct Boot), finish the opening story intro before benchmarking — the intro renders a much lighter scene and can interrupt the flight. Every run records whether the intro was active so results can't be mixed up accidentally.

---

## What you see in your results

### Included routes
- **`city_60s.flight`** (default): 60-second city flight carrying the player along for realistic world streaming.
- **`city_30s_smoke.flight`**: quick 30-second check.
- **`city_60s_camera.flight`** / **`city_60s_reverse.flight`** / **`city_brickell_50kmh_60s.flight`**: camera-only, reverse, and street-speed city routes.
- **`night_fog_60s.flight`** / **`static_gpu_30s.flight`**: night/fog lighting load and fixed-camera GPU stress test.
- Multi-zone **VIrage TOML tracks** (`tracks/`): see [docs/scenarios.md](docs/scenarios.md).

### Live status overlay
*Interactive build only: not in the v1.0.0 downloads, planned for v1.0.1 together with F6.*

A small, click-through panel at the top right of the game window shows progress, warm-up, warnings, and where results were saved. It is a separate Win32 window (never drawn into the game's frames or hooked into D3D12/DXGI).

Set **`overlay`** in the Companion App (or `VIrage.ini` / `VIRAGE_OVERLAY`):
- `on` (default): shown whenever the game window is in front.
- `between_runs`: hidden during measurement and 2 s before it (**recommended for published results**, since any overlay window can change Windows DWM composition).
- `off`: never shown.

### Standard presets and the Settings Seal
VIrage reads the game's real in-memory settings at the start and end of every run (never changes or saves them) and stamps every result with a short **`cfg#`** fingerprint and seal:

| Preset | Output | Base profile | Requirements |
|---|---|---|---|
| `custom` (default) | any | any | `CUSTOM / UNRANKED` |
| `1080p-standard` | 1920×1080 | Series S | Motion Blur off, Frame Generation off, valid prewarm run, no mid-run changes |
| `1440p-high` | 2560×1440 | Series X | Motion Blur off, Frame Generation off, valid prewarm run, no mid-run changes |

When comparing two runs in `report.html` or the Companion App, identical settings show **`FAIR MATCH (Identical Settings)`**, while any difference lists **`SETTINGS MISMATCH`** with the exact changed options.

### Frame Generation & Upscalers
- **Native FPS vs. Frame Generation:** `native_engine_fps` counts only the game's real engine frames. Frame Generation (`FG:Off`, `FG:x2`, `FG:x3`) is detected passively via Windows DXGI ETW without hooking graphics APIs.
  - *If you see `FG:?` (`unavailable`):* add your Windows user to the **"Performance Log Users"** group (then sign out and back in) so Windows allows reading DXGI ETW events without running as administrator.
- **Upscaler modules:** Automatically detects loaded DLSS / DLSS-G / DLSS-RR / FSR / XeSS DLLs from a fixed whitelist (without scanning unrelated processes).

### Privacy
Results never contain your Windows username, names of other running apps, window titles, or personal file paths. Background load is recorded as **numbers only**, and the verifier fails any document that still contains an absolute path.

---

## Technical Reference, CLI & Developers

Everything below is for power users, automated benchmark labs, port developers, and contributors building from source.

### Output files & what is measured

Results are written to `mods\VIrage\results\<YYYYMMDD-hhmmssZ>_<route>[_<label>]\` (or the folder passed in `VIRAGE_SERIES_DIR`). With `measured_runs >= 2`, one prewarm run (`prewarm.*`) runs first to warm caches and is excluded from averages. The session log is `mods\VIrage\VIrage.log` (rotated to `.log.1` above 4 MiB).

| File | Content |
|---|---|
| `run_01.csv` | One row per measured frame (`frame_idx, elapsed_ms, dt_ms, inst_fps, pos_x, pos_y, pos_z, sys_pause, live`) after `# key: value` headers |
| `run_01.json` | Full machine-readable run document: frame stats, memory telemetry, external `collectors` summaries, upscalers, frame generation, background load, 117-field game settings & seal, optional verification snapshots, system/driver info, route, validity, and SHA-256 integrity hashes ([schema](docs/schema/run.v1.schema.json)) |
| `run_01.txt` | Compact plain-text summary for copy-and-paste |
| `series_summary.json/.txt` | Mean, median, min/max, run-to-run spread, and comparability checks across all measured runs |
| `report.html` | Self-contained offline HTML report with frame-time graphs, percentile curves, settings diff, verifier badge, and downloadable PNG/SVG comparison card |
| `<route>.flight` | Exact copy of the route flown |

**Measured signals:**
- **Frame times:** average FPS, P50/P95/P99/P99.9 ms, percentile lows (`p99_fps`) and worst-frame averages (`low_1pct_avg_fps`) at 1% and 0.1%, adaptive stutter (time in frames > 2× local median), hitches > 50/100/250 ms, three worst spikes with timestamp and coordinates, and `suspected_cold_cache` flag.
- **Memory (every 0.5 s):** process VRAM, VRAM budget, shared GPU memory, working set, and commit size.
- **Background load (numbers only):** CPU, RAM, VRAM, and per-engine GPU contention of all other processes, process count (`K32EnumProcesses`), and `CLEAN` vs. `ELEVATED_BACKGROUND_LOAD`. The CPU load of Windows' own `System`, `Memory Compression` and `dwm` (desktop compositor) processes is recorded separately and does not decide the verdict.
- **Game settings (117 reflected fields):** graphics, advanced, and video blocks, base profile (`Series S` when `HKLM\...\OEM\ConsoleMode == 0x60`, otherwise `Series X`), applied output/render size, and scaling mode.
- **Optional verification snapshots (`proof_screenshots = true` / `VIRAGE_SNAPSHOTS=1`):** captures up to two downscaled 640×360 post-measurement PNGs via `PrintWindow` only when the game window is in the foreground (never records desktop/other windows; unavailable snapshots stay `[INFO]` and never invalidate a run).
- **System info:** Windows build, CPU, RAM, and every GPU with exact driver version.

### When a run is INVALID

A run that cannot be compared is marked `INVALID` with its exact reason (its numbers are still written for diagnosis). Short streaming stalls below `max_streaming_pause_ms` are normal: the route freezes while streaming, counts them in `streaming_pauses`, and keeps them in the CSV.

| Reason | Meaning |
|---|---|
| `paused` | a pause menu, the front end or a system pause stopped the world during the measurement |
| `engine_stall` | one frame took longer than 10 s, or no frame came for 15 s |
| `streaming_pause_too_long` | one streaming stall was longer than `max_streaming_pause_ms` (default 2000 ms) |
| `streaming_pause_strict` | any streaming stall while `strict_sys_pause = true` |
| `world_not_settled` | the warm-up did not end within the route's warm-up time plus 60 s (paused, streaming, or the player not in place) |
| `weather_not_applied` | the requested weather (INI or route) is not one of the title's weather types: the run ends in the warm-up instead of flying in changing weather |
| `world_not_live` | there was no live world to start in (menu, loading) within 120 s |
| `player_follow_failed` | the player could not be carried along (for example, they sit in a vehicle) |
| `player_follow_lost` | the player stopped following the camera during the measurement |
| `restore_failed` | the player could not be put back where the run started. If the player could not be teleported in time, their collision is switched back on as soon as they are on foot (VIrage retries for 600 script ticks) |
| `restore_not_confirmed` | the script thread never confirmed the restore |
| `clock_anomaly` | the engine's frame clock went backwards during the warm-up or the measurement |
| `frame_buffer_full` | the run recorded more frames than its buffer holds |
| `user_abort` | cancelled with the hotkey |
| `internal_error` | an internal error disabled a hook; see the `PANIC` line in the log |
| `unloaded` | the game unloaded VIrage or ended during the run |
| `previous_run_not_restored` | the run before was never restored, so no new run was started |
| `run_already_active` | a run was still active when this one should have started |
| `run_replaced` | another run replaced this one while it was flown |

### CLI, Automated Runs & Headless Mode

#### `VIrage-App.exe` CLI commands
Launching `VIrage-App.exe` with no arguments opens the Companion App GUI. Passing a subcommand runs it headlessly in the terminal (without the game):

```powershell
VIrage-App verify <run_NN.json | result folder>... [--official <sha256>]... [--restore-tolerance <m>]
VIrage-App report <result folder>... [--out <file>]
VIrage-App check-ini <VIrage.ini>
VIrage-App check-idle [--max-cpu <pct>] [--max-gpu <pct>] [--min-ram-mib <mib>] [--timeout <s>] [--exclude-pid <pid>] [--game-pid <pid>] [--stream]
VIrage-App resolve-track <track.toml> [--json]
```

- **`verify`**: checks every SHA-256 hash, recomputes all statistics and `inst_fps` from raw CSV, verifies route coverage (`route_path` / `route_complete`), checks FG/background/settings/INI rules/collectors/snapshots, validates whole series folder membership, and fails if any absolute path appears.
- **`report`**: verifies every run first and generates an offline comparison `report.html` with downloadable PNG/SVG cards.
- **`check-ini`**: validates a `VIrage.ini` and reports any unknown/invalid keys.
- **`check-idle`**: native PDH/Win32 host-idle gate (numbers only, zero process names; replaces legacy PowerShell load sampling). With `--game-pid` the game is left out, only the GPU it renders on counts, and Windows' own `System`, `Memory Compression` and `dwm` load is reported instead of counted.
- **`resolve-track`**: parses a VIrage `.toml` track, resolves its passes/checkpoints/environment schedule, and prints its canonical SHA-256 fingerprint (or structured `--json`).
- **Runner CLI exit codes:** `0` = pass / report written, `1` = verification or check failed, `2` = CLI usage error, `3` = runtime/I/O/counter error.

#### Automated harness mode & environment variables
For CI, benchmark labs, and launchers (especially with the **Headless package** `virage-v<version>-headless-win-x64.zip`, which drops all UI/GDI/User32 imports and ships `VIrage.headless.ini` with `auto_start = true` and `exit_after_run = true`), INI keys can be overridden via environment variables:

| Variable | INI key / meaning |
|---|---|
| `VIRAGE_AUTO=1` | `auto_start = true`: start automatically after `auto_start_delay_s` in a live world |
| `VIRAGE_EXIT=1` | `exit_after_run = true`: quit the game once the series is written |
| `VIRAGE_RUNS` | `measured_runs` (1–100; 0 allowed only with `VIRAGE_WARMUP_RUNS=1`) |
| `VIRAGE_WARMUP_RUNS` | `warmup_runs` (`auto`, 0, or 1) |
| `VIRAGE_BETWEEN_RUNS_PAUSE_S` | `between_runs_pause_s` (seconds between runs in one process) |
| `VIRAGE_ROUTE` | `route` (relative `.flight` or VIrage `.toml` track) |
| `VIRAGE_OUTPUT` | `output_dir` |
| `VIRAGE_LABEL` | `label` (e.g. `kelvaroq-0.3.1-fsr`) |
| `VIRAGE_PRESET` | `preset` (`custom`, `1080p-standard`, `1440p-high`) |
| `VIRAGE_OVERLAY` | `overlay` (`on`, `between_runs`, `off`) |
| `VIRAGE_SNAPSHOTS=1` | `proof_screenshots = true`: enable optional post-run foreground verification PNGs |
| `VIRAGE_STRICT_SYS_PAUSE=1` | `strict_sys_pause = true`: invalidate any run with a streaming pause |
| `VIRAGE_MAX_STREAMING_PAUSE_MS` | `max_streaming_pause_ms` (maximum tolerated single streaming pause in ms) |
| `VIRAGE_SERIES_DIR` | Shared absolute folder for multi-process series (one game process per run) |
| `VIRAGE_RUN_INDEX` | First measured run index for this process (1–9999) |
| `VIRAGE_SERIES_RUNS` | Total planned measured runs across the multi-process series (1–100) |
| `BENCHMARK_METRICS_DIR` | External collector JSONL directory (see [docs/collectors.md](docs/collectors.md)) |

*(Legacy `BENCHFLIGHT_*` names are still accepted as aliases across 1.x when the corresponding `VIRAGE_*` variable is unset, with one warning line in the DLL log.)*

**Story-introduction skip:** With `VIRAGE_AUTO=1` and `VIRAGE_EXIT=1` (and when Direct Boot did not already prevent it), the DLL ends `story000` and its companion script (`0x72E73A29`) through the title's own end-script entry once the world is visible, waits 25 clean script ticks, and records the outcome in every run document. Without `exit_after_run`, start-up scripts are left untouched.

**In-game harness exit codes (`exit_after_run = true`):**

| Code | Meaning |
|---|---|
| `0` | Every measured run is valid and all files passed self-verification |
| `21` | `run_invalid`: a measured run is invalid (including failed player restore), cancelled, or failed verification/write |
| `22` | `setup_failed`: could not start (route missing, build not verified, module not pinned, or hooks refused) |

See the full unified exit-code table (runner + DLL) in [docs/failures.md](docs/failures.md).

#### Python / `virage.exe` CLI orchestrator
For the Python CLI / PyPI package (`uvx virage-bench`) and multi-zone TOML track workflows, see [docs/VIRAGE.md](docs/VIRAGE.md) and [docs/usage.md](docs/usage.md).

### Integrity & Privacy Internals

Every run document seals five SHA-256 hashes: `mod_sha256`, `port_binary_sha256`, `route_sha256`, `csv_sha256`, and `report_sha256` (covering everything except free-text `notes`). The HTML report only displays `"verified against raw CSV & SHA-256"` when every run and series check passes; otherwise it clearly flags `NOT verified` and names each failure.

*Scope of integrity hashes:* Because the tool is open source with no secret signing keys, hashes prevent accidental edits, stale recalculated numbers, and mismatched files, and identify which build/port a result claims — they cannot stop a deliberate forgery that rewrites the CSV and recomputes all hashes.

*Privacy enforcement:* Paths in logs and error messages keep only the final filename (`<path>\VIrage.ini`), a unit privacy test fails if any Rust source references Win32 APIs returning process/window/user names, and `tools\package.ps1` scans every release binary in UTF-8 and UTF-16LE for builder paths and account names.

### For Port Developers

- **Clean loading:** Load `mods\VIrage.asi` via `*_LOAD_DLLS`, a mods folder, or `LoadLibraryW`:
  ```c
  wchar_t path[MAX_PATH];
  GetModuleFileNameW(NULL, path, MAX_PATH);
  wcscpy(wcsrchr(path, L'\\') + 1, L"mods\\VIrage.asi");
  LoadLibraryW(path);
  ```
- **Direct boot callbacks:** `VIrage.asi` exports `victory_on_title_mapped` and `kelvaroq_on_title_mapped` (32-byte `TitleInfo` ABI; `exe_path = NULL` supported) so ports can invoke direct boot after mapping/patching build 1.0.2.1 and before the title's first instruction. Ports without a callback (such as VODKA) are supported automatically via the one-shot entry gate ([docs/development.md](docs/development.md)).
- **Headless builds & one-click launcher integration:** Ship `virage-v<version>-headless-win-x64.zip` (zero UI/GDI/User32/DXGI/CRT DLL imports, verified by CI). External renderer/port telemetry plugs in via `BENCHMARK_METRICS_DIR` ([docs/collectors.md](docs/collectors.md)).
- **Safety:** `DllMain` only pins the module and starts a worker thread; hooks verify every target byte before patching, use W^X + SEH unwind tables, never hook DXGI/D3D12, never chain foreign hooks, and never use `CreateRemoteThread`.

---

## Building from Source

### Prerequisites

- **Windows 10/11 x64**
- **[Rust](https://rustup.rs/) 1.88+** (`x86_64-pc-windows-msvc` toolchain)
- **Visual Studio 2022 Build Tools** with **Desktop development with C++** (MSVC x64 linker & Windows SDK)
- Optional (for Python CLI / track tests): **[Git](https://git-scm.com/)** and **[uv](https://docs.astral.sh/uv/)**

### Build, test & package

```powershell
cargo test --workspace --locked
cargo test -p virage-asi --no-default-features --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p virage-asi --no-default-features --all-targets --locked -- -D warnings

# Build interactive release package -> dist\VIrage-<version>\
powershell -ExecutionPolicy Bypass -File tools\package.ps1

# Build headless release package -> dist\VIrage-<version>-headless\
powershell -ExecutionPolicy Bypass -File tools\package.ps1 -Headless
```

`tools\package.ps1` builds with the static C runtime, strips and scans binaries for build-machine paths/usernames, verifies PE imports and exports, and outputs `dist\VIrage-<version>[-headless]\` containing `mods\`, `VIrage-App.exe` (unless `-SkipRunner`), `LICENSE`, `THIRD_PARTY_LICENSES.txt`, `README.md`, `SOURCE.txt`, and `SHA256SUMS.txt`. **Always share packages built via `tools\package.ps1`** — a raw `cargo build --release` embeds local paths.

### Documentation Index

- [docs/VIRAGE.md](docs/VIRAGE.md) · [docs/usage.md](docs/usage.md) — Python / `virage.exe` runner & port options
- [docs/scenarios.md](docs/scenarios.md) — Tracks, passes, and route authoring
- [docs/results.md](docs/results.md) · [docs/failures.md](docs/failures.md) — Result formats, QPC windows, and unified exit codes
- [docs/collectors.md](docs/collectors.md) — External metric collector JSONL contract
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) · [docs/development.md](docs/development.md) — In-game engine internals & boot paths
- [docs/V1_ARCHITECTURE_AND_TODO.md](docs/V1_ARCHITECTURE_AND_TODO.md) · [docs/contributing.md](docs/contributing.md) · [docs/troubleshooting.md](docs/troubleshooting.md) — v1.0 roadmap, workflow & troubleshooting
- [docs/schema/run.v1.schema.json](docs/schema/run.v1.schema.json) — Machine-readable run document schema
- [CREDITS.md](CREDITS.md) — Contributors, origins, and third-party attributions

---

## Backup mirror on Radicle

VIrage's full Git history is mirrored on [Radicle](https://radicle.dev), a peer-to-peer code network. If this GitHub repository ever becomes unavailable, the code, all branches and all release tags stay available there.

- **Repository ID:** `rad:z3bSg6zb7w1REcpgmD8Uxxmaw3c9A`
- **Browse it:** <https://radicle.network/nodes/radicle.nvds.be/rad:z3bSg6zb7w1REcpgmD8Uxxmaw3c9A>
- **Clone it** (needs the [Radicle CLI](https://radicle.dev/install)): `rad clone rad:z3bSg6zb7w1REcpgmD8Uxxmaw3c9A`
- **Help keep it online:** `rad seed rad:z3bSg6zb7w1REcpgmD8Uxxmaw3c9A` on any machine running a Radicle node.

The mirror is updated from GitHub every 15 minutes. After each update, every branch and tag is checked against GitHub by its commit hash. Issues, pull requests and discussions are not part of the mirror.

---

## Legal notice

Copyright (C) 2026 The VIrage & BenchFlight contributors.

VIrage / BenchFlight is free software under the GNU General Public License, version 3 or (at your option) any later version. See [LICENSE](LICENSE). It comes with no warranty; use it at your own risk. The source code of every release is at <https://github.com/VIrage-bench/VIrage>, with a [backup mirror on Radicle](#backup-mirror-on-radicle).

This is an independent project. It is not affiliated with, endorsed by, or connected to the developer or publisher of the game, or to any of the compatibility layers it runs on. All trademarks belong to their owners.

This repository contains no game files, no game assets, no game data, and no proprietary SDKs. So that the mod can verify the exact build before it touches anything, `crates/asi/src/title.rs` records addresses, structure offsets and 29 byte sequences copied from the game executable (1322 bytes in total): the entries of the functions VIrage hooks or calls, two identity anchors, and excerpts of the settings manager's and the script scheduler's code from which unit tests prove every address and offset VIrage reads there. For unattended direct boot, `crates/asi/src/title/direct.rs` adds 11 expected byte sequences (196 bytes in total), including two padding ranges. The patcher checks the originals before changing code in memory and uses them for rollback. Unit tests keep both counts exact. VIrage needs a legally obtained copy of the game and a compatibility layer, neither of which is provided here.
