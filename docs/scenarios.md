# Benchmark tracks

A track is a TOML file that specifies a world-space route, its starting
conditions and one or more measured passes. Use `--track atlantic`,
`--track atlantic-day-night` or `--track path/to/my-track.toml`.

| Built-in track | Passes |
| --- | --- |
| [VIrage reference](../tracks/virage-reference.toml) | The common baseline, flown by the camera alone (`motion = "camera"`): four zones from [`tracks/zones/`](../tracks/zones/), about 300 m at 5 m/s each (51–60 s), then a recorded walk through Jason's house (46 s), half at 12:00 and half at 22:00; then a fast drive of 8.6 km twice, at 150 km/h (206 s) and at 220 km/h (140 s), each half at 12:00 and half at 22:00 |
| [Atlantic](../tracks/atlantic.toml) | Five-minute solo flyover at 22:00 |
| [Atlantic day and night](../tracks/atlantic-day-night.toml) | The same route at 12:00 and 22:00, with the same weather |

The game launches once per run and plays every pass in order. Before each
pass the character moves to that pass's start, then the pass applies its own
hour, weather, density and route. The run never uses a save: the game
starts a new game in an empty data folder, and only the first pass's
`[start_state]` is checked, because the game starts once. There is no retry: if the game crashes
or a check fails, the pass in progress fails and the run stops there. Passes
that finished before keep their results.

## Fly a track with the VIrage DLL alone

