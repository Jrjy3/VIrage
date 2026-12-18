# Develop VIrage

| File | Responsibility |
| --- | --- |
| [virage/record.py](../virage/record.py) | CLI, launch, supervision, load monitoring and reports |
| [virage/track_config.py](../virage/track_config.py) | Read and validate tracks |
| [record.py](../record.py) | Run `virage` from a checkout |
| [prepare_tools.py](../prepare_tools.py) | Build `virage.dll` with `cargo` into `local/tools` |
| [tracks/](../tracks/) | Built-in routes, timing and starting conditions |
| [virage/inject.py](../virage/inject.py) | Load `virage.dll` into the running port |
| [crates/virage/](../crates/virage/) | `virage.dll` (Rust): boot patches, script tick, flight, route scout, frame capture, counters |
| [path_tool.py](../path_tool.py) | Clean a route scout recording into a track's `[path]` |
| [package.py](../package.py) | Build the release files: zip, wheel and sources |
| [hatch_build.py](../hatch_build.py) | Put the built tools in the wheel |
| [tests/](../tests/) | Tests that run without the game, and the check of built binaries |
| [Specification](../specs/001-reproducible-benchmark/spec.md) | Scope and acceptance criteria in the Spec Kit source |

## VS Code

Run `uv sync --locked` and install the workspace’s recommended Python,
Ruff and Even Better TOML extensions. Verify that VS Code uses the `.venv` interpreter. Saving a
Python file applies Ruff formatting and safe lint fixes. Ruff reads the
project rules from `pyproject.toml` and prefers the version from the environment.
Even Better TOML formats TOML files on save, including files in `tracks/`.

## Checks without the game

~~~powershell
uv sync --locked
uv run --locked ruff check
uv run --locked ruff format --check
uv run --locked python -m compileall -q virage record.py prepare_tools.py path_tool.py package.py
uv run --locked python record.py --help
uv run --locked pytest
git diff --check
~~~

The tests check the tracks, the frame statistics and the exit codes, and run
`record.py` against a fake port that finishes, crashes, freezes or reports an
error. They do not replace a reference run in the game.

`test_reference_is_unchanged` pins the `track.sha256` of `virage-reference`.
If you change that track or one of its zones on purpose, update the value in
`tests/test_tracks.py`: results from before the change are no longer comparable.

[CI](../.github/workflows/ci.yml) runs these checks on every pull request and
on `main`. It also builds the
release package from scratch and runs it on another machine against the fake port.

Ruff and pytest are installed with the development dependencies. To fix lint issues
that Ruff can fix safely and then format the Python code, run:

~~~powershell
uv run --locked ruff check --fix
uv run --locked ruff format
~~~

`crates/virage/src`, one module per job:

| Module | Job |
| --- | --- |
| `lib.rs` | Entry points (`victory_on_title_mapped`, `kelvaroq_on_title_mapped`, the load-time thread) |
| `title.rs`, `memory.rs`, `hook.rs` | Find the game in memory, check and write bytes, hook a function |
| `boot.rs` | The startup patches: screens, saves, prologue, fade-outs, HUD |
| `tick.rs`, `script.rs` | Run our code on the game's script thread, as a fiber that can wait |
| `natives.rs` | Call the game's script functions (addresses from ScriptHook VI's native table, credited in [CREDITS.md](../CREDITS.md)) |
| `flight.rs` | The camera flight of each pass, `scenario.jsonl`, `p<pass>-flight-camera.csv` |
| `scout.rs` | The route scout (`--scout`): marks, camera recordings, commands |
| `present.rs`, `stats.rs` | `presents.csv`, `metrics/virage.jsonl` |

Run `cargo test` and `cargo clippy --release` for the Rust side. After changing the DLL, use `uv run --locked python prepare_tools.py` to rebuild without launching the game, then `uv run --locked python tests/check_tools.py` to check that it loads, exports the ports' entry points and needs no Visual C++ runtime. See [build prerequisites](usage.md#install-from-a-checkout).

