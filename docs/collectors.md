# Collector contract

Probes have no dependency on the title, save format, launcher or track.
A probe can read the application’s logs, sample a counter directly or use any
other source. It controls what to extract and writes the same output format.

Write a collector in any language, inside the emulator or as a separate program. Each producer writes one UTF-8 file under `metrics/<collector-name>.jsonl`. The target process inherits the absolute directory in `BENCHMARK_METRICS_DIR`. Separately launched producers can use the `metrics` subdirectory of the run path printed by the runner.

Write one JSON object per line, with a producer-defined `metric` name, a finite numeric `value`, and the measurement time as `qpc_ns`.

~~~python
import json
import os
from pathlib import Path
import time

path = Path(os.environ["BENCHMARK_METRICS_DIR"]) / "kelvaroq.jsonl"
sample = {"metric": "memory.latency_ns", "value": 82, "qpc_ns": time.perf_counter_ns()}
with path.open("a", encoding="utf-8") as output:
    output.write(json.dumps(sample, allow_nan=False) + "\n")
~~~

For per-frame data, keep the file open and append continuously or in small batches. Flush regularly to retain measurements when the game stops. Use one file per producer to avoid concurrent writes. Document units or include them in the metric name, such as `memory.latency_ns`.

`qpc_ns` is monotonic time in nanoseconds on the same Windows machine as the runner. In C or C++, convert `QueryPerformanceCounter` ticks using `QueryPerformanceFrequency`. Do not compute `ticks * 1000000000 / frequency` in 64 bits: at 10 MHz the product overflows `uint64_t` after about 30.7 minutes of uptime. Split it instead, `ticks / frequency * 1000000000 + ticks % frequency * 1000000000 / frequency`, or use 128-bit arithmetic. In Python, use `time.perf_counter_ns()` at measurement time. Filter samples to each pass's half-open interval `[capture_start_qpc_ns, capture_end_qpc_ns)` in `run.json` `passes`. The top-level pair spans from the first pass's start to the last pass's end, including the moves between passes. The report declares the directory and contract version. The runner preserves raw files. See [run outputs](results.md).

The in-game DLL summarizes every metric over each run's window in that run's
`run_NN.json` `collectors`: `samples`, `min`, `mean`, `p50`, `p95`, `max`, and
`first` and `last` in time order, and `delta`. `delta` is `last` minus the
metric's last sample at or before the run's start, so drops between the start
and the first in-window sample count; it is `null` when no sample precedes the
start, or when the value went down (a counter reset). For a counter that only
grows (`render.dropped_draws`), read `delta`, its total over the run: write one
sample at or before each run starts (or keep writing continuously). For a level
(`render.pending_pipelines`), read `max`, its peak. A launcher reads them there
without parsing `report.html`.

`run_NN.json` reads `metrics/*.jsonl` right after the run's measurement ends,
while `report.html` reads them when the series ends. A producer that buffers its
writes should flush when a pass ends, so both see the same samples.

A collector inside the port's process has one more chance at the end. In
harness mode the DLL ends the game with `TerminateProcess` once its own files
are written, which cuts off any write still buffered. A port that registers
`virage_set_pre_exit_callback` ([`sdk/virage.h`](../sdk/virage.h)) is called
first, once, on a thread of its own, with the exit code: flush the collector's
files and the pipeline cache there. The DLL waits at most 5 s, then ends the
game anyway with the same exit code.

This callback runs **after** `run_NN.json`, the series summary and
`report.html` are written. Lines flushed there stay on disk, for the port's
own tools or a later `BenchFlightRunner report`, but they are not in those
files. Samples meant for a run's document must still be flushed when its pass
ends.
