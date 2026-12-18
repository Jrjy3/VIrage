<h1 align="center">VIrage</h1>
<p align="center"><img src="../assets/brand/virage-wordmark.png" alt="VIrage" width="520"></p>
<p align="center">
  <img src="../assets/bench/fast-road.gif" alt="The camera flies a highway into the city at high speed" width="49%">
  <img src="../assets/bench/jason-house.gif" alt="The camera walks through Jason's house" width="49%">
</p>
<p align="center"><sub>Two zones of the <a href="../tracks/virage-reference.toml">VIrage reference</a>: a highway flown at 150 and 220 km/h and a walk through Jason's house, both replayed the same way on every run.</sub></p>
<p align="center"><strong>Reproducible in-game benchmarks with extensible measurement probes.</strong></p>
<p align="center">Performance results are easy to share. Comparing them is harder when the scene, route, settings or background load change between runs.</p>
<p align="center">Built around a recent, widely known retail game, VIrage replays the same tests under recorded conditions, keeps the raw results and lets teams add their own measurements. It gives people and AI tools a shared format for running more tests, spotting regressions and comparing results.</p>

## What you need

| Requirement | Why |
| --- | --- |
| Windows 10/11 x64 | The port, the game and the load sampler are Windows-only |
| A [port](#which-ports-work) | Runs the game; VIrage loads its DLL into it |
| The game's Xbox 1.0.2.1 files | `--game` points to `game_scarlett_master.exe` in that folder |

### Which ports work

Any port that runs the game's Xbox 1.0.2.1 files. VIrage drives the camera
from inside the game with its own `virage.dll`, and brings it into the game's
process itself:

- The runner starts the port, then loads `virage.dll` into it. The port needs
  nothing for this, and its folder and the game's stay untouched.
- A port that loads DLLs for the game (`VICTORY_LOAD_DLLS`, `KELVAROQ_LOAD_DLLS`,
  or another name given with `--load-dlls-env`) gets the same file in its list
  and loads it a little earlier, before the game's code runs. A port that loads
  a mods folder can use `--mods-dir`. See [Other ports](usage.md#other-ports).
- Do not load another script hook or trainer in the same run.

The port needs no change of any kind: no save fix, no DLL list, no script hook.
`virage.dll` keeps the game from writing saves during a run.

There are three ways to run VIrage. All take the same options and write the same results:

- [With `virage.exe`](#run-with-virageexe): nothing else to install. Start here to run benchmarks.
- [With the Python package](#run-with-the-python-package): one command if you have uv.
- [From the sources](#run-from-the-sources): to change VIrage, its tracks or `virage.dll`.

## Run with virage.exe

1. Download `virage-v<version>-win-x64.zip` from the
   [latest release](https://github.com/VIrage-bench/VIrage/releases/latest) and unpack it.
   `virage.dll` is included in `tools\`: nothing else to install in the port or the game.
2. Open PowerShell in the unpacked folder and run:

~~~powershell
.\virage.exe --track virage-reference --executable 'D:\Victory\victory.exe' `
    --game 'D:\Game\game_scarlett_master.exe'
~~~

The executables are not signed, so Windows or an antivirus may warn about them.
See [Install a release](usage.md#install-a-release) to check the download.

## Run with the Python package

The [`virage-bench`](https://pypi.org/project/virage-bench/) package contains the
same tools and tracks as the zip, for Windows x64. With
[uv](https://docs.astral.sh/uv/) (`winget install --id astral-sh.uv -e`), nothing
else is needed; uv gets Python itself:

~~~powershell
uvx virage-bench --track virage-reference --executable 'D:\Victory\victory.exe' `
    --game 'D:\Game\game_scarlett_master.exe'
~~~

To compare runs, keep the same version: `uvx virage-bench@<version>`. To install
the `virage` command instead, use `uv tool install virage-bench`, or
`pip install virage-bench` with Python 3.12 or later.

## Run from the sources

### Prerequisites

| Requirement | Why | Install |
| --- | --- | --- |
| [Git](https://git-scm.com/) | Gets the sources | `winget install --id Git.Git -e` |
| [uv](https://docs.astral.sh/uv/) | Installs Python 3.12 and the locked dependencies | `winget install --id astral-sh.uv -e` |
| [Rust](https://rustup.rs/) (`x86_64-pc-windows-msvc`) | Builds `virage.dll`, the in-game DLL (`crates/virage`) | `winget install --id Rustlang.Rustup -e` |
| Visual Studio 2022 Build Tools: **Desktop development with C++** (MSVC x64, Windows SDK) | The linker and Windows libraries Rust's MSVC target uses | see below |

Install the tools in one go from a PowerShell window. Accept the UAC prompt
for the Build Tools, then open a new terminal so `git` and `uv` are on PATH.

~~~powershell
winget install --id Git.Git -e --source winget
winget install --id astral-sh.uv -e --source winget
winget install --id Rustlang.Rustup -e --source winget
winget install --id Microsoft.VisualStudio.2022.BuildTools -e --source winget `
    --override "--add Microsoft.VisualStudio.Workload.VCTools --includeRecommended --passive --wait"
~~~

Check the result:

~~~powershell
git --version
uv --version
& "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -products * `
    -requires Microsoft.VisualStudio.Workload.VCTools -property installationPath
~~~

The last command must print a Build Tools folder. If it prints nothing, open
Visual Studio Installer, modify Build Tools and tick **Desktop development with C++**.

### Build and run

Run these commands in order. `prepare_tools.py`
builds `virage.dll` with `cargo` into `local\tools`.

~~~powershell
git clone https://github.com/VIrage-bench/VIrage.git
cd VIrage
uv sync --locked
uv run --locked python prepare_tools.py
uv run --locked python record.py --track virage-reference --executable 'D:\Victory\victory.exe' `
    --game 'D:\Game\game_scarlett_master.exe'
~~~

## What a run does

The VIrage reference flies over six zones in one game launch, each
starting at noon and ending at 22:00: four zones of about 300 m at 5 m/s, a
walk through Jason's house, then 8.6 km of road twice, at 150 km/h and at 220 km/h. No save is
needed: `virage.dll` skips the startup screens and the prologue in memory, and
every run starts a new game. A full run takes about 14 minutes,
about 10½ of them measured. Results go in `runs/`. See the [installation guide](usage.md)
for launch options and the [scenario guide](scenarios.md)
for track options.

## Benchmark with an agent

Copy this prompt into your coding agent:

~~~text
Use VIrage to measure performance reproducibly.

1. Clone https://github.com/VIrage-bench/VIrage.git and use the same VIrage
   revision throughout. Read AGENTS.md first, then docs/usage.md for setup,
   docs/scenarios.md for tracks, and docs/results.md for interpreting results.
2. Use the same track for every run. Start with --track virage-reference. No save is used:
   every run starts a new game. Check that every run.json contains matching
   build and track.sha256 values before comparing.
3. For an A/B comparison, state the single variable under test. Keep the
   machine, resolution, graphics settings, frame-generation settings, and
   warm-up procedure fixed unless that setting is the variable under test.
4. Collect three complete runs per configuration. Exclude failed, cancelled,
   and contaminated runs from the comparison and report why each was excluded.
5. Report mean FPS and p95/p99 frame times for each run, the spread across
   repeats, and paths to run.json and frames.csv. Say when run-to-run
   variation makes the result inconclusive.
~~~

## Documentation

- [Install and run](usage.md)
- [Write a metric collector](collectors.md)
- [In-game scenarios](scenarios.md)
- [Read and compare runs](results.md)
- [Develop](development.md)
- [Troubleshooting](troubleshooting.md)
- [Failure codes](failures.md)
- [Credits](../CREDITS.md)
