# VIrage architecture

VIrage is a deterministic city-flight benchmark for title build 1.0.2.1
(`game_scarlett_master.exe`). It runs as `VIrage.asi` (and `virage.dll`),
a Windows x64 DLL that any Xbox-Series-to-PC compatibility layer (Kelvaroq,
VODKA, Victory, Legend, others) loads from its `mods\` folder or DLL list. Every port gets the same flight, the same
pinned environment and the same measurement, so results from different ports
can be compared.

This document describes how the mod is built and why. `docs/AUDIT.md` lists
the review findings and their fixes; `docs/ROADMAP.md` lists what is done
and what is still open.

## 1. Constraints

- **Port-independent.** No port API is trusted. The mod finds the title
  image itself, verifies the build byte by byte and talks only to the
  title.
- **Interactive play.** There are two entry detours in title code (camera
  commit, script tick). Unattended direct boot is described in section 4.
  No DXGI, D3D12, swap-chain or
  input hooks. No remote-thread injection. No game file is written. The
  game settings are only read (memory reads, no title call); VIrage
  never changes them and never touches the settings file.
- **Deterministic.** The same route, the same speed profile, pinned time of
  day, locked weather, depth of field off, and the player carried along so
  that streaming follows the camera.
- **Honest numbers.** The CSV is the source of truth. Every derived number
  in the JSON can be recomputed from it, and any invalidating event makes
  the run `INVALID` with a reason.
- **Offline-proven first.** Every part is covered by offline unit tests
  against a simulated title, synthetic PE images and in-process hook
  targets. Live runs come on top: the first ones ran in Legend v0.3.0,
  started through the port's test bridge in an isolated copy of the port.
- **Free software.** GPL-3.0-or-later. No game files, assets or proprietary
  SDKs in the repository.

## 2. Stack decision

| Choice | Reason |
|---|---|
| Rust 2024, `windows-sys` 0.59 | Memory safety outside the few `unsafe` blocks, which are documented one by one (`clippy::undocumented_unsafe_blocks`). No C++ runtime and no hooking library to vendor. |
| Static CRT (`.cargo/config.toml`: `+crt-static`) | The `.asi` must not need the Visual C++ Redistributable. `tools/package.ps1` checks the import table: no `vcruntime*`, `msvcp*`, `ucrtbase` or `api-ms-win-crt-*`. |
| `cdylib` + `rlib` | The same code is the DLL and the unit-test library. |
| Own entry-detour engine (`hook.rs`) | Two hooks with exactly verified prologues need about 300 lines. A general hooking library would bring a disassembler and policies (chaining, trampolines for any prologue) that this mod must not use. |
| `model` crate without Windows APIs | Route parsing, statistics, report schema, hashing, verification and HTML are pure functions with full offline coverage. The runner uses the same crate. |
| MSRV 1.88 | Declared in `Cargo.toml` and enforced by clippy's `incompatible_msrv` lint. The workspace is built and tested with Rust 1.98.1; a CI run with 1.88 itself is still open (`docs/AUDIT.md`). |

Release profile: `lto = "fat"`, `codegen-units = 1`, `panic = "unwind"`.
Unwinding stays enabled because every hook callback catches panics with
`catch_unwind`; a panic never crosses into title code.

## 3. Crates

| Crate | Output | Content |
|---|---|---|
| `crates/model` | library | Routes (`route.rs`), INI (`config.rs`), frame statistics (`stats.rs`, `analysis.rs`), run and series documents (`report.rs`, `series.rs`), the invalid reasons (`reasons.rs`), frame-generation and background-load records (`framegen.rs`, `background.rs`), game settings, presets and the seal (`settings.rs`), integrity verification (`verify.rs`), the run files of a series folder (`folder.rs`), privacy redaction (`privacy.rs`), offline HTML report (`html.rs`) |
| `crates/asi` | `virage.dll`, shipped as `VIrage.asi` | Everything that runs inside the title process |
| `crates/gui` | `VIrage-App.exe` | Native Windows companion GUI and cross-platform CLI (`verify`, `report`, `check-ini`, `check-idle`, `resolve-track`) |

## 4. Loading

`DllMain(PROCESS_ATTACH)` does three things under the loader lock:
`DisableThreadLibraryCalls`, it pins the module
(`GetModuleHandleExW(PIN)`), and it starts one worker thread. There is no
file I/O and no waiting in `DllMain`. ASI loaders that call
`InitializeASI` get the same single start, guarded by an atomic flag.

The worker and mapped callback share one snapshot of the module's ini and
environment overrides. With effective `auto_start` and `exit_after_run` both
enabled, Victory or Kelvaroq can install direct boot before title execution.
The 11 extra sites in `title/direct.rs` skip the front-end, story introduction,
script fade-outs, save loading, story save writes and HUD for the process
lifetime. Profile writes continue. The title's own writer publishes a nearby
script filter to all four readers, so there is no race to replace a live slot.
Worker fallback skips these patches because the writer may already have run
and the file worker patch changes a call's return address. A callback that
returns 1 leaves preparation unclaimed and logs the reason. The worker can
then claim a discovered image without waiting for a thread to start inside
the title. A port can run title code on threads that started elsewhere.

The module must stay pinned: hook thunks call into it for the life of the
process. If pinning fails, the worker logs it and installs no hook at all
(`module_pinned()`).

No `CreateRemoteThread` injector exists, and none is planned. Ports without
a `mods\` loader are covered by roadmap item A2 (an optional standard proxy
DLL) and A3 (a three-line `LoadLibraryW` for port developers).

## 5. Image discovery and build verification (`image.rs`)

The mapped callback checks both code anchors at the supplied base. Victory
maps a DLL whose PE header can differ from the original executable, so the
callback uses the same anchor check as the worker's final scan. All required
code sites and globals are verified before direct boot applies any patches.

The worker reuses a completed preparation or tries the port's base hint
first. Without a usable hint it searches in this order:

1. the preferred base `0x140000000`,
2. the process module handle (ports differ: some return the game, some their
   own executable, some `NULL`),
3. every allocation start of a `VirtualQuery` walk whose PE header carries
   the exact identity of the build: machine, timestamp, `SizeOfImage`,
   checksum and entry point,
4. if no header matches (headers rewritten, wiped or never mapped): the two code
   anchors at their fixed page offsets inside executable memory.

A matching header is not enough on its own: the code anchors must match
too. Otherwise the image is mapped but not yet decrypted or relocated, and
the worker keeps polling. It backs off from 0.25 s to one probe every 2 s,
for up to `image_wait_s` (0 waits forever). The build check then compares every
hooked and every called code site byte for byte. A foreign patch on a site
(`jmp`, `call`, `int3`, ...) is reported with its kind and target and
disables VIrage for the session. VIrage never chains onto another
tool's hook.

## 6. Hooks (`hook.rs`)

| Hook | Thread | Purpose |
|---|---|---|
| `camManager::CommitRenderedFrame` | render | one call per engine frame: the frame clock, and the camera pose of the flight is written into the `camFrame` |
| `scrThread::UpdateAll` | main, between script ticks | title calls that must run on the game thread: player follow, collision, teleport, time, weather |

A hook replaces the first instructions of the function with `jmp rel32` to
a thunk allocated within ±2 GB. The thunk works in three steps:

1. It saves rax, rcx, rdx, r8–r11 and xmm0–xmm5.
2. It calls the Rust callback, which may change argument registers.
3. It restores every register, runs the stolen prologue and jumps back.

The stack layout and the return address seen by the original function are
unchanged. The thunk has registered unwind data (`RtlAddFunctionTable`), so
stack walks and SEH dispatch from inside a callback reach the title's
caller.

Only the exact, verified prologue is stolen, and only if every stolen
instruction is position-independent and known to the decoder. The 5-byte
patch is written by `patch_code`, which follows these rules:

- **One patcher at a time.** It takes a process-wide lock first. Two threads
  that suspend each other would both stop for good.
- **Every other thread is suspended.** No thread may stand inside the bytes
  to patch. A thread whose registers cannot be read counts as "maybe inside"
  and the patch is retried.
- **The entry bytes are compared again while all other threads are
  stopped.** If another tool patched the entry after VIrage's own check,
  the result is `Changed` and nothing is written.
- **Nothing in the suspended window allocates or takes a lock.** A suspended
  thread may hold the heap lock. All buffers, including the 16-byte-aligned
  `CONTEXT`, exist before the first `SuspendThread`.
- **W^X.** The thunk block is never writable and executable at the same time.

Hooks are never removed. Their callbacks check a `disabled` flag that
setup failures set, and then return at once.

## 7. Threads and locks (`runtime.rs`)

| Thread | Work | Locks |
|---|---|---|
| render (camera hook) | `Engine::on_frame`: frame clock, phase changes, camera pose | engine lock for the call (memory reads only, no title calls); refreshes the status copy with `try_lock` |
| main (script hook) | executes the engine's order (follow, restore, environment); in harness mode with exit, the start-up skip (section 8) | copies the order under the engine lock, releases it, calls the title holding only the script lock (`try_lock`: a re-entrant tick is skipped), returns the ack under the engine lock |
| worker | setup, series loop, files | engine lock only for short operations: start (with a plan built beforehand), cancel, watchdog, taking the result |
| sampler (below normal priority) | memory telemetry every 0.5 s, background load every 1 s | reads only the status copy |
| ETW consumer (below normal priority) | counts this process's DXGI present events | none |
| overlay (below normal priority) | the status panel: its window, a 250 ms timer, layout and GDI drawing | the board lock for a copy of the worker's view; reads only the status copy |
| log | — | the queue lock; only the worker writes the file |

The worker never polls the engine lock. A preempted worker therefore cannot
stall the render thread inside the hook. No lock is held across file I/O,
and no file I/O runs on a title thread.

### Live status overlay (`overlay.rs`)

A panel at the top right of the game's client area (16 px inside, scaled
with the window's DPI) says what happens and what comes next (ROADMAP
C1-C3). It is never drawn into the title's frames: DXGI `Present` and the
D3D12 queues stay untouched. It is a layered popup of its own
(`WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE |
WS_EX_TOOLWINDOW`, alpha 232), so it takes neither a click
(`WM_NCHITTEST` gives `HTTRANSPARENT`) nor the focus (`WM_MOUSEACTIVATE`
gives `MA_NOACTIVATE`), and it has no taskbar button.

Its thread starts before the setup, so a failed setup is shown too, and
updates the window four times a second from two sources: the board the
worker writes (route, plan, stage, warnings, a short notice) and the
engine's status copy (phase and progress of the run in flight). It never
takes the engine lock. The panel is shown only while the foreground window
belongs to this process; that window is the only one it looks at, so no
other window of the desktop is listed or named.

| Stage | Shown |
|---|---|
| setup running | nothing |
| setup failed | 30 s, and again for 30 s at every press of the hotkey |
| harness mode, waiting | until the series starts |
| ready | 20 s |
| preparing, warm-up, recording, restoring, writing, pause | while they last |
| finished | 90 s |
| notice (a refused hotkey) | 6 s |

`overlay = between_runs` hides the panel while a run measures and in the
last 2 s of the warm-up before it, so the composition change of hiding it
has settled when the measurement starts. Every run records the mode in
effect (`off` when the window could not be made, with a note) and whether
the panel was on screen at any update while the run measured; a panel that
was still on screen at the update that hides it counts as on screen.
A panic in the overlay hides it for the rest of the session; the runs go on.

## 8. One run

The engine (`engine.rs`) is a state machine driven by engine frames, script
acknowledgements and the worker. Its phases:

1. **Warm-up.** The camera cuts to the route start and hovers there. The
   environment lock and the player follow are established. The warm-up
   lasts `warmup_s` of unpaused time, with the last second free of
   streaming waits. A pause, or a single frame longer than 10 s, starts
   that clock over (the stall is noted, not failed: the warm-up exists to
   absorb the first loads). It is never measured; its spikes feed the
   cold-cache check. It fails with `world_not_settled` when it has not
   ended after `warmup_s` + 60 s, and with `weather_not_applied` when the
   title does not know the requested weather.
2. **Measuring.** One sample per engine frame, deduplicated by the title's
   frame QPC stamp. Route time advances with frame time, except during
   streaming waits (`sys_pause` bit `0x02`), which freeze the route and are
   kept as frames. A user, menu or system pause, an engine stall, a
   streaming wait over `max_streaming_pause_ms` (or any wait with
   `strict_sys_pause`) invalidates the run.
3. **Restoring.** The camera holds the last pose while the script thread
   returns the player to the exact start position with its original
   collision state, then restores time, weather, wetness and depth of field
   to the values found before the first change.
4. **Releasing.** For a few frames the camera is handed back to the title
   with the cut flag set. Then the phase is `Done`.

The restore is retried for up to 90 script ticks; for example, a player who
sits in a vehicle cannot be teleported. If the player cannot be returned,
the run is `INVALID (restore_failed)`. Collision that could not be switched
back on stays owed and is repaired as soon as the player is on foot again.
While that debt is open, no new run binds the player.

A watchdog ends a run when no engine frame has arrived for 15 s. A
measurement that is already complete stays valid. A series stops after
`user_abort`, after a hotkey press at any time during the series (the press
is sticky), and after a fatal skip (`internal_error`,
`previous_run_not_restored`).

### Series

`warmup_runs` prewarm runs (`auto` = one when `measured_runs > 1`) fly the
whole route so that shaders, PSOs and assets are cached. They are written
as `prewarm.*` with `"is_warmup_run": true` and never enter the series
statistics. Then `measured_runs` runs follow, with `between_runs_pause_s`
between two runs. Every run records whether it was the first flight of its
game process (`first_flight_in_process`); the series summary lists such
measured runs as `cold_start_runs`, with a warning, because the title's
caches started cold.

In harness mode (`auto_start`, `VIRAGE_AUTO=1`) the series starts once
the world has been live for `auto_start_delay_s`. The wait for a live world
has no limit of its own: the outer harness's timeout ends a session whose
world never comes up, and the log notes every minute of waiting. With
`exit_after_run` the process exits with 0 (all measured runs valid),
21 `run_invalid` (a run invalid, the series cancelled or a file not written: run files,
the route copy, the series summary or `report.html`) or 22 `setup_failed`. These are the runner's numbers
([Failure codes](failures.md)): a launcher reads the same table either way.

A series can also be flown with one process per run (the runner's "fresh
process" mode). Each process gets `VIRAGE_SERIES_DIR` (the shared
folder), `VIRAGE_RUN_INDEX` (its first run number) and
`VIRAGE_SERIES_RUNS` (the runs of the whole series, written as
`run.of`). Every process writes the series summary and `report.html` over
all run files of the folder, so the last one leaves the summary of the
whole series. A process that flies only the prewarm run
(`VIRAGE_RUNS=0` + `VIRAGE_WARMUP_RUNS=1`) exits by that run's
validity; it gets `VIRAGE_SERIES_DIR` and `VIRAGE_SERIES_RUNS`
too, because every document of a series names the same `run.of` and the
verifier fails a folder whose documents disagree.

### Start-up scripts (`startup.rs`)

After a fresh start the title runs its story introduction: the script
`story000` (`joaat("story000")` = `0x5B5EEFFE`) and a second script beside
it (`0x72E73A29`, name unknown). Left running, it changes what is measured.
In Legend v0.3.0 the route `city_60s` drew 850 to 1,760 draw calls a frame
while it ran and a median of about 7,500 once it was ended, with the same
settings (`docs/AUDIT.md` #95). About 100 seconds after the world appeared
it also took the player over (#93).

The start-up skip ends both scripts the way the port's own benchmark does:

1. It waits until there is a local player and `CAM::IS_SCREEN_FADED_OUT`
   returns false.
2. Every running thread of either script (id not 0, state below 5) is
   ended through its own vtable entry `+0x50`: the entry the scheduler
   calls for threads in state 5 or 6, and the one the title's own "end
   every script" loop calls for every thread. At most 16 such calls in
   all.
3. `CAM::RENDER_SCRIPT_CAMS(0, 0, 0, 1, 0, 0)` hands the camera back, at
   once and again 4 script ticks later.
4. After 25 script ticks in which neither script ran, the skip is done. A
   script that starts again is ended again, and the count starts over.
   When the 16 calls are used up, the skip gives up and names the script
   that still runs.

The skip runs on the main thread inside the script hook, before
`scrThread::UpdateAll`, and only in harness mode with `exit_after_run`:
that session ends after the series, so no story loses its introduction.
The worker waits for the live world and the end of the skip, then for the
settle time, and puts the outcome into the notes of every run of the
series. Without that mode nothing is ended: every run that starts while
either script runs gets a note. It says the run is not comparable with
runs without the introduction and, in a player flight, that the
introduction can take the player over.

Each kill call is guarded. The thread must still have the same id and
script hash and a state below 5. Its vtable must be 8-byte aligned inside
the image's `.rdata`, and the entry must lie in `.text`. The thread list is
read through `ReadProcessMemory`. The reference also masks
`Story000_StartContentMode`; that part is not ported, because it never
triggered in the reference's logs (known limit, `docs/AUDIT.md`).

## 9. Measurements

| Quantity | Source |
|---|---|
| frame time | the title's own engine-frame QPC stamp (`.data`, written once per frame by the timer update); the dt between two committed frames |
| frame statistics | `model::stats`: average, P50/P95/P99/P99.9, both "low" definitions (percentile and average of the slowest 1 % / 0.1 %), adaptive stutter (time share of `dt > 2 ×` rolling median), hitches > 50/100/250 ms, top-3 spikes with flight second and position, dP95 |
| memory | DXGI `QueryVideoMemoryInfo` of the adapter the title renders with (process-local VRAM, shared memory, budget), `K32GetProcessMemoryInfo` (working set, private commit); 0.5 s grid |
| frame generation | DXGI ETW events of this process (see below) |
| background load | other processes' CPU, RAM, VRAM and GPU engine load, 1 s grid, plus a 1 s baseline before the run (see below) |
| game settings | the title's settings manager, read only, at the start and at the end of the measurement (see below) |
| system | OS build, CPU, cores, RAM, every hardware GPU with its exact driver version (registry, DXGI) |

**Frame generation without a hook.** `dxgi.dll` logs `Present_Start`
(event 42) and `PresentMultiplaneOverlay_Start` (event 55) for every
present, provider `Microsoft-Windows-DXGI`. VIrage runs a real-time
ETW session filtered to its own process ID. It counts the presents of the
busiest swap chain in the measured window `(start, end]` and divides them by
the title frames. A ratio ≥ 1.5 means frame generation is on, with the
multiplier rounded. Lost events or lost buffers, queried from the session
itself, make the result `unavailable`. So do missing rights: an ETW session
needs a member of "Performance Log Users" (the advised way) or an
administrator.

The kernel's per-process present statistics (`D3DKMTQueryStatistics`) were
measured and rejected: they stay 0 for windowed flip-model swap chains.

**Background load without names.** Processes are counted with
`K32EnumProcesses` (IDs only). CPU comes from `GetSystemTimes` /
`GetProcessTimes`, RAM from `GlobalMemoryStatusEx` and the title's own
working set. VRAM and GPU come from PDH
`\GPU Process Memory(*)\Local Usage` and
`\GPU Engine(*)\Utilization Percentage`. Only the numbers in the instance
names are parsed: process ID, adapter LUID and engine index. Only the
title's own process is left out; every other process, a runner included,
counts as background. `Dedicated Usage` was measured and rejected: it
reported 74 GB on a 16 GB card.

The others' RAM is `total − available − the title's working set`. It
therefore also holds the kernel, the drivers and the part of the title's
own memory that is outside its working set, and reads high even on an idle
machine. The verdict uses available RAM only.

