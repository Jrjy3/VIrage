# Read and compare results

## Two levels of results

A benchmark writes two kinds of documents, each with its own validator:

| Level | Written by | File | Holds |
| --- | --- | --- | --- |
| Launch | The runner (`record.py`) | `runs/<id>/run.json` | One game launch: status and `failure`, executable and DLL hashes, track and its `sha256`, background load, and `passes` with each pass's QPC window |
| Run | The in-game VIrage DLL | `run_NN.json` (+ `.csv`, `.txt`) in a series folder | One measured run: frame statistics recomputable from its CSV, the game settings and their seal, telemetry, frame generation, the verifier's checks, `collectors`, and `integrity` hashes. Schema: [`docs/schema/run.v1.schema.json`](schema/run.v1.schema.json), checked by `BenchFlightRunner verify` |

A launcher that starts the game with the DLL alone (no runner) gets only the
run level, plus `series_summary.json` and `report.html` for the series. Read
the run documents, not the HTML: every figure the report shows is in them.
Exit codes are one table for both levels: [Failure codes](failures.md).

Both levels follow the same compatibility rule: adding an optional member
keeps the version; renaming, removing or changing the meaning of one raises
it (`schema` / `schema_version`).

## Runner launches

Each run (one game launch, all the passes of a track) writes to a separate
directory under `runs/`.

| File | Contents |
| --- | --- |
| `run.json` | Executable and `virage.dll` hashes, title-settings hash, track and hash, status, overall summary, and `passes`: each pass's settings, events, QPC window, status and summary |
| `frames.csv` | Presentation intervals inside the passes, with `pass` and `phase` columns |
| `presents.csv` | Raw timestamps of presentation calls observed since launch |
| `p<pass>-flight-camera.csv` | Rendered view position, route error and heading error, once a second, per pass |
| `diagnostics.etl` | Windows Performance Recorder trace when the run uses `--wpr` |
| `metrics/*.jsonl` | Raw [external collector](collectors.md) samples |
| `load.jsonl` | Background CPU/GPU usage (numbers only, no process names) |
| `victory.log` | The port's log, with the `virage:` lines of `virage.dll` |
| `virage-loaded.txt` | Written by `virage.dll` as soon as it is in the game, and how it got there |

Frametimes are intervals between DXGI Present or Present1 entries on the swap chain with the most measured intervals. Identifying generated frames and determining when a frame reaches the screen require separate validation. Existing partial files remain available after failures.

Only frames inside a pass's flight count. Frames while loading or moving
between passes are left out, and no interval spans two passes. `summary` covers
all passes together. Once every pass is complete, `fps_mean_of_passes` gives
their mean FPS, with each pass counting the same whatever its length. Each
`passes[].summary` has the pass's own figures and `phases` (its four quarters).
A run's status is `complete` only when every pass is. A failed run keeps the
results of the passes that finished before the failure. Compare runs only when
their `track.sha256` matches.

Compare `complete` runs with the same scene, settings and equivalent initial state. `contaminated` indicates excessive background load. Use `failed` and `cancelled` reports for diagnostics. Filter per-sample data using each pass's half-open QPC interval
`[capture_start_qpc_ns, capture_end_qpc_ns)` in `run.json` `passes`.

Exclude runs with `diagnostic: true` from performance comparisons.

## Time windows and large integers

Every capture window is given in QueryPerformanceCounter nanoseconds
(`*_qpc_ns`), converted from ticks with 128-bit integer arithmetic and
rounded down. Two rules, one for each kind of data:

| Data | Window | Why |
| --- | --- | --- |
| Frames (the DLL's `run_NN.json`, ETW presents) | `(start, end]` | A frame belongs to the interval it ends: the frame presented at `start` closes the warm-up, the one at `end` is the last measured |
| Frames (`record.py`'s `run.json` summaries and `frames.csv`, until J2) | `[start, end)` | The Python runner still filters `begin <= timestamp < end`; it moves to the DLL's rule when J2 (#45) retires it |
| Samples (load, collectors in `metrics/*.jsonl`) | `[start, end)` | A sample taken at `start` describes the measured window, one taken at `end` the next one |

So a frame and a sample stamped with the same QPC on a boundary land on
opposite sides. Filter with the window of the pass the data belongs to;
never span two passes.

The `*_qpc_ns` and `*_qpc_ticks` values are JSON integers and are never
written as floats. They exceed 2^53, the largest integer a JavaScript
`Number` holds exactly: read them as `BigInt` (or with a JSON reader that
keeps 64-bit integers) before subtracting them. Python, Rust and C# read
them exactly.

When a run fails, `failure.code` and the process exit code say why
([Failure codes](failures.md)); then look up its `reason` in
[Troubleshooting](troubleshooting.md).