The in-game DLL can also fly a track without the runner: set `route = tracks\<name>.toml` in its ini (a path below the mod folder; included zones are read from the track's folder). Each pass becomes its own series folder, in order, with a generated `<part>-<pass>.flight` that the verifier checks like any route. The pass keeps VIrage's framing: the same points, 0.6 m eye height, -0.12 rad pitch, a 50° field of view unless the pass sets `fov_deg`, and the speed that fills the pass. Hour and weather changes (`hour_after_half`, `weather_after_half`, `hour_changes`) apply during the measured pass and are logged as `environment change during the pass`.

A recorded camera path (`[path]`) is replayed as recorded, without the eye offset, stretched to the pass's duration; the verifier checks every frame against the path itself.

The DLL refuses the whole track, and names the passes, when a pass needs what it cannot do yet: pedestrian or vehicle density, `[environment]` variables (the runner sets them before the game starts) and player anchors. `camera_nudge_s` is not needed, since the DLL drives the camera every frame; the report notes it.

A failed or cancelled pass ends the track. When a launcher names the series folder (`VIRAGE_SERIES_DIR`), each pass of a multi-pass track writes to its own subfolder, `pass_NN_<name>`. A pass lasts at most 600 s in the DLL, the limit of a `.flight` route, although track files accept up to 3600 s. Without a launcher-set `BENCHMARK_METRICS_DIR`, each pass points it at its own series folder: a collector inside the game that keeps the first folder it read only lands in the first pass, so launchers should set it once for the whole track.

## Route

~~~toml
[route]
motion = "camera"
start = [1876, 1611, 13]
waypoints = [[1874, 1549, 13.94], [1871, 1470, 13.94]]
end = [1874, 1125, 13.94]
~~~

`start`, `waypoints` and `end` are ordered world coordinates `[x, y, z]`.
Set Z for the intended route altitude. Supply up to 14 intermediate points.

### Camera mode

`motion = "camera"` is the default. Only the view moves: the character stays
hidden where the pass started, a scripted camera is placed on the route at
every tick and the world streams around it (VIrage moves the streaming focus
with it). The view moves by the average frame time, so the speed on screen
stays steady when frame times vary. `step_ms` (50–1000) is accepted and
ignored. Checks: view on the route (6 m during the flight, 2 m at
checkpoints) and screen faded in. Telemetry: `p<pass>-flight-camera.csv`.

The camera is the only motion. Tracks written for the former motions
(`actor`, which moved the character itself, and `position` and `smooth`, which
stepped it through scripted coordinates) still load: their routes are flown by
the camera, with `step_ms` 50–1000 (0 becomes 500).

The camera-only flight is the approach of
[GTAVI-Bench](https://github.com/Kiloutre/GTAVI-Bench). VIrage uses none of its
code: `virage.dll` places a scripted camera through the game's own script
functions instead of patching the game's camera. The report records the mode
in the route settings and in the scenario id (`camera-flyover-v1`).

## Passes

~~~toml
[[passes]]
name = "day"
seconds = 300
hour = 12
weather = "sunny"
pedestrian_density = 0.6
vehicle_density = 0.8

[[passes]]
name = "night"
seconds = 300
hour = 22
weather = "sunny"
weather_after_half = "fog"
~~~

Repeat `[[passes]]` in execution order. Each pass has a unique name.
Set `seconds` to choose a duration, or set `speed_mps` to request an
average speed in metres per second. For example, `speed_mps = 2.0` on a
486 m route gives a 243-second pass. VIrage divides the distance between the
configured points by the requested speed and rounds to whole seconds. A pass
must last between 8 and 3600 seconds. The report stores the requested speed and
the nominal average after rounding. Check the position telemetry for actual speed.

Choose `sunny`, `overcast` or `fog`. Use `hour_after_half` and
`weather_after_half` to change conditions at the midpoint. To change the hour
several times, list `hour_changes` instead of `hour_after_half`: up to 8
`[seconds, hour]` pairs, at times inside the flight. For example
`hour_changes = [[30, 22], [60, 12], [90, 22]]` after `hour = 12` flies 30 s of
day, 30 s of night, 30 s of day, then night to the end. Set `trace = true`
for movement tracing and a hang dump if presentation stalls. Set `fov_deg`
(10–125) to fly the pass with another vertical field of view than the default
50 degrees: a narrow one, say 15, shows far-away detail like a scope. The
report records it as `route.fov_deg`.

Without player input, the game cuts to its cinematic idle camera after about
76–86 seconds; the flight and the moves between passes count as no
input. Set `camera_nudge_s = 25` (5–600) to tap the right stick left then
right for 0.15 s each every that many seconds, from the moment the game is
loaded until the run ends, flights and moves between passes alike. When
passes set different intervals, the shortest one applies. The taps go through
Victory's emulated pad (`VICTORY_KEYS_FILE`), so the game counts them as
player input. The camera may settle a few degrees from where it started. The
report records the interval as `scenario.camera_nudge_s`. Runs start a new game
with the camera alone, which never cuts to the idle camera, so the runner sends
no taps: the setting is kept for older tracks.

The optional density settings request spawn multipliers between 0 and 1.
`virage.dll` applies them on every script tick of the flight. The requested values do not guarantee
a particular number of entities. The runner records observed counts at
checkpoints. Density has compile-time coverage and still needs in-game validation.

## Author a zone by playing

> **Not in v1.0.** The route scout (`record.py --scout`) came with the DLL of
> v0.7, which v1.0 removes. It comes back in the unified DLL in v1.1
> ([#106](https://github.com/VIrage-bench/VIrage/issues/106)). Recordings made
> with it still turn into tracks with `path_tool.py`, and the tracks made this
> way still play. This section describes the v0.7 scout.

The route scout helps place a route in the game. Start the game with it
instead of a benchmark:

~~~powershell
uv run --locked python record.py --scout --executable 'D:\Victory\victory.exe' `
    --game 'D:\Game\game_scarlett_master.exe'
~~~

The game starts as for a run, straight into the world with no save, but nothing
flies: you play, and the run folder's `scout\` holds what the scout writes. Close
the game to finish. Play to the start of a zone and press **F9** to mark the
player's position (`marks.jsonl`, a beep confirms).
`status.json` always holds the player's position, heading, height above
ground and camera direction. Lines appended to `commands.txt` place the
player: `hover X Y Z HEADING` holds them in the air there, facing the
heading, to see what a flight at that height shows; `tp X Y Z` puts them back
on the ground; `free` lets go; `time HOUR` and `weather NAME` change the
scene. The scout also logs what it does in `scout.log`.

The reference zones were made this way: start marked on the ground, the
route 12 m above it, the arrival 300 m ahead along the camera's direction,
both checked in the air. Where the ground drops, the route descends so that
it stays about 12 m above the ground at both ends.

### A zone from a recorded camera path

For a journey that turns, slows down and looks around, such as a walk through
a house or a road at speed, record it in the game instead of placing points.
It takes three steps. A recording is raw material: the run never reads it.
The track holds the cleaned path itself, so every run replays the same
numbers, and a change to the path shows in the track's history.

**1. Record (M, and N to drive).** In a `--scout` session, press **M** to
start (a beep), move and look as the run should, then press **M** again.
`path-<n>.csv` (the next free number, in the scout folder) holds where the
camera was and where it looked, every 0.1 s: `seconds,x,y,z,pitch_deg,yaw_deg`.

For a road, let the game drive: sit in a car, put a waypoint on the map and
press **N**. The character drives there on their own at about 160 km/h,
avoiding traffic and ignoring red lights, and a beep and `scout.log` say when
they arrive; without a waypoint they drive anywhere along the roads (`drive 200`
in `commands.txt` sets another speed). Press **M** to record, then **M** and
**N** again.

**2. Write the zone.** Create the track with its route and passes, without a
path yet:

~~~toml
[route]
motion = "camera"

[[passes]]
name = "day-night"
hour = 12
hour_after_half = 22
weather = "sunny"
~~~

**3. Clean the recording into the track.** `path_tool.py` reads the
recording and writes the cleaned path at the end of the track, in a `[path]`
table, with the command that made it in a comment above. Run it again to
replace the path; the rest of the track is kept.

- `walk` replays the recording at its own speed. It cuts the still seconds
  before and after to half a second (`--still-s`), then averages each
  position with its neighbours over 0.3 s (`--position-s`) and the view over
  0.5 s (`--rotation-s`): the walk stops bobbing and the view turns gradually
  even where the mouse moved in jerks. In a house at walking speed this cuts
  a corner by a few centimetres.

  ~~~powershell
  uv run --locked python path_tool.py walk path-1.csv tracks/zones/jason-house.toml
  ~~~

- `fly` keeps only the shape of a recorded drive, without its lane changes:
  it smooths the line over `--smooth-m` metres (40 by default), lifts it by
  `--height-m` (10), and flies it at a constant `--speed-kmh` (180) for
  `--seconds` (default: the whole drive), looking `--look-ahead-m` (60) ahead
  and `--pitch-deg` (-6) down, a sample every `--step-s` (0.1 s). It refuses
  a drive too short for the flight asked for.

  ~~~powershell
  uv run --locked python path_tool.py fly path-10.csv tracks/zones/fast-drive.toml --speed-kmh 180 --seconds 120
  ~~~

  A pass can then fly the same path at another speed: `speed_mps` (or
  `seconds`) in the pass stretches the replay to fit, the path and its views
  unchanged. Without either, the pass keeps the path's own duration.
  `fast-drive` flies its path at 150 km/h, then at 220 km/h. Above
  200 km/h the game sometimes fails to spawn vehicles in time, so roads may
  look emptier in the 220 km/h pass: that is the streaming limit the pass
  shows, not a fault of the run.

Then include the zone in a track (see below) and run it. The camera goes
through the samples on a Catmull-Rom curve and turns between them; nothing
else is changed. A path needs `motion = "camera"` and replaces `start`,
`waypoints` and `end`. The pass lasts as long as the path (8 s to 1 hour), so
its passes set no `seconds` or `speed_mps`. The path is part of the track's
fingerprint and the report records its hash and sample count; the pass id is
`camera-path-v1`. The runner hands the path to `virage.dll` as
`p<pass>-path.csv` in the run folder. A path that cannot be read stops the
pass with `flight_path_unreadable` or `flight_path_invalid` (see
[Failure codes](failures.md)).

## Tracks made of tracks

A track can list other tracks instead of describing a route. The included
passes run in order in the same game launch.
[VIrage reference](../tracks/virage-reference.toml) is built this way: run
it with `--track virage-reference` to produce the common baseline. It includes six
zones from [`tracks/zones/`](../tracks/zones/) and sets `motion = "camera"` for
all of them.

~~~toml
[override]
camera_nudge_s = 25
vehicle_density = 0.8

[environment]
VICTORY_WINDOW_MAX = "1"

[[include]]
track = "atlantic-day-night"
passes = ["day", "night"]

[[include]]
track = "zones/downtown-high"
~~~

- `track` is a path relative to the including file, without `.toml`.
- `passes` picks some passes of that track. Leave it out to include them all.
- An included track can include others in turn. A track that includes itself,
  or the same pass twice, is rejected.
- `[override]` imposes `camera_nudge_s`, `pedestrian_density`,
  `vehicle_density`, `trace` or `fov_deg` on every included pass, and `motion` on every
  included route (for example `motion = "camera"`). When tracks are nested, the outermost one wins.
- `[environment]` adds variables to every included pass and wins over theirs.
  Since all passes share one launch, the included tracks must end up with the
  same variables.
- A pass that sets no weather keeps the weather the previous pass left. Set
  `weather` on every pass of a reference track.

`run.json` records the top track's name and a fingerprint of the whole tree
(`track.sha256`). Each entry of `passes` records the included track that
supplied it (`part`) and that file's own hash (`part_sha256`).

## Port environment

Add an optional `[environment]` table with string values.

~~~toml
[environment]
VICTORY_WINDOW_MAX = "1"
~~~

The variables apply only to the port processes for that track. VIrage reserves
the variables it manages for game paths, input, `virage.dll` and measurement.
The report lists the explicitly set variable names.
