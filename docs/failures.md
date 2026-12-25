# Failure codes

How to tell why a run did not complete, whether you start it with `record.py`
or host `virage.dll` yourself.

## `record.py` exit codes

A run that is not `complete` also has `failure.code` in `run.json`, next to the
human-readable `reason`. Test the code, not the wording of `reason`. A number
keeps its meaning once published; new causes get new numbers.

| Exit | `failure.code` | Meaning |
| --- | --- | --- |
| 0 | | Every pass completed |
| 1 | `internal` | Failure without a more specific code; read `reason` |
| 2 | `usage` | Invalid command line, track or local files. No run directory, so no `run.json` |
| 3 | | `status` is `contaminated`: every pass finished, under too much background load |
| 4 | `cancelled` | Interrupted by the operator |
| 10 | `scenario_error` | v0.7 only: `virage.dll` stopped the flight; `failure.event` is the [scenario error](#scenario-errors) |
| 11 | `startup_timeout` | The first pass did not end in time (`--startup-timeout`, plus the pass and 90 s) |
| 12 | `scenario_timeout` | A later pass did not end in time (the pass and 90 s after the previous one) |
| 13 | `game_exited` | The game process ended; `failure.game_exit_code` is its exit code |
| 14 | `frames_stalled` | v0.7 only: no frame presented for 12 s during a capture |
| 15 | `save_failed` | The port could not write a game save |
| 16 | `host_busy` | Background load stayed above the limits before the launch |
| 17 | `scenario_mismatch` | A run document is not the pass it stands for: its pass note names another pass, another track hash, or no track. Or the game started again in a new process after a pass was recorded (v0.7: the events did not match the track) |
| 18 | `frame_data` | The game ended normally without a run document for every pass, or one is unreadable |
| 19 | `tooling` | Load counters, Windows Performance Recorder or process cleanup failed |
| 20 | `hook_not_loaded` | `virage.dll` is not in the game: no `virage-loaded.txt` in the run folder 90 s after launch, or the runner could not load it into the port. Check that the port runs the game, then try `--load-dlls-env` or `--mods-dir` (see [Other ports](usage.md#other-ports)) |
| 21 | `run_invalid` | The VIrage DLL rejected a measured run (verifier, cancelled series, a result it could not write). `failure.game_exit_code` is 21, or `failure.pass` names the pass whose run document is not valid |
| 22 | `setup_failed` | The VIrage DLL could not start: route missing, game build not verified, hooks refused. `failure.game_exit_code` is 22 |

`failure.pass` is the 1-based pass that was running, when there was one.

## One table for every launcher

The numbers above are the only public exit codes. The in-game DLL uses the
same table when it ends the game itself (harness mode, `exit_after_run`), so a
launcher that starts the game with the DLL alone reads the same meanings:

| Game exit | Meaning |
| --- | --- |
| 0 | Every measured run valid, every file written |
| 21 | `run_invalid`: a measured run invalid, the series cancelled, or a result not written |
| 22 | `setup_failed`: the DLL could not start |
| Anything else | The game crashed or was closed from outside (`game_exited` when `record.py` runs it) |

Versions before v1.0 of the DLL (BenchFlight) used 2 and 3 for the last two
rows, which clashed with `usage` and `contaminated`.

Before it ends the game, the DLL calls the port's pre-exit callback if one is
registered (`virage_set_pre_exit_callback`, [`sdk/virage.h`](../sdk/virage.h)),
and waits at most 5 s for it. A callback that does not return in time is logged
(`pre-exit: … did not return within 5 s`) and the game ends with the same exit
code: the callback never changes it.

`VIrage-App.exe` is a tool, not a run: it exits 0 when its check
passes, 1 when a check fails (a run the verifier rejects, an INI with
warnings), 2 on a usage error and 3 when it cannot do its work (files,
counters).

## Hosting the v0.7 virage.dll without `record.py`

Since v1.0 a host starts the game with the VIrage DLL in harness mode and reads
the game's exit code (above) and the run documents. This section is for the
DLL of v0.7 (VIrage 0.7.x releases).

`virage.dll` runs inside the game and cannot set a process exit code: after an
error the game keeps running. The host reads `scenario.jsonl`, one JSON object
per line, and applies these rules in order:

| What the host sees | Outcome |
| --- | --- |
| `{"event": "finish", "name": "session"}` | Success |
| `{"event": "error", "name": …}` | The scenario stopped itself: see [Scenario errors](#scenario-errors). Nothing else follows |
| Neither, and the game process ended | Crash, or closed from outside. Report the process exit code |
| Neither, and no frame for 12 s | The game is frozen |
| No `scenario.jsonl`, or it stays empty | The flight never started, or is still waiting for the player. `victory.log` has the `virage:` lines of `virage.dll`; another script hook loaded in the same game can keep it from starting |

Keep your own timeout for each step: a scenario that is waiting writes nothing.
Passes that wrote `finish` / `flyover` before a failure are valid.

## Scenario errors

The `name` of an `error` event. Treat an unknown name as a failed scenario.

### Configuration (fix the track or the settings; retrying will not help)

| Name | Meaning |
| --- | --- |
| `invalid_pass_count` | `BENCHMARK_PASS_COUNT` is not 1 to 64 |
| `invalid_flight_route` | Duration, hour, step, start or end is invalid, or two route points coincide |
| `flight_path_unreadable`, `flight_path_invalid` | The camera path the runner wrote from the track cannot be opened, or is not a list of later samples of six numbers (2 to 36000) |
| `flight_path_start_mismatch` | The camera path's first sample is not the pass start |
| `invalid_flight_waypoint` | A waypoint cannot be read |

### Before the flight

| Name | Meaning |
| --- | --- |
| `player_or_scene_unavailable` | The player did not become playable in the world before the startup timeout |
| `player_unavailable` | No player character |

### During the flight (the pass is lost; a retry may work)

| Name | Meaning |
| --- | --- |
| `flight_position_mismatch` | The hidden character is not at the start of the pass |
| `camera_telemetry_unavailable` | The flight telemetry file cannot be written |
| `camera_not_on_route` | The rendered view stayed farther from where it was placed than the route covers in 0.25 s (at least 6 m; 15.3 m at 220 km/h) for a whole second, checked every second of the flight and at each quarter (a freeze alone does not count) |
| `flight_clock_readback_mismatch` | The game clock is not the requested hour |