The GPU engine counters are attributions, not exclusive shares. In the
first live run, other processes read 82 to 99 % of an engine while the
title rendered on it at an unchanged frame rate. So every sample keeps
three numbers: the others' busiest engine (`gpu_other_pct`, as Task
Manager shows it), the title's busiest engine (`gpu_game_pct`) and the
others' share of that same engine (`gpu_contention_pct`). The verdict uses
the contention, and only in samples where the title's and the others'
share of the engine add up to at most 105 %; the other samples are kept
and counted as overlapping, but they decide nothing.

Windows itself works for the title: its `System` process pages and zeroes
memory, its `Memory Compression` process compresses it, and `dwm`, the desktop
compositor, puts the title's frames on the screen. This work would count
against a PC on which no other program runs (#47). PDH therefore also reads
`\Process(<name>)\% Processor Time` for exactly these three instances, and no
list of processes. They stay part of `cpu_other_pct` and are recorded beside
it (`windows_system_cpu_pct`, `windows_memory_compression_cpu_pct`,
`windows_dwm_cpu_pct`); the verdict uses the average without them
(`cpu_other_without_windows_avg_pct`). When Windows gives no value, nothing is
taken out. `dwm` draws every window, so a video beside the title also raises
it; the program that plays the video still counts with its own load.

Older documents have fewer columns and are still checked by their own rule:
with 11 columns all of the others' CPU load counts, with 13 columns all of it
except `System` and `Memory Compression`.

`pdh.dll` and `dxgi.dll` are loaded at run time from `System32` only
(`LoadLibraryExW` with `LOAD_LIBRARY_SEARCH_SYSTEM32`), never from the
game's folder, and neither is in the import table.

A run is `ELEVATED_BACKGROUND_LOAD` if any of these holds:

- other processes' CPU average, without `System`, `Memory
  Compression` and `dwm`, ≥ 5 %,
- their average share of the title's busiest GPU engine ≥ 5 % (consistent
  samples only),
- their VRAM average ≥ max(1 GiB, 15 % of the card),
- or available RAM drops below 1 GiB.

Otherwise it is `CLEAN`. The reasons are numeric.

### Game settings, presets and the seal

**Reader** (`asi/src/settings.rs`). It follows the title's own pointers:

1. the `.data` holder pointer;
2. the settings manager at holder `+0x08`, whose vtable must be this
   build's manager vtable;
3. the *current block* at manager `+0x848`: `0x6F8` bytes, the block the
   title reads its settings from, whose vtable must be the block vtable;
4. the two change flags at manager `+0x2488` (a change waits for the next
   update) and `+0x248B` (a change waits for a game restart);
5. the applied output size, the final render size and the applied scaling
   mode, from the `.data` globals their only writers fill.

The title may apply a change on its own thread meanwhile, so a copy counts
only when two reads in a row agree (five tries, 2 ms apart). Every address
is proven by twelve code sites (section 12). They are checked byte for byte
at start-up together with two manager vtable slots and the six globals. A
mismatch switches off the settings reader only, never the benchmark: the
runs then record `settings.status = "unavailable: settings reader off:
..."` and cannot be validated.

**When.** The worker reads the settings at its first poll in the
`Measuring` phase and at its first poll after it (polls are 20 ms apart).
It also reads them once before every run, to log the settings and the
preset problems it can already see.

**Decoding** (`model/src/settings.rs`). The block is decoded into:

- the 117 members of the title's reflected `graphics`, `advanced` and
  `video` structures. Offset, type and name come from the title's
  reflection data; every name is checked against the Jenkins
  one-at-a-time hash the title stores with it.
- the base profile at block `+0x6F0`: `0xDEADBEEF` = Series S, `0xBEEFBABE`
  = Series X.

The run document stores the decoded members, never the raw block.

**Base profile and ports.** The title picks the base profile from its
device query `FUN_1455DEB88`. It reads the registry value
`HKLM\Software\Microsoft\Windows NT\CurrentVersion\OEM` `ConsoleMode` and
maps `0x60` to device type 6, Series S. Without that value the device is a
PC (type 1). Every type but 6 gets the Series X profile. A port that does
not report a Series S therefore always runs with the Series X base profile.

**Fingerprint.** `settings.fingerprint` is SHA-256 of
`benchflight.settings.v1\n` plus the canonical JSON of the base profile and
every member except display calibration and the adapter and monitor choice
(`NOT_FINGERPRINTED`: HDR brightness values, black level, gamma,
`adapterIndex`, `outputIndex`).

- `fingerprint_short` is `cfg#` plus its first 12 hex digits.
- The label reads, for example, `1440p | Render 1706x960 | Base:X | RT:Low |
  Hair:High | MB:Off | FG:Off | cfg#...`.

**Presets** (`preset` in `VIrage.ini`).

| Preset | Output | Base profile |
|---|---|---|
| `custom` (default) | any | any; always sealed `CUSTOM / UNRANKED` |
| `1080p-standard` | 1920x1080 | Series S |
| `1440p-high` | 2560x1440 | Series X |

A run meets `1080p-standard` or `1440p-high` only if every rule below holds.

- **The run**
  - The run is valid.
  - Frame generation was measured off. "Not verified" also fails.
- **The prewarm run**
  - A valid prewarm run came before it (`warmup_runs = 1`, or the series
    folder's `prewarm.json` from an earlier process of the same series).
    It must be an intact prewarm document of the same route and port
    executable.
  - Its settings were read, and its fingerprint equals this run's.
- **The settings at the start of the measurement**
  - Base profile and output size are the preset's.
  - The output setting is the applied output size.
  - Motion blur is off.
  - The render size is known.
  - The scaling-mode setting is the applied one.
  - No change waits for the next update or for a restart.
- **The settings at the end of the measurement**
  - They were read and nothing changed.

The seal is one of the following:

- `VALIDATED · 1080P-STANDARD` or `VALIDATED · 1440P-HIGH` when every rule
  holds;
- `CUSTOM (NON-COMPLIANT: <reasons>)` when one does not;
- `CUSTOM / UNRANKED` without a preset;
- `NOT RATED (prewarm run)` for a prewarm run.

The seal and the label appear in the JSON (`settings`), in the CSV header
(`# settings_seal`, `# settings_fingerprint`), in the TXT, in the series
summary and in `report.html`. Everything derived (fingerprint, label,
changes, compliance, seal) is covered by `report_sha256` and recomputed by
the verifier from the stored members.

**Comparing.** `settings::compare` puts runs side by side: every
fingerprinted member, the base profile, the applied output, render size and
scaling mode, and the frame-generation state.

- `FAIR MATCH (Identical Settings)`: all of them are equal.
- `SETTINGS MISMATCH`: lists every differing item with the value of each
  run.
- `SETTINGS UNKNOWN`: a run has no settings.
- Differences in display calibration are listed as "not compared".

The series summary compares its valid measured runs. `report.html` also
compares each side with side A.

**`enforce_preset` is not implemented.** Applying a preset cannot meet the
rules above:

- **The base profile is not a setting.** It follows the device query, so no
  settings change turns a Series X base profile into Series S.
- **Restart-bound changes.** A change the title marks as needing a restart
  goes to the restart block (`+0x1638`) and sets `+0x248B`. The apply
  (`FUN_142246720`) does nothing while that flag is set. Such a change takes
  effect only after the game restarts.
- **The title's own setter.** Any other change means calling the setter
  (`FUN_142244BF0`) with a complete settings block, which also holds
  pointers and a string the reader does not decode. It also means running
  the listeners of the apply. Which of the title's paths then write the
  settings file was not verified, and VIrage must never write it.
- **Writing the block directly.** This would bypass the apply. The output
  and scaling globals and the renderer would keep the old values while the
  block showed the new ones.

## 10. Outputs

Each run writes three files, atomically (temp file plus rename):

- `run_NN.csv`: `# key: value` meta lines, then `frame_idx, elapsed_ms,
  dt_ms, inst_fps, pos_x, pos_y, pos_z, sys_pause, live`, one row per
  measured frame.
- `run_NN.json`: schema `virage.run` version 1 (legacy `benchflight.run`
  accepted across 1.x), documented in `docs/schema/run.v1.schema.json`. A
  unit test keeps the schema file and the validator in step.
- `run_NN.txt`: a short plain-text summary.

The CSV is written first and parsed back. The statistics in the JSON are
computed from exactly those parsed rows, so a verifier recomputes the same
numbers from the file.

Integrity is a set of public SHA-256 hashes. There are no secret keys, and
the hashes do not claim to be a signature.

- The integrity block holds `mod_sha256`, `port_binary_sha256`,
  `route_sha256` and `csv_sha256`.
- `report_sha256` covers the canonical JSON: sorted keys, everything except
  the free-text `notes` and the hash itself. New members are covered
  automatically.
- `verify.rs` recomputes the following:
  - every hash; a run document without its CSV fails;
  - the statistics, from the CSV, and every row's `inst_fps` text;
  - the route members (name, mode, warm-up, duration, speed, length,
    waypoints, the environment the INI asked for), from the route file;
  - the route path, from the route file, and the route time, summed from
    the CSV's frames: a valid run must have flown the whole route;
  - the frame-generation and background records;
  - the settings record (fingerprint, label, changes, compliance, seal),
    from the stored members;
  - the CSV meta lines;
  - the fixed constants of this mod version (measurement, definitions,
    cold-cache and telemetry parameters) and the INI rules of the run
    (no streaming stall in a strict run, none longer than
    `max_streaming_pause_ms`);
  - the privacy rule: no absolute path in any string.

  It reports each check separately. `VIrage-App verify` runs it on
  files and folders. Documents written by earlier pre-release builds do not
  pass: the format gained members on the way to the first release.
- A series ends with `series_summary.json/.txt`: mean, median, min, max and
  run-to-run spread of the measured runs, the prewarm runs listed apart, and
  the hashes of every run document.
  - `comparability` states whether the results can be compared. It covers
    the runs behind the aggregates, the valid measured runs; a skipped or
    invalid run keeps its own values in its row.
    - `frame_generation` is the one state of all runs (`FG:Off`,
      `FG:x2`, ...) or `MIXED` / `FG:?`.
    - `system_cleanliness` is `CLEAN`, `ELEVATED_BACKGROUND_LOAD` (with
      `elevated_runs`), `INCOMPLETE` (some runs not sampled) or
      `NOT_SAMPLED`.
    - `settings` is the verdict of `settings::compare`, with the differing
      keys in `settings_differences`.

    Each problem also adds a warning.
  - Each row carries the run's seal and `cfg#` fingerprint.
  - The verifier recomputes the block (`comparability_recomputed`) and
    every other member of the summary from its run documents
    (`summary_recomputed`); `runs_planned` must equal every run's `run.of`.
- The run files of a folder are checked as one series
  (`verify::verify_membership`), with or without a summary, because a
  summary rebuilt from tampered files would agree with them:
  - `file_names`: `prewarm.json` holds the prewarm run and `run_NN.json`
    run NN;
  - `no_duplicates`: no two runs share `report_sha256`,
    `measurement_start_utc` or a run number, no two runs with frames share
    `csv_sha256` (skipped runs write identical header-only CSVs), at most
    one prewarm run;
  - `one_series`: one `run.series_id`;
  - `run_numbers`: no gap before the last run, none beyond `run.of`; runs
    missing at the end are an `INFO` (a cancelled series looks the same);
  - `summary_present`: a complete series has its summary;
  - `prewarm_reference`: every `prewarm_ref` names the prewarm document of
    the folder.

  `folder::series_problems` collects these failures, the failures of the
  summary check and the unreadable files for the report page.
- Then `report.html` (`html::render`): every run is read back from disk
  (JSON, CSV, the route file of the folder) and checked by
  `verify::verify_run` first, so the page shows exactly what a reader
  receives, with the verdict per run. Every folder is checked as one series
  too (`html::render_checked` with one `SideCheck` per side); each problem
  is a `SERIES CHECK FAILED` warning, and the verification line of the
  footer and the graphic claims "verified" only when every run and every
  series check passed. A page rendered without series checks says that the
  series folder was not checked. The page is one file: no network,
  no external resource (Content-Security-Policy `default-src 'none'`).
  - The run table shows each run's seal, with the settings label as
    tooltip.
  - The comparison has a "Game settings" row: each side's own verdict and,
    for every side, `settings::compare` against A over the valid measured
    runs of both sides. A side without such a run is `SETTINGS UNKNOWN`,
    never a match.
  - Every differing setting is listed in a table with the values of each
    side.
  - The comparison graphic shows the frame times of the runs shown (with
    the page's zoom and scale) and the main metrics, seals and settings of
    every side, then a "System" block per side: CPU (brand string without
    trademark signs, generation prefix and clock) and its logical cores,
    RAM, the GPU the title rendered with, its dedicated VRAM, the driver
    and Windows (`html::system_json`). The GPU is the adapter the memory
    telemetry followed, found by name in `system.gpus`; without it the only
    adapter, or the largest one marked "(assumed)". Sizes are whole GiB,
    rounded as the TXT summary rounds the RAM. The block takes the runs
    behind the side's numbers and says how many machines there were when
    they differ. It is drawn once into a list of commands. That list is
    replayed into an inline SVG (the preview and the SVG download) and
    into a canvas (the PNG download, at twice the size), so both files
    show the same picture. The SVG namespace comes from the inline
    element, and the elements are built with `createElementNS`, never from
    markup.
  - The graphic ends with one line at the bottom right, and the page
    footer shows the same line: `VIrage v<version> · verified against
    raw CSV & SHA-256` next to `github.com/VIrage-bench/VIrage`, in plain
    type without outline or effects. The claim is printed only when every
    run file of the page passed the verifier; otherwise the line says how
    many failed or were not checked.

## 11. Privacy

Nothing VIrage writes names another process, a window or a user.

- **Sources.** The background sampler uses only APIs that return IDs and
  numbers. A source-scan unit test (`asi/src/privacy.rs`) reads every
  source file of every crate, examples included, and fails if one calls an
  API that returns process or module names or paths, window titles or
  classes, user or computer names, or the user's folders.
- **Paths.** Result files store file names only (`host_exe`, the route
  file). Free text that may quote a path (notes, reasons, log lines) passes
  `model::privacy::redact_paths`: every absolute path (`X:\...`, `X:/...`,
  `\\server\...`, `\??\...`, `\Device\...`) keeps only its last part,
  behind `<path>`.
  - The run and series writers redact the whole document before hashing.
  - The verifier fails a document that still contains an absolute path,
    and names the worst case, a profile path, on its own.
  - An end-to-end test writes a series under the user's temp folder and
    checks that no file names that path or the account.
- **Release binaries.** They are built by `tools/package.ps1` with
  `--remap-path-prefix` for the Cargo home and the repository. Without it,
  panic locations of registry crates would embed the builder's profile
  path. The script scans every binary byte for byte for the profile path,
  the Cargo home, the repository path, the account name and any
  `:\Users\` path, each as UTF-8 and as UTF-16LE (non-ASCII names
  included), and stops on any hit.

## 12. Binary verification

All values below belong to `game_scarlett_master.exe`, SHA-256
`e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993`, image
base `0x140000000`.

- **Source of truth.** They live in `crates/asi/src/title.rs`.
- **How they were checked.** In the Ghidra database, read-only, through the
  Ghidra MCP server. The start-up sites (last subsection) are the
  exception: the Ghidra server was offline that day, so they were read from
  the executable itself with GNU `objdump`, read-only. The file's SHA-256
  is the one above.
- **Re-read on 2026-12-13.** The PE identity and every code site, byte for
  byte.
- **`.data` globals.** Each was identified by its writers and readers as
  named in the table below.

### PE identity (header at `0x140000078`)

| Field | Value |
|---|---|
| Machine | `0x8664` |
| TimeDateStamp | `0x6AF783D4` |
| SizeOfImage | `0x0B06D000` |
| CheckSum | `0x072AA97F` |
| AddressOfEntryPoint | `0x056A1EC8` |
| `.text` | RVA `0x1000`, virtual size `0x05F3F966` |
| `.data` | RVA `0x067E2000`, virtual size `0x043EC398`, read-write |

### Hooked functions

| Function | Address | Verified entry bytes |
|---|---|---|
| `camManager::CommitRenderedFrame(camFrame*)` | `0x140F51CB0` | `56 57 48 81 EC F8 00 00 00` |
| `scrThread::UpdateAll` (called by `CTheScripts::Update` at `0x1429ED097`) | `0x143DEC110` | `41 57 41 56 56 57 53 48 81 EC A0 00 00 00` |

### Called title functions (never hooked)

| Function | Address | Verified entry bytes |
|---|---|---|
| `CEntity::SetCollision(entity, enable, u8, u32)` | `0x1420833E0` | `56 57 55 53 48 83 EC 28 48 85 C9 0F 84 E6 00 00 00` |
| `CPed::Teleport` (ped arm of `TeleportByType` `0x141B74440`, call at `0x141B745BD`) | `0x1459BF440` | `41 57 41 56 41 55 41 54 56 57 55 53 48 81 EC E8 00 00 00` |
| `CClock::SetTime(h, m, s)` | `0x141AB9B20` | `56 57 53 48 83 EC 50 C5 FC 10 05 91 32 0A 09` |
| `CWeather::FindTypeIndex(hash)` | `0x141CD5210` | `8B 05 BE 0C E7 08 48 85 C0 74 1D` |
| `MISC::SET_WEATHER_TYPE` implementation | `0x143E950F0` | `56 57 55 53 48 83 EC 28 89 CD B1 01 44 89 CF` |
| `CWeather::ClearOverride()` | `0x142370E70` | `48 83 EC 28 C5 F0 57 C9 B9 FF FF FF FF 41 B0 01` |

### Identity anchors

| Anchor | Address | Length |
|---|---|---|
| body of `scrThread::UpdateAll` after its prologue (two `call rel32`, two RIP-relative byte accesses) | `0x143DEC11E` | 34 bytes |
| head of `CWeather::FindTypeIndex` (RIP-relative loads) | `0x141CD5210` | 32 bytes |

### `.data` globals

| Global | Address | Evidence |
|---|---|---|
| system pause mask (`u8`; `0x01` menus and scripted pauses, `0x02` streaming wait) | `0x147446278` | recomputed every frame by the timer update `FUN_1422264D0` from the pause tokens of `FUN_1422269B0`; reason 2 only from `FUN_1423D5150` |
| engine frame QPC stamp (`u64`) | `0x147446270` | only written by `FUN_1422264D0`, once per engine frame |
| front end active (`u8`) | `0x149848C01` | sole writer `FUN_1401AF4B0` |
| user pause, menu pause (`u8`) | `0x14ABBE2E0`, `0x14ABBE2E1` | maintained by `FUN_1422264D0`; the game timer advances only when all pauses are zero |
| local player `CPed*` | `0x14AB56E38` | |
| clock `{h, m, s, ms}` (`i32`) | `0x14AB5CDD0` | |
| "time changed", script-paused flag | `0x1492E0030`, `0x1492E0031` | read by `FUN_143CE13C0` |
| weather type count, types array (stride `0x38`, hash at +0) | `0x14AB45E80`, `0x14AB45EB8` | |
| weather prev, next, forced, frozen | `0x14AB46190`, `0x14AB46194`, `0x14AB461CC`, `0x14AB461D0` | set by `FUN_142371E60` (from `SET_WEATHER_TYPE`) and `CWeather::ClearOverride` |
| wetness accumulators A, B (`f32`) | `0x14AB46220`, `0x14AB4622C` | zeroed by `SET_WEATHER_TYPE(dry = 1)` (two `mov dword` at `0x143E9514E` / `0x143E95156`), stepped by `FUN_140D74BF0` / `FUN_140D74D60` |
| depth-of-field manager `CDepthOfField*`, mode `i32` at +`0x1B8` | `0x149E24E70` | enabled iff non-zero (`FUN_140006170`: `test ecx, ecx; setnz al`) |
| ped component tables (stride, map, pools) | `0x14ABBEECC`, `0x14ABBEED8`, `0x14ABBEEE8` | `FUN_144E63D10`, `FUN_144DD7540` |

### Object layouts

| Object | Field | Offset |
|---|---|---|
| entity | type (3 = ped) | `+0x30` |
| entity | position | `+0x70` |
| entity | script handle | `+0x9C` (index mask `0x1FFFF`, type mask `0x3E0000`, ped `0x60000`) |
| ped physics component (`0x32`) | collision bits 21 and 22 | `u32 +0x234` |
| ped vehicle component (`0x47`) | seated flag | `u32 +0x10 & 0x20` |
| ped vehicle component (`0x47`) | vehicle pointer | `+0x898` |
| `camFrame` (constructor `FUN_140809010`) | basis rows | `0x00` / `0x10` / `0x20` |
| `camFrame` | packed position | `0x30` |
| `camFrame` | vertical FOV (default 45, constant at `0x146183760`) | `0x50` |
| `camFrame` | DoF block (defaults from `0x146183770`) | `0x60..0xA0` |
| `camFrame` | `u16` flags (`0x0001` streaming focus, `0x000C` cut, `0x0020` shallow DoF) | `0xA4` |

The unit test `title::every_code_site_lies_in_text_and_every_global_in_data`
keeps every RVA inside its section and every 8-byte global naturally
aligned.

### Settings manager (read only, `title::settings`)

The settings reader depends on twelve code sites. Each one is checked byte
for byte at start-up. A mismatch switches off the settings reader, never
the benchmark.

| Site | Address | Bytes | What it proves |
|---|---|---|---|
| `settings:holder-thunk` (`FUN_140CAB240`) | `0x140CAB240` | 18 | `mov rax,[rip+0x14AAD3CE0]; mov rcx,[rax+0x08]; mov rax,[rcx]; jmp [rax+0x18]`: the holder global, the manager at holder `+0x08`, the update in vtable slot `+0x18` |
| `settings:manager-ctor` (`FUN_145812900`) | `0x145812900` | 72 | manager vtable `0x146194CC0` at `+0`; `0x6F0` bytes cleared at `+0x850`; block vtable `0x14655B9A0` at `+0x848` |
| `settings:current-getter` (`FUN_145073A10`, vtable slot `+0x48`) | `0x145073A10` | 8 | `lea rax,[rcx+0x848]; ret`: the block the title reads its settings from |
| `settings:update` (in `FUN_140CAB420`, vtable slot `+0x18`) | `0x140CAB44D` | 39 | when `+0x2488` is 1: apply the pending block, then clear `+0x2488` |
| `settings:apply-pending` (`FUN_142246720`) | `0x142246720` | 25 | returns while `+0x248B` (restart pending) is set, else applies the pending block `+0xF40` |
| `settings:set` (in `FUN_142244BF0`) | `0x142244C28` | 38 | a change goes to the pending block `+0xF40` and sets `+0x2488`, or to the restart block `+0x1638` and sets `+0x248B` |
| `settings:base-profile` (`FUN_145B56BC0`) | `0x145B56BC0` | 56 | block `+0x6F0` = `0xBEEFBABE` when the device query `FUN_14501AD20` returns 2, else `0xDEADBEEF` |
| `settings:output-writer` (`FUN_142478130`) | `0x142478130` | 13 | the only direct writer of the applied output size |
| `settings:scaling-writer` (`FUN_145EB77A0`) | `0x145EB77A0` | 7 | the only writer of the applied scaling mode |
| `settings:render-size` (in `FUN_141DE4030`) | `0x141DE40C1` | 68 | render size = output × num / den, stored to the render-size globals (their only writer) |
| `settings:apply-current` (in `FUN_141D70C40`) | `0x141D712A2` | 250 | `lea r12,[rsi+0x848]`; the copy `FUN_141D70750(r12, new)` into the current block; the listeners; `FUN_1422434A0(rsi+0xC98)` with the block's system part (`+0x450`) |
| `settings:apply-system` (`FUN_1422434A0`, entry) | `0x1422434A0` | 250 | output setting at part `+0x204/+0x208` (block `+0x654/+0x658`) to the output writer; scaling mode at part `+0x144` (block `+0x594`) to the scaling writer |

| Manager vtable slot (`.rdata`) | Must hold |
|---|---|
| `0x146194CC0 + 0x18` | `0x140CAB420` (update) |
| `0x146194CC0 + 0x48` | `0x145073A10` (current-block getter) |

| `.data` global | Address | Only writer |
|---|---|---|
| settings holder pointer | `0x14AAD3CE0` | (read by `settings:holder-thunk`) |
| applied output width, height (`u32`) | `0x14A9438CC`, `0x14A9438D0` | `FUN_142478130` |
| render width, height (`u32`) | `0x1499FECF8`, `0x1499FECFC` | `FUN_141DE4030` |
| applied scaling mode (`u32` enum index) | `0x1485642B4` | `FUN_145EB77A0` |

The device query behind the base profile was followed to its end:

- `FUN_14501AD20` returns 1 only when `FUN_140075140` (cached) sees device
  type 6 from `FUN_1455DEB88`.
- That function opens `HKLM\Software\Microsoft\Windows NT\CurrentVersion\OEM`,
  reads `ConsoleMode` (DWORD) and maps it:

  | `ConsoleMode` | Device type |
  |---|---|
  | key or value missing | 1 |
  | `0x10`, `0x20`, `0x21`, `0x30`, `0x31` | 2 |
  | `0x40` | 3 |
  | `0x50` | 4 |
  | `0x58` | 5 |
  | `0x60` | 6 |
  | `0x64` | 7 |
  | `0x68` | 8 |
  | anything else | 0 |

- The registry is read through the import slots `0x146793C30` and
  `0x146793C38`, plus a third slot for closing the key. Ghidra's decompiler
  names them `RegOpenKeyW`, `RegQueryValueExW` and `RegCloseKey`. The calls
  match those signatures: the open takes three arguments (`RCX` =
  `HKEY_LOCAL_MACHINE`, the key path, the result handle), and the query
  reads 4 bytes.
- When the key cannot be opened, or `ConsoleMode` cannot be read, the result
  is 1 (PC).

Three unit tests check these values:

- `title::settings_sites_prove_every_settings_address` decodes every
  RIP-relative operand, displacement and immediate of the twelve sites. It
  compares them with the constants of the reader and of
  `virage_model::settings`: block size, base profile values and
  offset, system part, and the offsets of `video.resolutionFullscreen` and
  `advanced.scalingMode`.
- `title::settings_sites_globals_and_vtables_lie_in_their_sections` keeps
  every site in `.text`, the vtables in `.rdata` and the globals in
  `.data`.
- `image::a_settings_mismatch_switches_off_only_the_settings_reader`
  patches one site and checks that only the reader goes off.

### Start-up scripts (`title::startup`)

The start-up skip (section 8) depends on seven code sites. Each one is
checked byte for byte at start-up. A mismatch switches off only the skip,
never the benchmark.

| Site | Address | Bytes | What it proves |
|---|---|---|---|
| `startup:scrThread::UpdateAll+0x31` | `0x143DEC141` | 100 | the scheduler loop: the `u16` count at `0x149DF7860` and the array at `0x149DF7858`; a slot whose id (`+0x348`) is 0 is skipped; a thread in state (`+0x344`) 5 or 6 is finalised with `mov rax,[rdi]; mov rcx,rdi; call [rax+0x50]` |
| `startup:FUN_141C14330+0x2D` | `0x141C1435D` | 44 | a script is looked up among the running threads by its `u32` name hash at `+0x2B8` |
| `startup:FUN_143DE0E20+0x1F` | `0x143DE0E3F` | 40 | the title's own "end every script" loop: `call [vtable+0x50]` for every thread whose id is not 0, whatever its state, until every id is 0 |
| `startup:CAM::IS_SCREEN_FADED_OUT` | `0x14208DB70` | 5 | `jmp` to the body |
| `startup:IS_SCREEN_FADED_OUT body` | `0x144F862F0` | 38 | no argument; the answer in `al` |
| `startup:CAM::RENDER_SCRIPT_CAMS` | `0x145B7EB50` | 61 | six arguments, the fifth a byte at `[rsp+0x28]` and the sixth a `u32` at `[rsp+0x30]` on entry; it fetches the camera director through the getter and writes `[director+0x2C4]` without a null check |
| `startup:camScriptDirector getter` | `0x144EE7630` | 8 | `mov rax,[rip+0x1499FECF0]; ret` |

| `.data` global | Address | Read by |
|---|---|---|
| array of the active script threads (pointer) | `0x149DF7858` | the scheduler loop |
| number of entries (`u16`) | `0x149DF7860` | the scheduler loop |
| camera director (pointer) | `0x1499FECF0` | the getter; VIrage calls `RENDER_SCRIPT_CAMS` only when it holds a plausible pointer (above `0x10000`, a user-mode address, 8-byte aligned) |

`joaat("story000")` gives `0x5B5EEFFE`, the hash the reference names
`STORY000_THREAD`.

Four tests check these values:

- `title::startup_sites_prove_every_address_and_offset` decodes every
  RIP-relative operand, displacement and jump target of the seven sites
  from their bytes and compares them with the constants.
- `title::startup_sites_and_globals_lie_in_their_sections` keeps every site
  in `.text` and the globals in `.data`.
- `image::a_startup_mismatch_switches_off_only_the_startup_skip` patches
  one site and checks that only the skip goes off.
- `game::start_up_scripts_are_read_and_ended_through_the_titles_own_entries`
  runs the whole skip in this process: machine-code stubs for the fade
  check, the camera call and the kill entry, a vtable in a synthetic
  image's `.rdata`, thread objects on the heap.
