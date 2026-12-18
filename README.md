<h1 align="center">VIrage v1.0 (dev-v1) — VIrage × BenchFlight</h1>
<p align="center"><img src="assets/brand/virage-wordmark.png" alt="VIrage" width="520"></p>
<p align="center"><strong>Unified, reproducible in-game benchmark merging <a href="docs/VIRAGE.md">VIrage</a> and <a href="#benchflight">BenchFlight</a>.</strong></p>

> **Branch status (`dev-v1`):** This branch consolidates the Git histories and codebases of **VIrage** (`v0.7.0`, Python orchestrator, direct boot, multi-zone 6-DOF tracks, CI/CD) and **BenchFlight** (pure-Rust per-frame engine, W^X/SEH hooks, ETW frame-generation check, 117-field RAGE-9 settings reader, native privacy-preserving PDH monitor, offline verifier, Win32 overlay, and `report.html`).
>
> - **VIrage CLI & Track Documentation:** [docs/VIRAGE.md](docs/VIRAGE.md) · [docs/usage.md](docs/usage.md) · [docs/scenarios.md](docs/scenarios.md) · [docs/collectors.md](docs/collectors.md)
> - **v1.0 Architecture & Integration Plan:** [docs/V1_ARCHITECTURE_AND_TODO.md](docs/V1_ARCHITECTURE_AND_TODO.md) · [GitHub Discussion #33](https://github.com/VIrage-bench/VIrage/discussions/33)
> - **Credits & License:** [CREDITS.md](CREDITS.md) · [LICENSE](LICENSE) (GPL-3.0-or-later)

---
# BenchFlight

A deterministic city-flight benchmark for title build 1.0.2.1
(`game_scarlett_master.exe`), as one mod file that works the same on every
Xbox-Series-to-PC compatibility layer (Legend, LarpCity and others).

`BenchFlight.asi` does three things:

1. It flies the camera along a fixed route through the city for 60 seconds
   at a constant speed, with the time of day, weather and depth of field
   pinned.
2. It carries the player along, so streaming follows the camera.
3. It records every engine frame.

Afterwards it puts the player, the camera and the environment back exactly
as they were, and writes CSV, JSON and TXT results with public integrity
hashes. Because every port flies the same route under the same conditions,
results from different ports and machines can be compared.

> **Status: pre-release.** The mod is covered by offline unit tests and
> has completed its first live runs in one port (Legend v0.3.0). Other
> ports have not been tried yet. Please report what you see, including the
> log file.

## Install

1. Build the files (see [Building](#building)), or take them from a
   release.
2. Copy the contents of the release's `mods` folder into the port's `mods`
   folder:
   - `BenchFlight.asi`
   - `BenchFlight.ini`
   - the `routes\` folder
3. Start the game and load into the world.

BenchFlight writes only into its own folder next to the `.asi` (and, when
a runner flies a series in several processes, into the series folder the
runner names with `BENCHFLIGHT_SERIES_DIR`). It changes no game file, no
port file and no settings file, and it does not use the network.

To remove it, delete `BenchFlight.asi`, `BenchFlight.ini`, `routes\` and
`BenchFlight\` from the `mods` folder.

## Run a benchmark

1. Stand on foot somewhere in the world. Do not sit in a vehicle or have a
   menu open.
2. Press **F6**. To change the key, set `hotkey` in `BenchFlight.ini` (pick a key the port does not use: Legend binds F5 and F7 to F10).
3. Do not touch anything until the series is done. A short beep marks the
   start and the end.
   - **Warm-up (about 10 s, not measured):** the camera cuts to the start of
     the route and waits until the world has settled (at most the route's
     warm-up time plus 60 s, see `world_not_settled` below).
   - **Measured flight (60 s).**
   - **Restore:** the player returns to where they stood.
4. To cancel, press F6 again. The player is restored either way.

### The overlay

A small panel at the top right of the game window says what BenchFlight is
doing: ready, warm-up, which run is recording and how far it is, what comes
next, the time the series still needs, warnings (background load, settings
that differ from the preset, a first flight with cold caches), the cancel
key and, at the end, the result and where it was saved. When F6 is refused
(menu, pause, loading, or BenchFlight is off for this session), the panel
says why.

The panel is a window of its own above the game, not drawn into the game's
frames: it takes no click and never the focus, and it is only on screen
while the game window is in front. `overlay` in `BenchFlight.ini` (or
`BENCHFLIGHT_OVERLAY`) chooses:

| Value | The panel |
|---|---|
| `on` (default) | always shown, also while a run measures |
| `between_runs` | hidden while a run measures and in the last 2 s of the warm-up before it |
| `off` | never shown |

A window above the game can change how Windows composes the screen (for
example, the game may leave independent flip). For results you publish,
`between_runs` keeps the panel away from every measured frame. Every run
records the mode in effect and whether the panel was on screen while it
measured (`overlay` in `run_NN.json`, `Overlay:` in `run_NN.txt`).

After a fresh start of the game, finish the story introduction before the
first benchmark. While it runs, the game renders a much lighter scene, so a
run is not comparable with runs without it, and it can take the player over
during a player flight. BenchFlight names it in the notes of every run that
starts during it.

With `measured_runs = 2` or more, one prewarm run flies first so that
shaders and assets are cached. It is saved as `prewarm.*` and is never
part of the averages.

Results are written to `mods\BenchFlight\results\<YYYYMMDD-hhmmssZ>_<route>[_<label>]\`:

| File | Content |
|---|---|
| `run_01.csv` | one row per measured frame: `frame_idx, elapsed_ms, dt_ms, inst_fps, pos_x, pos_y, pos_z, sys_pause, live`, after a few `# key: value` header lines |
| `run_01.json` | everything: frame statistics, memory telemetry, frame-generation check, background load, game settings and seal, system and driver, route, validity, integrity hashes (schema: `docs/schema/run.v1.schema.json`) |
| `run_01.txt` | a short summary for copy and paste |
| `series_summary.json/.txt` | mean, median, min/max and run-to-run spread of the measured runs. A comparability line covers the valid runs: the same frame-generation state, background load clean, and the same game settings in every run. Each run's seal is listed. |
| `report.html` | one offline page: frame-time graph, percentile curve, memory, run table with the seal and the verifier's verdict per run (every run is read back from disk and checked first), game settings of each side compared with side A, and the comparison graphic to download as PNG or SVG (see [Checking and comparing results](#checking-and-comparing-results)) |
| the route file | a copy of the route that was flown |

The log is `mods\BenchFlight\BenchFlight.log`. When it is larger than
4 MiB at the start of a session, it is moved to `BenchFlight.log.1`
(replacing the older one).

### When a run is INVALID

A run that cannot be compared is marked `INVALID` with its reason. Its
numbers are still written, so you can see what happened.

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
| `restore_failed` | the player could not be put back where the run started. If the player could not be teleported in time, their collision is switched back on as soon as they are on foot (BenchFlight retries for 600 script ticks) |
| `restore_not_confirmed` | the script thread never confirmed the restore |
| `clock_anomaly` | the engine's frame clock went backwards during the warm-up or the measurement |
| `frame_buffer_full` | the run recorded more frames than its buffer holds |
| `user_abort` | cancelled with the hotkey |
| `internal_error` | an internal error disabled a hook; see the `PANIC` line in the log |
| `unloaded` | the game unloaded BenchFlight or ended during the run |
| `previous_run_not_restored` | the run before was never restored, so no new run was started |
| `run_already_active` | a run was still active when this one should have started |
| `run_replaced` | another run replaced this one while it was flown |

Short streaming stalls are normal. They are counted (`streaming_pauses`),
the route waits for them, and they stay in the CSV as frames.

### Standard profiles and the settings seal

BenchFlight reads the game's settings from memory at the start and at the
end of every measurement. It never changes them, and it never writes the
game's settings file. Set them yourself in the game's menu. If the game
asks for a restart, restart it before the benchmark.

`preset` in `BenchFlight.ini` (or `BENCHFLIGHT_PRESET`) names the profile
the runs are checked against:

| `preset` | Output | Base profile | Also required |
|---|---|---|---|
| `custom` (default) | any | any | nothing: every run is `CUSTOM / UNRANKED` |
| `1080p-standard` | 1920x1080 | Series S | see below |
| `1440p-high` | 2560x1440 | Series X | see below |

With `1080p-standard` or `1440p-high`, a run also needs all of these:

- motion blur off;
- frame generation measured off (this needs the ETW rights described under
  [What is measured](#what-is-measured));
- a valid prewarm run with the same settings before it (`warmup_runs = 1`,
  or a series);
- the settings applied, with no change waiting for a restart;
- no change during the run;
- a valid run.

Every run gets a seal in its JSON, CSV header, TXT, the series summary and
`report.html`:

| Seal | Meaning |
|---|---|
| `VALIDATED · 1080P-STANDARD` or `VALIDATED · 1440P-HIGH` | the run meets the profile |
| `CUSTOM (NON-COMPLIANT: <reasons>)` | it does not, and every reason is named |
| `CUSTOM / UNRANKED` | `preset = custom` |
| `NOT RATED (prewarm run)` | the prewarm run itself |

Next to the seal stands the settings label, for example
`1440p | Render 1706x960 | Base:X | RT:Low | Hair:High | MB:Off | FG:Off | cfg#3f9a1c0e52d4`.
The `cfg#` code is a short hash of the settings. Two runs with the same
code have the same settings, except display calibration (HDR brightness,
black level, gamma) and the choice of adapter and monitor. Runs are
compared as follows:

- `FAIR MATCH (Identical Settings)`: the same settings, render size and
  frame-generation state in every run.
- `SETTINGS MISMATCH`: lists every setting that differs, with its values.

**What a seal pins, and what it does not.** `VALIDATED` pins the output
size, the base profile, motion blur, frame generation, the prewarm run,
that the settings were applied and did not change, and the run's validity.
It does not pin single quality values or the render scale: two
`VALIDATED · 1440P-HIGH` runs can still differ, for example in ray-tracing
quality. Compare results only with the same `cfg#` code, or read the
`SETTINGS MISMATCH` list.

**Only the title's own settings.** The record holds the settings as the
game itself keeps them in memory. What a port adds on top of the title (an
upscaler such as DLSS or FSR chosen in the port's launcher, a frame
limiter, a resolution override) is not part of it and does not change the
`cfg#` code. Name it in `label`, for example `legend-v0.3.0-dlss`.

**Base profile and ports.** The game loads the Series S base profile only
when the port reports a Series S: the registry value
`HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\OEM` `ConsoleMode` = `0x60`.
Every other port runs with the Series X base profile. `1080p-standard` can
therefore only validate on a port that reports a Series S.

## Automated runs (harness mode)

For test labs and CI, the mod can start by itself and quit the game
afterwards. These INI keys can be overridden with environment variables:

| Variable | INI key |
|---|---|
| `BENCHFLIGHT_AUTO=1` | `auto_start = true`: start once the world has been live for `auto_start_delay_s` |
| `BENCHFLIGHT_EXIT=1` | `exit_after_run = true`: quit the game when the series is written |
| `BENCHFLIGHT_RUNS` | `measured_runs` (1 to 100; 0 only with `BENCHFLIGHT_WARMUP_RUNS=1`, for a prewarm-only process) |
| `BENCHFLIGHT_WARMUP_RUNS` | `warmup_runs` (`auto`, 0 or 1) |
| `BENCHFLIGHT_ROUTE` | `route` |
| `BENCHFLIGHT_OUTPUT` | `output_dir` |
| `BENCHFLIGHT_LABEL` | `label`, for example the port and its version |
| `BENCHFLIGHT_PRESET` | `preset` (`custom`, `1080p-standard`, `1440p-high`) |
| `BENCHFLIGHT_OVERLAY` | `overlay` (`on`, `between_runs`, `off`); automated runs usually want `between_runs` or `off` |

A series can also be flown with one game process per run, so that every
run starts in a fresh process. The process that flies run N then gets
three more variables, which exist only in the environment:

| Variable | Meaning |
|---|---|
| `BENCHFLIGHT_SERIES_DIR` | the series folder, an absolute folder on a local drive; every process writes its runs into it, and the last one writes the series summary over all of them |
| `BENCHFLIGHT_RUN_INDEX` | the number of this process's first measured run (1 to 9999) |
| `BENCHFLIGHT_SERIES_RUNS` | the measured runs of the whole series (1 to 100) |

A value that is out of range is ignored with a warning in the log and in
the run's notes. A process that flies only the prewarm run gets
`BENCHFLIGHT_SERIES_DIR` and `BENCHFLIGHT_SERIES_RUNS` as well: every
document of a series names the same planned run count.

**The story introduction.** After a fresh start the game runs its story
introduction: the script `story000` and a second script beside it (name
hash `0x72E73A29`). Left running, it changes the measurement. In Legend
v0.3.0 the route `city_60s` drew 850 to 1,760 draw calls a frame during
the introduction and a median of about 7,500 after it, with the same
settings. About 100 seconds after the world appeared, the introduction
also took the player over and ended the series. With `BENCHFLIGHT_AUTO=1` and `BENCHFLIGHT_EXIT=1`,
BenchFlight therefore ends both scripts once the world is visible, the way
the port's own benchmark does: through the game's own end-script entry,
then it hands the camera back to the game. The series starts after neither
script has run for 25 script ticks. The log names each step, and every run
document of the series carries the outcome in its notes. Without
`exit_after_run` the scripts are left alone, because the session goes on
after the series. If the game's code at any of the seven places this
depends on does not match, nothing is ended, and the log says so.

Exit codes with `exit_after_run`:

| Code | Meaning |
|---|---|
| 0 | every measured run is valid |
| 21 | `run_invalid`: a measured run is invalid (a failed player restore included), the series was cancelled, or a result was not written |
| 22 | `setup_failed`: BenchFlight could not start: route missing, build not verified, module not pinned, or hooks refused |

The full table, with the runner's codes, is in [failures](docs/failures.md).

## What is measured

- **Frame times.** From the engine's own per-frame clock, one sample per
  engine frame:
  - average FPS;
  - P50, P95, P99 and P99.9 frame times;
  - both common "low" definitions: the percentile (`p99_fps`) and the
    average of the slowest frames (`low_1pct_avg_fps`), each at 1 % and
    0.1 %;
  - adaptive stutter (the share of time in frames that took more than
    twice the local median);
  - hitches over 50, 100 and 250 ms;
  - the three worst spikes, with the flight second and position.

  `native_engine_fps` counts the game's own frames. Frames made by frame
  generation are not counted there.
- **Memory.** Every 0.5 s:
  - process VRAM and the VRAM budget;
  - shared GPU memory;
  - working set;
  - commit.
- **Cold cache.** Early shader-compile spikes set `suspected_cold_cache`.
  Repeat the run, or use a prewarm run.
- **Frame generation.** `FG:Off`, or `FG:x2`, `FG:x3` and so on (`FG:?`
  when it could not be measured).
  BenchFlight counts the frames the game presents through DXGI's own event
  log (ETW). It does not hook DXGI or D3D12. This needs the Windows right
  to start an ETW session. Add the account to the group "Performance Log
  Users" (then sign out and in again); running the game as administrator
  also works but gives the game more rights than it needs. Without the
  right the check says `unavailable`.
- **Background load.** Before and during the run, as numbers only:
  - CPU, RAM, VRAM and GPU load of all other processes;
  - the number of processes;
  - the verdict `CLEAN` or `ELEVATED_BACKGROUND_LOAD`, with numeric
    reasons.

  No process name, window title or user name is ever read or stored.
- **Game settings.** The game's own settings at the start and at the end
  of the measurement: graphics, advanced and video settings, the base
  profile, the applied output and render size and the scaling mode. See
  [Standard profiles and the settings seal](#standard-profiles-and-the-settings-seal).
- **System.** Windows build, CPU, RAM, every GPU with its exact driver
  version.

## Integrity: what the hashes do and do not do

Every run document contains these SHA-256 hashes:

- of the mod (`mod_sha256`);
- of the port executable (`port_binary_sha256`);
- of the route (`route_sha256`);
- of the CSV (`csv_sha256`);
- of the document itself (`report_sha256`: everything except the free-text
  notes).

The series summary lists the hash of every run. The verifier
(`BenchFlightRunner verify`, see [Checking and comparing
results](#checking-and-comparing-results); the code is
`crates/model/src/verify.rs`) checks the following:

- every hash, and that the CSV the document names is there;
- the statistics, recomputed from the CSV, and every row's `inst_fps`;
- the route: the document's route against the route file, the flown path,
  the route time summed from the frames, and that a valid run flew the
  whole route;
- the frame-generation, background and settings records;
- the fixed definitions, and the INI rules the run was flown under (a
  strict run, for example, has no streaming stall);
- the series summary, recomputed from its run documents;
- that no document contains an absolute path.

What this protects: accidental edits, edits that forget to update every
dependent number, mixed-up files, and the question of which mod build and
which port produced a result.

What it cannot do: there are no secret keys (BenchFlight is open source).
Someone who fabricates a CSV and recomputes every number and hash produces
a consistent forgery. Every hash is computed by the mod itself, so a
modified build can also write the hash of an official build into
`mod_sha256`: a matching hash shows which build a result claims, not that
this build produced it. Trust in a result still comes from who ran it.

## Privacy

BenchFlight writes no personal data. The results contain no names of other
processes, no window titles, no user names and no absolute paths: the
port's own executable and the route are stored as file names only, and
the background load is counted, never named. Any text that quotes an
absolute path (an error message that names a file, for example) keeps only
the path's last part, as in `<path>\BenchFlight.ini`, in the log and in
every result file. The verifier fails a document that still contains an
absolute path. A unit test fails if any source file uses a Windows API that
returns process, window or user names.

## Checking and comparing results

`BenchFlightRunner.exe` comes with the release, next to the `mods` folder.
It runs without the game:

```
BenchFlightRunner verify <run_NN.json | result folder>... [--official <sha256>]... [--restore-tolerance <m>]
BenchFlightRunner report <result folder>... [--out <file>]
BenchFlightRunner check-ini <BenchFlight.ini>
```

- `verify` runs every check of the previous section on run documents, or
  on a whole result folder including its series summary. `--official`
  names the `mod_sha256` of an official release build (repeatable);
  without it, the mod's hash is shown for a manual comparison.
  A folder is also checked as one series, before and without its summary:
  every file holds the run its name says (`prewarm.json` the prewarm run,
  `run_NN.json` run NN); no two runs share a report, a CSV, a measurement
  start or a run number; all runs come from one `series_id`; no run number
  is missing before the last one or lies beyond the planned count; a
  complete series has its `series_summary.json`. A copied, renamed,
  foreign or deleted run file fails the folder. Runs missing at the end
  of a series are reported as a cancelled or unfinished series (`INFO`),
  because a cancelled series looks exactly like that.
- `report` writes one offline `report.html` that compares result folders.
  Each folder is one side, named after the folder, and every run is
  verified first. Every series writes the same page as its own
  `report.html`.

The page holds a comparison graphic: the frame times of the runs shown
(with the page's zoom and scale), the main metrics (average, 1 % and 0.1 %
low, P99, stutter, hitches over 50 and 100 ms, VRAM peak), seals and
settings of every side, and the machine each side ran on: CPU and its
threads, RAM, the GPU the game rendered with, its VRAM, the GPU driver and
Windows. Sizes are whole GiB, rounded as in the TXT summary. Two buttons
download it as PNG or SVG; both files show the same picture, in the
page's theme. The graphic ends with one line at the
bottom right, and the page footer shows the same line:

```
BenchFlight v0.1.0 · verified against raw CSV & SHA-256    github.com/fixafail/BenchFlight
```

The words "verified against raw CSV & SHA-256" appear only when every run
file of the page passed the verifier and every folder passed the series
check. Otherwise the line says what did not, for example `NOT verified: 1
of 4 run files failed the check against raw CSV & SHA-256` or `NOT
verified: the series check failed for 1 of 2 sides`, and the page's
warnings name every problem (`SERIES CHECK FAILED: ...`).
- `check-ini` reads a `BenchFlight.ini` as BenchFlight would and names
  every line it would not accept.

Exit codes: 0 when everything passes or the report was written, 1 when a
check fails, 2 when the command line or a file cannot be read.

## For port developers

A port without a `mods\` loader can load BenchFlight with a few lines, at
any time after process start. This example assumes the `mods` folder sits
next to the port's executable:

```c
wchar_t path[MAX_PATH];
GetModuleFileNameW(NULL, path, MAX_PATH);                  /* the port's .exe */
wcscpy(wcsrchr(path, L'\\') + 1, L"mods\\BenchFlight.asi");
LoadLibraryW(path);
```

`DllMain` only starts a worker thread. That thread waits patiently until
the title image of build 1.0.2.1 is mapped and decrypted, at any base
address: it backs off to one probe every 2 seconds and gives up after
`image_wait_s` (900 s by default; 0 waits without a limit). It verifies every code location byte for
byte before it installs its two hooks. If anything does not match, it
stays inactive and says why in the log. BenchFlight never chains onto
another tool's hook and never uses `CreateRemoteThread`.

## Building

Requirements: Windows x64, Rust 1.88 or later with the MSVC toolchain
(tested with 1.98.1), and the Visual Studio build tools.

```
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
powershell -ExecutionPolicy Bypass -File tools\package.ps1
```

`tools\package.ps1` builds the release with the static C runtime. It
removes build-machine paths from the binaries and checks them, checks the
imports and exports of `BenchFlight.asi`, and writes the ready-to-copy
folder `dist\BenchFlight-<version>\`: `mods\`, `BenchFlightRunner.exe`,
`LICENSE`, `README.md`, `SOURCE.txt` (where the matching source code is)
and `SHA256SUMS.txt`. `-SkipRunner` packages the mod only. Only share files
from `dist\`: a plain `cargo build --release` embeds the builder's user
profile path.

Documentation:

- `docs/ARCHITECTURE.md`: how it works and the binary verification of
  every address;
- `docs/AUDIT.md`: the self-audit;
- `docs/ROADMAP.md`: done and open work;
- `docs/schema/run.v1.schema.json`: the result schema.

## Legal notice

Copyright (C) 2026 The BenchFlight contributors.

BenchFlight is free software under the GNU General Public License,
version 3 or (at your option) any later version. See `LICENSE`. It comes
with no warranty; use it at your own risk. The source code of every
release is at <https://github.com/fixafail/BenchFlight>.

BenchFlight is an independent project. It is not affiliated with, endorsed
by or connected to the developer or publisher of the game, or to any of
the compatibility layers it runs on. All trademarks belong to their
owners.

This repository contains no game files, no game assets, no game data and
no proprietary SDKs. So that the mod can verify the exact build before it
touches anything, `crates/asi/src/title.rs` records addresses, structure
offsets and 29 byte sequences copied from the game executable (1322 bytes
in total): the entries of the functions BenchFlight hooks or calls, two
identity anchors, and excerpts of the settings manager's and the script
scheduler's code from which unit tests prove every address and offset
BenchFlight reads there. For unattended direct boot, `crates/asi/src/title/direct.rs`
adds 11 expected byte sequences (196 bytes in total), including two padding
ranges. The patcher checks the originals before changing code in memory and
uses them for rollback. Unit tests keep both counts exact. BenchFlight needs a
legally obtained copy of the game and a compatibility layer, neither of
which is provided here.
