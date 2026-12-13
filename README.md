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

> **Status: pre-release.** The mod is built and covered by 177 offline unit
> tests, but it has not yet run inside the game. The first live runs are
> done by testers. Please report what you see, including the log file.

## Install

1. Build the files (see [Building](#building)), or take them from a
   release.
2. Copy the contents of the `mods` folder into the port's `mods` folder:
   - `BenchFlight.asi`
   - `BenchFlight.ini`
   - the `routes\` folder
3. Start the game and load into the world.

BenchFlight writes only into its own folder next to the `.asi`. It changes
no game file, no port file and no settings file, and it does not use the
network.

To remove it, delete `BenchFlight.asi`, `BenchFlight.ini`, `routes\` and
`BenchFlight\` from the `mods` folder.

## Run a benchmark

1. Stand on foot somewhere in the world. Do not sit in a vehicle or have a
   menu open.
2. Press **F8**. To change the key, set `hotkey` in `BenchFlight.ini`.
3. Do not touch anything until the series is done. A short beep marks the
   start and the end.
   - **Warm-up (about 10 s, not measured):** the camera cuts to the start of
     the route.
   - **Measured flight (60 s).**
   - **Restore:** the player returns to where they stood.
4. To cancel, press F8 again. The player is restored either way.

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
| `report.html` | one offline page: frame-time graph, percentile curve, memory, run table with the seal and the verifier's verdict per run (every run is read back from disk and checked first), game settings of each side compared with side A |
| the route file | a copy of the route that was flown |

The log is `mods\BenchFlight\BenchFlight.log`.

### When a run is INVALID

A run that cannot be compared is marked `INVALID` with its reason. Its
numbers are still written, so you can see what happened.

| Reason | Meaning |
|---|---|
| `paused` | a pause menu, the front end or a system pause stopped the world |
| `engine_stall` | one frame took longer than 10 s, or no frame came for 15 s |
| `streaming_pause_too_long` | one streaming stall was longer than `max_streaming_pause_ms` (default 2000 ms) |
| `streaming_pause_strict` | any streaming stall while `strict_sys_pause = true` |
| `world_not_settled` / `world_not_live` | the warm-up could not finish within 60 s, or there was no live world to start in |
| `player_follow_failed` / `player_follow_lost` | the player could not be carried along (for example, they sit in a vehicle) |
| `restore_failed` / `restore_not_confirmed` | the player could not be put back. If the player could not be teleported in time, their collision is switched back on as soon as they are on foot. |
| `clock_anomaly` | the engine's frame clock went backwards |
| `user_abort` | cancelled with the hotkey |
| `internal_error` | an internal error disabled a hook; see the `PANIC` line in the log |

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

Exit codes with `exit_after_run`:

| Code | Meaning |
|---|---|
| 0 | every measured run is valid |
| 2 | a measured run is invalid (a failed player restore included), the series was cancelled, or a result was not written |
| 3 | BenchFlight could not start: route missing, build not verified, module not pinned, or hooks refused |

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
- **Frame generation.** `FG:Off`, or `FG:On ×2`, `×3` and so on.
  BenchFlight counts the frames the game presents through DXGI's own event
  log (ETW). It does not hook DXGI or D3D12. This needs Windows rights to
  start an ETW session: run the game as administrator, or add the account
  to the group "Performance Log Users". Without the rights the check says
  `unavailable`.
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

The series summary lists the hash of every run. The `verify` library
(`crates/model/src/verify.rs`) checks the following:

- every hash;
- the statistics, recomputed from the CSV;
- the flown path, against the route;
- the frame-generation and background records;
- that no document names a user profile path.

What this protects: accidental edits, edits that forget to update every
dependent number, mixed-up files, and the question of which mod build and
which port produced a result.

What it cannot do: there are no secret keys (BenchFlight is open source).
Someone who fabricates a CSV and recomputes every number and hash produces
a consistent forgery. Trust in a result still comes from who ran it, plus
`mod_sha256` matching an official build.

## Privacy

BenchFlight writes no personal data. The results contain no names of other
processes, no window titles, no user names and no absolute paths: the
port's own executable and the route are stored as file names only, and
the background load is counted, never named. Any text that quotes a path under
`C:\Users\<name>` has the name replaced by `<user>` in the log and in every
result file. A unit test fails if any source file uses a Windows API that
returns process, window or user names.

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

`DllMain` only starts a worker thread. That thread waits patiently, at one
probe per second, until the title image of build 1.0.2.1 is mapped and
decrypted, at any base address. It verifies every code location byte for
byte before it installs its two hooks. If anything does not match, it
stays inactive and says why in the log. BenchFlight never chains onto
another tool's hook and never uses `CreateRemoteThread`.

## Building

Requirements: Windows x64, Rust 1.88 or later with the MSVC toolchain
(tested with 1.98.1), and the Visual Studio build tools.

```
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
powershell -ExecutionPolicy Bypass -File tools\package.ps1 -SkipRunner
```

`tools\package.ps1` builds the release with the static C runtime. It
removes build-machine paths from the binaries and checks them, checks the
imports and exports of `BenchFlight.asi`, and writes the ready-to-copy
folder `dist\BenchFlight-<version>\` with `SHA256SUMS.txt`. Only share
files from `dist\`: a plain `cargo build --release` embeds the builder's
user profile path.

Documentation:

- `docs/ARCHITECTURE.md`: how it works and the binary verification of
  every address;
- `docs/AUDIT.md`: the self-audit;
- `docs/ROADMAP.md`: done and open work;
- `docs/schema/run.v1.schema.json`: the result schema.

## Legal notice

BenchFlight is free software under the GNU General Public License,
version 3 or (at your option) any later version. See `LICENSE`. It comes
with no warranty; use it at your own risk.

BenchFlight is an independent project. It is not affiliated with, endorsed
by or connected to the developer or publisher of the game, or to any of
the compatibility layers it runs on. All trademarks belong to their
owners.

This repository contains no game files, no game assets, no code or data
extracted from the game, and no proprietary SDKs. Addresses and byte
patterns of the game executable are facts about a binary, recorded so the
mod can verify the exact build it runs on. BenchFlight needs a legally
obtained copy of the game and a compatibility layer, neither of which is
provided here.
