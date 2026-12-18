# Install and use VIrage

## Install a release

Download `virage-v<version>-win-x64.zip` from the
[releases page](https://github.com/VIrage-bench/VIrage/releases) and unpack it.
It needs no Python, Git or Build Tools. Run `virage.exe` with the options this
guide gives for `record.py`:

~~~powershell
.\virage.exe --track virage-reference --executable 'D:\Victory\victory.exe' `
    --game 'D:\Game\game_scarlett_master.exe'
~~~

Keep the folder together: `virage.exe` uses the `tools` and `tracks` folders next
to it. Results go in `runs\` in the current folder. The executables are not
signed, so Windows or an antivirus may warn about them. Compare the zip's
`Get-FileHash` value with `SHA256SUMS` from the release page.

## Install the Python package

`uvx virage-bench` runs VIrage from [PyPI](https://pypi.org/project/virage-bench/)
without installing it; `uv tool install virage-bench` or `pip install virage-bench`
installs the `virage` command. The options are the same as for `record.py`. The
package has the built tools and the tracks, and only exists for Windows x64.

## Install from a checkout

Install the [prerequisites](../README.md#prerequisites) first: Git, uv, Rust and Visual Studio 2022 Build Tools with **Desktop development with C++** (the MSVC linker and Windows SDK Rust uses), all available through winget.

~~~powershell
uv sync --locked
uv run --locked python record.py --help
~~~

Build `virage.dll` (Rust, `crates/virage`):

~~~powershell
uv run --locked python prepare_tools.py
~~~

uv selects Python 3.12 from `.python-version`. The runner uses the Python standard library. Preparation builds `virage.dll` with `cargo` into `local/tools/`; cargo rebuilds only what changed. Nothing else is built or downloaded: VIrage uses no ScriptHook and no C++ since 0.7.

## Record with Victory

Pass the port executable as `--executable` and the main game executable as `--game`. VIrage uses the latter’s parent directory for the game files. Both paths are required. Use a [port](../README.md#which-ports-work) and the supported title’s Xbox 1.0.2.1 files. Keep local inputs under `local/` and captures under `runs/`. Git ignores both directories.

~~~powershell
uv run --locked python record.py --track virage-reference --executable 'D:\Victory\victory.exe' `
    --game 'D:\Game\game_scarlett_master.exe'
~~~

A track file supplies the route and measurement conditions. `virage-reference`
is the common baseline (the camera flies alone over six zones); `atlantic` and
`atlantic-day-night` fly a single longer route. See [track configuration](scenarios.md).

## How long a run takes

`virage-reference` takes about 14 minutes from launch to the report: about
80 s to load, then for each zone about 20 s to get there and warm up before
its measured flight. Four zones fly 51 to 60 s each, the walk through Jason's
house 46 s and the road at 150 km/h (206 s) then 220 km/h (140 s): about 10½ minutes measured. A first
launch that still prepares shaders, a slow disk or the wait for the PC to be
idle make it longer. `record.py` prints the expected duration of the chosen
track before it starts the game.

## What a run does

1. The runner waits for the PC to be idle (`--max-background-cpu`, `--max-background-gpu`, `--idle-timeout`), creates the run folder in `runs/` and an empty data folder for the game inside it.
2. It starts the port with the game and loads `virage.dll`, the VIrage DLL, into it. A port that reads a DLL list (`VICTORY_LOAD_DLLS`, `KELVAROQ_LOAD_DLLS` or `--load-dlls-env`) loads the same file a little earlier; with `--mods-dir` the port loads it from its mods folder instead.
3. Once the game is in memory, `virage.dll` changes it there, never on disk, and only on build 1.0.2.1:
   - the startup screens (legal notices, profile, "press a key", setup) are never created, so no key is sent;
   - the game lists no save, so every run is a new game, even if the port provides a save, and every save it asks to write completes without writing, so no save is ever written;
   - the prologue scripts (opening cinematic, prison scene and its messages) never start, and script fade-outs are off;
   - the gameplay HUD (area names, status bars, radar) is not drawn.
4. `virage.dll` then reads the track and flies it: for each pass, the scripted camera is shown on the route, the world streaming around it. It writes a run document per pass into `virage/` in the run folder, then ends the game with the run's [exit code](failures.md#one-table-for-every-launcher).
5. The runner samples the background load meanwhile, then writes `run.json` from the run documents. See the [results guide](results.md).

Set port options through its environment, `--arg=VALUE` or `--victory-arg=VALUE`. Use `--title-arg=VALUE` for title arguments and `--cache` for the derived-data cache.

## All options

| Option | Default | Use |
| --- | --- | --- |
| `--track NAME_OR_PATH` | required (optional with `--scout`) | A built-in track (`virage-reference`, `atlantic`, …) or a TOML file. See the [scenario guide](scenarios.md). |
| `--executable PATH` (`--victory`) | required | The port that runs the game. |
| `--game PATH` | required | The game's `game_scarlett_master.exe`; its folder holds the game files. |
| `--title-settings PATH` | none | A `<data>/<title id>` folder whose game and profile settings the run starts with (`settings.ini`, `storage/settings`, profile settings). Saves next to them are never copied. |
| `--arg VALUE` (`--victory-arg`) | none | One argument for the port. Repeat it. |
| `--title-arg VALUE` | none | One argument for the game. Repeat it. |
| `--cache PATH` | the port's | The port's derived-data (shader) cache. |
| `--tools PATH` | `local/tools` | The built tools from `prepare_tools.py`. |
| `--runs PATH` | `runs` | Where run folders go. |
| `--load-dlls-env NAME` | `VICTORY_LOAD_DLLS`, `KELVAROQ_LOAD_DLLS` | The variable the port reads its DLL list from. Repeat it. See [Other ports](#other-ports). |
| `--env-prefix PREFIX` | `VICTORY_`, `KELVAROQ_` | The prefix of the port's data, cache and key settings. Repeat it. |
| `--mods-dir PATH` | none | A folder whose DLLs the port loads by itself. |
| `--no-inject` | off | Do not load `virage.dll` into the port from the runner; rely on the port's DLL list or `--mods-dir`. (`--inject`, from 0.6, is now the default and still accepted.) |
| `--scout` | off | Start the game with the route scout instead of a benchmark, to write a track by playing. See [Author a zone by playing](scenarios.md#author-a-zone-by-playing). |
| `--startup-timeout SECONDS` | 300 | Time allowed to reach the first flight event. |
| `--idle-timeout SECONDS` | 30 | Time allowed for the PC to become idle before the launch. |
| `--max-background-cpu PERCENT` | 15 | Total CPU from other programs above which the run waits, or is marked `contaminated` if it happens during the capture. |
| `--max-background-gpu PERCENT` | 20 | The same for the busiest GPU engine outside the port. |
| `--wpr` | off | Record a Windows diagnostic trace (administrator terminal). See [Diagnose a flyover freeze](development.md#diagnose-a-flyover-freeze). |

## Environment variables

| Variable | Use |
| --- | --- |
| `VIRAGE_FLIGHT`, `VIRAGE_SCOUT`, `BENCHMARK_*` | Set by the runner for each run (mode, track, passes, run folder). Do not set them by hand. |


## Record with the Kelvaroq engine

`kelvaroq-engine.exe` takes the same command line as Victory. The runner also sets each `VICTORY_*` input under its `KELVAROQ_*` name, so pass the engine as `--executable` directly. `--title-settings` with the player's Kelvaroq data folder is optional: the runner then copies `settings.ini`, `storage/settings` and the profile settings into the run's data folder, never the game saves next to them.

~~~powershell
uv run --locked python record.py --track virage-reference `
    --executable 'C:\Program Files\Kelvaroq\native\kelvaroq-engine.exe' `
    --game 'D:\Game\game_scarlett_master.exe' `
    --title-settings "$env:LOCALAPPDATA\Kelvaroq\data\7952987A"
~~~

Kelvaroq's own launcher stops a run after about 30 s without a new event. That cuts the 172-second fast drive short, so run a complete `virage-reference` capture through `record.py`.

## Record with MiniXS

`MiniXS.exe` (larp) is recognised by its name: the runner sets its settings under `LARP_*` as well as `VICTORY_*`. It starts `MiniXS.exe run <game> --execute` by default, and `MiniXS.exe play <game>` when the first `--arg` is `play` or when a `play`-only flag such as `--res`, `--dlss` or `--fps` is passed. The separate log that `play` names on its console is copied into the run folder.

## Record with XEL

`xel.exe` (and versioned names such as `xel-*`) is recognised by its name. The runner:

- starts `xel.exe run <game>`, without `--execute`; arguments for the game go after `--` (`--title-arg`);
- sets `XEL_DATA_ROOT` to the run's data folder, `XEL_STOP_FILE` to `xel-stop` in the run folder, and `XEL_DXIL_CACHE` when `--cache` is given;
- loads `virage.dll` into the child host process the title runs in, once its code runs. XEL may prepare shaders for a long time first: the runner waits up to 3 hours for that, on top of `--startup-timeout`;
- counts XEL's whole process tree (launcher, host, shader workers) as the port in the background-load check, and takes hang dumps from the host;
- stops the game by writing the stop file and gives XEL 60 s to end it, then ends whatever is left, host included.

`--xel-profile <title folder>` copies the title's prepared pipelines (`pipeline-libraries`, `cache`) into each run, so every run starts from the same state. Saves are never copied.

## Without ScriptHook

Since 0.6 `virage.dll` flies the route and captures the frames itself, and since 0.7 it is the only way: ScriptHook VI, the C++ plugins and `--scripthook` are gone. Every route is flown by the camera; tracks written for the former `actor`, `position` or `smooth` motions still load and are flown by the camera too.

## Other ports

The runner gives the port the DLL to load (`virage.dll`) in `VICTORY_LOAD_DLLS` and `KELVAROQ_LOAD_DLLS`, and its data, cache and key settings under the `VICTORY_` and `KELVAROQ_` prefixes. For another port, set what it reads:

| Option | Use |
| --- | --- |
| `--load-dlls-env NAME` | The variable the port reads its DLL list from. Repeat it for several. It replaces the two defaults. |
| `--env-prefix PREFIX` | The prefix of the port's settings, such as `OTHER_` for `OTHER_DATA_DIR`. Repeat it for several. It replaces the two defaults. |
| `--no-inject` | By default the runner loads `virage.dll` into every port itself, right after starting it, as well as giving it the DLL list: a port that reads the list loads the same file earlier. If injection fails, the run stops with `hook_not_loaded`. `--no-inject` leaves loading to the port alone. With `--mods-dir` the runner does not inject. The idea of loading into any port comes from [BenchFlight](https://github.com/fixafail/BenchFlight); none of its code is used. |
| `--mods-dir PATH` | The folder whose DLLs the port loads by itself. The runner puts `virage.dll` there for the run, and removes it at the end, whatever the outcome. There, `virage.dll` patches the game from its own thread. |

With `--mods-dir`, the runner never touches the files already in the folder. It lists them in `run.json` (`launch.mods_dir.present`) and warns that other mods may change the measurement. It refuses to start if a `virage*.dll` file from an earlier run is still there: delete it with the port closed. A port that calls no function of the DLLs it loads gets the startup patches from a thread of `virage.dll`; if the port loads it after the game showed its first screens, they come too late, and the run cannot reach the world.

When `virage.dll` is not in the game 90 s after launch (it writes `virage-loaded.txt` in the run folder as soon as it loads), the run stops with failure `hook_not_loaded` (code 20).

~~~powershell
uv run --locked python record.py --track virage-reference `
    --executable 'D:\darner\darner.exe' `
    --game 'D:\Game\game_scarlett_master.exe' `
    --mods-dir "$env:LOCALAPPDATA\darner\mods"
~~~

The runner waits for two background-load samples below the limits. A breach during capture marks the run `contaminated`. Defaults are 15% total CPU and 20% for the busiest GPU engine outside Victory. Adjust them with `--max-background-cpu` and `--max-background-gpu`.

Use `--wpr` from an administrator terminal to [capture a Windows diagnostic trace](development.md#diagnose-a-flyover-freeze).

See the [scenario guide](scenarios.md) and [results guide](results.md).