For collection changes, check the raw format, timestamps and whether partial data remains readable after an interruption. Changes to the in-game measurement path require a reference run under the [project constitution](../.specify/memory/constitution.md). [Spec Kit](https://github.com/github/spec-kit) manages project specifications.

## How the VIrage DLL boots on each port

The direct boot (no save, no front end, no prologue) must patch the title after the port maps it and before its first instruction. The VIrage DLL (built from `crates/asi`, still shipped as `BenchFlight.asi` until #49) gets there in one of two ways, and logs which one as `boot (<timing>)`:

| Port | How it loads the VIrage DLL | Boot timing |
| --- | --- | --- |
| Victory | `VICTORY_LOAD_DLLS`, then calls `victory_on_title_mapped` | `port_callback` |
| Kelvaroq | Its launcher's script hooks, then calls `kelvaroq_on_title_mapped` | `port_callback` |
| VODKA and other LARP-style ports | `LoadLibrary` of every DLL in the mods folder (`LARP_MODS_DIR`), before mapping the title, with no callback | `entry_gate` |

`entry_gate` (`crates/asi/src/entry_gate.rs`): the worker scans for the title every 10 ms during its first 10 s. While no title code runs yet, it replaces the 5 first bytes of the title's entry point (`sub rsp, 0x28; call`) with a jump to a thunk. The first thread to get there applies the same preparation as a port callback, restores the 5 bytes, and continues into the title's own code. On VODKA 0.7.6 the image appears about 2.8 s before the title's first instruction, while VODKA is still rewriting it, so the direct-boot sites are only patched from the gate.

The callback always wins: when a port also calls `*_on_title_mapped`, the gate finds the title already prepared, logs it and removes itself. The gate is not set when the entry bytes differ or a thread already runs title code; the worker then waits for title code (by thread start address or current instruction pointer) and keeps the save-based path.

### For a new port: the neutral export

A new port does not need to pretend to be Victory or Kelvaroq. [`sdk/virage.h`](../sdk/virage.h) (shipped in `sdk\` of both zips) declares the hand-off. All calls are made on the port's own thread, never under the loader lock:

1. `LoadLibraryW` the DLL.
2. Optional: `virage_expect_title_mapped(VIRAGE_PORT_HEADER_VERSION)`. This is the callback-only mode: the DLL never sets its entry gate and waits for step 4, so nothing writes the title before the port. It returns 1, and sets nothing, for an unknown header version.
3. Map the title and write the port's own patches.
4. `virage_on_title_mapped(&info)`, once, before the title's first instruction and its TLS callbacks. `info` is the 32-byte `VirageTitleInfo` (`exe_path` may be `NULL`; the DLL never reads it). The call returns 0 when the title is prepared, 1 when the descriptor is invalid or the image is not ready, and 2 when preparation failed.

`victory_on_title_mapped` and `kelvaroq_on_title_mapped` are the same call and stay exported.

At any time after loading the DLL, a port can register `virage_set_pre_exit_callback(callback, context)`. When the DLL ends the game after an unattended run, it first calls `callback(exit_code, context)` once, on a thread of its own, and waits at most `VIRAGE_PRE_EXIT_TIMEOUT_MS` (5 s): the port flushes its own files there. Then it calls `TerminateProcess` with the same exit code. A null callback clears it. See [collectors](collectors.md) and [failures](failures.md#one-table-for-every-launcher).

[`sdk/virage-patched-ranges.txt`](../sdk/virage-patched-ranges.txt) lists every range of title code the DLL may write in this build (start RVA, end RVA, kind, name): the entry gate, the direct-boot patches and the two hooks. A port keeps its own hooks out of these ranges. `crates/asi/src/patched.rs` builds the list, and a test fails when the file is out of date; `VIRAGE_BLESS=1 cargo test -p benchflight-asi patched` rewrites it.

## Publish a release

A release holds `virage-v<version>-win-x64.zip`, the wheel for PyPI, the sources
of everything in them and `SHA256SUMS`. Publish the source archive with the binaries.

1. Set `version` in `pyproject.toml`, run `uv lock` and merge to `main`.
2. Push the tag `v<version>` on that commit. The
   [release workflow](../.github/workflows/release.yml) runs CI, then creates a
   **draft** release with the package CI checked and a provenance attestation.
3. Download the zip from the draft and make a complete `virage-reference` run in
   the game with it. CI cannot do this.
4. Publish the draft if the run is `complete`. The
   [PyPI workflow](../.github/workflows/pypi.yml) then uploads that same wheel. Otherwise delete the draft, fix
   the problem and release a new version.

A version cannot be uploaded to PyPI twice, even after deleting it.

PyPI accepts the workflow as a trusted publisher, without a token. Set it up once,
before the first upload: on PyPI, under *Publishing*, add a pending publisher for
project `virage-bench`, owner `VIrage-bench`, repository `VIrage`, workflow
`pypi.yml`, environment `pypi`.

To build the same files in `dist/` and check them locally:

~~~powershell
uv run --locked --group release python package.py
uv run --locked python tests/check_package.py
~~~

## Diagnose a flyover freeze

Open a Windows terminal as administrator and append `--wpr` to the usual
`record.py` command. VIrage starts Windows Performance Recorder before the
game launches and saves CPU, disk, file and handle activity to
`diagnostics.etl` in the run directory, including after a freeze. Open the
trace in Windows Performance Analyzer. Runs marked `diagnostic: true` in
`run.json` are for troubleshooting.

`p<pass>-flight-camera.csv` holds where the camera was placed and where it rendered, every step of each pass. `victory.log` holds the port's log and the `virage:` lines of `virage.dll`.

After twelve seconds without a presentation, the runner attempts to save thread stacks and synchronization handles to `flight-hang.dmp`. If the process is still alive two seconds later, it captures `flight-hang-followup.dmp` so you can see which threads remain blocked. Open both dumps in WinDbg and use `~* kn` to compare thread stacks. If retained, Victory’s PDB is in its build folder.
