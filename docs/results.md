# Read and compare results

## Two levels of results

A benchmark writes two kinds of documents, each with its own validator:

| Level | Written by | File | Holds |
| --- | --- | --- | --- |
| Launch | The runner (`record.py`) | `runs/<id>/run.json` | One game launch: status and `failure`, executable and DLL hashes, track and its `sha256`, background load, and `passes` with each pass's QPC window and figures, taken from its run document. `schema` 3 since v1.0 (2 was the v0.7 runner's own frame capture) |
| Run | The in-game VIrage DLL | `run_NN.json` (+ `.csv`, `.txt`) in a series folder | One measured run: frame statistics recomputable from its CSV, the game settings and their seal, telemetry, frame generation, the verifier's checks, `collectors`, and `integrity` hashes. Schema: [`docs/schema/run.v1.schema.json`](schema/run.v1.schema.json), checked by `VIrage-App verify` |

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
| `run.json` | Executable and `virage.dll` hashes, title-settings hash, track and hash, status, overall summary, and `passes`: each pass's settings, run document, QPC window, status and summary |
| `virage/` | The VIrage DLL's series: per pass (`pass_NN_<name>/` when the track has several), the [run document](#two-levels-of-results) `run_01.json`, its frame times `run_01.csv`, `report.html`, and `series_summary.json`; also the DLL's log `VIrage.log` |
| `diagnostics.etl` | Windows Performance Recorder trace when the run uses `--wpr` |
| `metrics/*.jsonl` | Raw [external collector](collectors.md) samples |
| `load.jsonl` | Background CPU/GPU usage (numbers only, no process names); `game_pids`: the game's processes, left out of it |
| `victory.log` | The port's log |
| `virage/VIrage.log` | The VIrage DLL's log, next to its series |
| `virage-loaded.txt` | Written by `virage.dll` as soon as it is in the game, and how it got there |

Since v1.0 the runner measures nothing itself: the VIrage DLL flies every pass
and writes its run document, and `run.json` takes each pass's window and
figures from it. Frame times are native engine frames, one per frame the game
renders (`camManager::CommitRenderedFrame`), generated frames excluded; the
presents counted from DXGI's event log are reported next to them. Captures of
v0.7 timed DXGI Present calls instead: do not compare the two.

Only frames inside a pass's measured window count. Frames while loading,
warming up or moving between passes are left out. `summary` covers all passes
together (`frames`, `duration_s`, `fps_mean`). Once every pass has a run
document, `fps_mean_of_passes` gives their mean FPS, with each pass counting the
same whatever its length. Each `passes[].summary` copies the pass's own figures
from its run document (`avg_fps`, lows, percentiles, hitches), and
`passes[].document` names that document.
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
