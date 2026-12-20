# Launcher contract

This page is for a port that wants a one-click benchmark in its own launcher,
with the in-game DLL alone: no Python, no `record.py`. It is the contract
between such a launcher and VIrage v1.0. [`tools/launcher-example.ps1`](../tools/launcher-example.ps1)
follows it from start to end.

`record.py` stays the reference runner (background load checks, ETW, one report
per launch). A launcher that follows this page gets the same run documents and
the same verifier, without those extras.

## What to ship

Take the **headless** zip of a release, `virage-v<version>-headless-win-x64.zip`:

| File | What it is |
| --- | --- |
| `mods/BenchFlight.asi` | The VIrage DLL, without Win32 UI imports. Rename it to what your loader expects (`.dll`, `.asi`): the name does not matter |
| `mods/BenchFlight.ini` | Default settings. Your launcher may ship its own (see below) |
| `mods/routes/*.flight`, `mods/tracks/**.toml` | The routes and tracks the DLL can fly |
| `BenchFlightRunner.exe` | Verifier and report tool (`verify`, `report`, `check-ini`) |
| `sdk/` | `virage.h`, for ports that call the DLL (see [Development](development.md#for-a-new-port-the-neutral-export)) |
| `LICENSE`, `THIRD_PARTY_LICENSES.txt`, `SOURCE.txt` | Must ship with it (GPL-3.0-or-later) |

Download a **fixed, versioned URL** (`.../releases/download/v<version>/...`), never
`latest`, and check it against the `SHA256SUMS` file of the same release before
you unpack it.

## Who does what

| Step | Who | How |
| --- | --- | --- |
| Make an empty run folder | Launcher | One new absolute folder on a local drive per benchmark, e.g. `%LOCALAPPDATA%\<port>\benchmarks\<UTC time>` |
| Put the DLL, INI and tracks in place | Launcher | The DLL folder must hold `BenchFlight.ini`, `routes/` and `tracks/`, next to the DLL |
| Turn the player's other mods off | Launcher | Only the VIrage DLL loads during a benchmark. Other mods change what is measured |
| Start the game with the DLL and the settings below | Launcher | Environment variables of the game process |
| Fly the track, measure, check each run, write the files, end the game | DLL | `auto_start` + `exit_after_run` |
| Read the exit code and the files | Launcher | See [Results](#results) |
| Show the result | Launcher | `report.html`, and the numbers of `series_summary.json` |

## Start a run

Set these in the game's environment. They override `BenchFlight.ini`:

| Variable | Value | Why |
| --- | --- | --- |
| `BENCHFLIGHT_AUTO` | `1` | Start the series without a key press |
| `BENCHFLIGHT_EXIT` | `1` | End the game when the series is done, with an exit code (below) |
| `BENCHFLIGHT_ROUTE` | `tracks/virage-reference.toml`, `routes/city_60s.flight`, … | What to fly. **Relative to the DLL folder, without `..`.** An absolute path is ignored with a warning, and the DLL then flies `city_60s` |
| `BENCHFLIGHT_SERIES_DIR` | The run folder (absolute, local drive) | The DLL writes the series there instead of `BenchFlight\results\…` next to it |
| `BENCHFLIGHT_RUNS` | `0` to `100` | Measured runs; `0` runs prewarming only (optional; INI default otherwise) |
| `BENCHFLIGHT_WARMUP_RUNS` | `0`, `1`, or `auto` | Unmeasured runs first (optional) |
| `BENCHMARK_RUN_DIR` | The run folder | The DLL appends a line to `virage-loaded.txt` there as soon as it loads: proof it was loaded, and how |
| `BENCHMARK_METRICS_DIR` | Optional | Your own collector folder (see [Collector contract](collectors.md)); default `<series>/metrics` |
| `BENCHMARK_PORT_MANIFEST` | Optional | Your `port.json` (see [Port settings](port-settings.md)) |

Other overrides exist (`BENCHFLIGHT_LABEL`, `BENCHFLIGHT_PRESET`,
`BENCHFLIGHT_OVERLAY`, …): see `crates/model/src/config.rs`. Check a custom
INI before you ship it with `BenchFlightRunner check-ini BenchFlight.ini`
(exit 0 = no warnings).

### Default tracks

| Button | `BENCHFLIGHT_ROUTE` | Time |
| --- | --- | --- |
| Quick | `routes/city_60s.flight` | About 1 min 30 s with loading |
| Reference | `tracks/virage-reference.toml` | About 25 min: six zones, day to night, including a fast drive at 150 and 220 km/h |

The reference includes other tracks (`tracks/zones/…`): copy the whole `tracks`
folder, not only the top file. Some ports cannot yet keep up at 220 km/h (the
game does not stream the world in fast enough); that pass then fails, and the
DLL says so in the run document.

## Results

### Exit code of the game

| Game exit | Meaning |
| --- | --- |
| 0 | Every measured run valid, every file written |
| 21 | `run_invalid`: a measured run invalid, the series cancelled, or a result not written |
| 22 | `setup_failed`: the DLL could not start (route missing, game build not verified, hooks refused) |
| Anything else | The game crashed or was closed from outside |

The same table is in [Failure codes](failures.md#one-table-for-every-launcher).
No `virage-loaded.txt` in the run folder means the DLL never loaded: show that
as its own error.

### Files

In the run folder (`BENCHFLIGHT_SERIES_DIR`):

| File | Use |
| --- | --- |
| `run_NN.json` | **Authoritative.** One per measured run. Only a document that `BenchFlightRunner verify` accepts is a result |
| `series_summary.json` | Averages of the series, for display |
| `report.html` | The report to show or open in a browser |
| `metrics/` | Collector files, yours and the DLL's |

The DLL writes `report.html` itself. To make it again, or for several series:
`BenchFlightRunner report <run folder> --out report.html`.

### Check before you show a number

1. Run `BenchFlightRunner verify <run folder>`. Exit 0 = every run passes;
   1 = at least one run is rejected (show the reasons it prints).
2. Check that each `run_NN.json` is the track you asked for: its
   `notes` hold `pass N/M of track <name> (track_sha256 <hash>)`.
   `BenchFlightRunner resolve-track tracks/<file>.toml --json` gives the
   expected top-level `track_sha256`. A mismatch means the DLL flew something else:
   discard the run. (`record.py` fails such a run with `scenario_mismatch`.)

`BenchFlightRunner.exe` itself exits 0 when its check passes, 1 when it fails,
2 on a usage error and 3 when it cannot do its work.

## Name and credit

A launcher shows **one name: VIrage**.

- Label: "Powered by VIrage", linking to https://github.com/VIrage-bench/VIrage,
  with the notice "GPL-3.0-or-later".
- The VIrage × BenchFlight origin is credited in VIrage's README, CREDITS and
  release notes, not in launcher integrations.
- GPL-3.0: ship `LICENSE`, `THIRD_PARTY_LICENSES.txt` and `SOURCE.txt` with
  the DLL, unchanged. A changed DLL must come with its source.

## Linux and Wine

- Paths given to the DLL are Windows paths as the game sees them
  (`Z:\home\…` under Wine). `BENCHFLIGHT_SERIES_DIR` must be absolute on a
  local drive letter.
- Frame times come from the game's QPC clock, which Wine maps to a host clock.
  Not validated under Wine yet: compare runs on the same system only.
- `BenchFlightRunner.exe` runs under Wine as well (`wine BenchFlightRunner.exe verify …`).
