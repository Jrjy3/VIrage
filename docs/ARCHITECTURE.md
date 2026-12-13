# BenchFlight architecture

BenchFlight is a deterministic city-flight benchmark for title build 1.0.2.1
(`game_scarlett_master.exe`). It runs as `BenchFlight.asi`, a Windows x64 DLL
that any Xbox-Series-to-PC compatibility layer (Legend, LarpCity, others)
loads from its `mods\` folder. Every port gets the same flight, the same
pinned environment and the same measurement, so results from different ports
can be compared.

This document describes how the mod is built and why. `docs/AUDIT.md` lists
the review findings and their fixes; `docs/ROADMAP.md` lists what is done
and what is still open.

## 1. Constraints

- **Port-independent.** No port API is trusted. The mod finds the title
  image itself, verifies the build byte by byte and talks only to the
  title.
- **Non-invasive.** There are two entry detours in title code (camera
  commit, script tick) and nothing else. No DXGI, D3D12, swap-chain or
  input hooks. No remote-thread injection. No game file is written.
- **Deterministic.** The same route, the same speed profile, pinned time of
  day, locked weather, depth of field off, and the player carried along so
  that streaming follows the camera.
- **Honest numbers.** The CSV is the source of truth. Every derived number
  in the JSON can be recomputed from it, and any invalidating event makes
  the run `INVALID` with a reason.
- **Offline-proven.** The developer never starts the game. Every part is
  covered by offline unit tests against a simulated title, synthetic PE
  images and in-process hook targets. The first live test is done by
  testers.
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
| `crates/model` | library | Routes (`route.rs`), INI (`config.rs`), frame statistics (`stats.rs`, `analysis.rs`), run and series documents (`report.rs`, `series.rs`), frame-generation and background-load records (`framegen.rs`, `background.rs`), integrity verification (`verify.rs`), privacy redaction (`privacy.rs`), offline HTML report (`html.rs`) |
| `crates/asi` | `benchflight.dll`, shipped as `BenchFlight.asi` | Everything that runs inside the title process |
| `crates/gui` | `BenchFlightRunner.exe` | Companion runner (open, see the roadmap) |

## 4. Loading

`DllMain(PROCESS_ATTACH)` does three things under the loader lock:
`DisableThreadLibraryCalls`, it pins the module
(`GetModuleHandleExW(PIN)`), and it starts one worker thread. There is no
file I/O and no waiting in `DllMain`. ASI loaders that call
`InitializeASI` get the same single start, guarded by an atomic flag.

The module must stay pinned: hook thunks call into it for the life of the
process. If pinning fails, the worker logs it and installs no hook at all
(`module_pinned()`).

No `CreateRemoteThread` injector exists, and none is planned. Ports without
a `mods\` loader are covered by roadmap item A2 (an optional standard proxy
DLL) and A3 (a three-line `LoadLibraryW` for port developers).

## 5. Image discovery and build verification (`image.rs`)

The title image is searched in this order:

1. the preferred base `0x140000000`,
2. the process module handle (ports differ: some return the game, some their
   own executable, some `NULL`),
3. every allocation start of a `VirtualQuery` walk whose PE header carries
   the exact identity of the build: machine, timestamp, `SizeOfImage`,
   checksum and entry point,
4. if no header matches (headers wiped or never mapped): the two code
   anchors at their fixed page offsets inside executable memory.

A matching header is not enough on its own: the code anchors must match
too. Otherwise the image is mapped but not yet decrypted or relocated, and
the worker keeps polling. It backs off to one probe per second, for up to
`image_wait_s` (0 waits forever). The build check then compares every
hooked and every called code site byte for byte. A foreign patch on a site
(`jmp`, `call`, `int3`, ...) is reported with its kind and target and
disables BenchFlight for the session. BenchFlight never chains onto another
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
  stopped.** If another tool patched the entry after BenchFlight's own check,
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
| main (script hook) | executes the engine's order (follow, restore, environment) | copies the order under the engine lock, releases it, calls the title holding only the script lock (`try_lock`: a re-entrant tick is skipped), returns the ack under the engine lock |
| worker | setup, series loop, files | engine lock only for short operations: start (with a plan built beforehand), cancel, watchdog, taking the result |
| sampler (below normal priority) | memory telemetry every 0.5 s, background load every 1 s | reads only the status copy |
| ETW consumer (below normal priority) | counts this process's DXGI present events | none |
| log | — | the queue lock; only the worker writes the file |

The worker never polls the engine lock. A preempted worker therefore cannot
stall the render thread inside the hook. No lock is held across file I/O,
and no file I/O runs on a title thread.

## 8. One run

The engine (`engine.rs`) is a state machine driven by engine frames, script
acknowledgements and the worker. Its phases:

1. **Warm-up.** The camera cuts to the route start and hovers there. The
   environment lock and the player follow are established. The warm-up
   lasts `warmup_s` of unpaused time, with the last second free of
   streaming waits. It is never measured; its spikes feed the cold-cache
   check.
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
between two runs. In harness mode (`auto_start`, `BENCHFLIGHT_AUTO=1`) the
series starts once the world has been live for `auto_start_delay_s`. With
`exit_after_run` the process exits with 0 (all measured runs valid),
2 (a run invalid, the series cancelled or a file not written) or
3 (setup failed).

## 9. Measurements

| Quantity | Source |
|---|---|
| frame time | the title's own engine-frame QPC stamp (`.data`, written once per frame by the timer update); the dt between two committed frames |
| frame statistics | `model::stats`: average, P50/P95/P99/P99.9, both "low" definitions (percentile and average of the slowest 1 % / 0.1 %), adaptive stutter (time share of `dt > 2 ×` rolling median), hitches > 50/100/250 ms, top-3 spikes with flight second and position, dP95 |
| memory | DXGI `QueryVideoMemoryInfo` of the adapter the title renders with (process-local VRAM, shared memory, budget), `K32GetProcessMemoryInfo` (working set, private commit); 0.5 s grid |
| frame generation | DXGI ETW events of this process (see below) |
| background load | other processes' CPU, RAM, VRAM and GPU engine load, 1 s grid, plus a 1 s baseline before the run (see below) |
| system | OS build, CPU, cores, RAM, every hardware GPU with its exact driver version (registry, DXGI) |

**Frame generation without a hook.** `dxgi.dll` logs `Present_Start`
(event 42) and `PresentMultiplaneOverlay_Start` (event 55) for every
present, provider `Microsoft-Windows-DXGI`. BenchFlight runs a real-time
ETW session filtered to its own process ID. It counts the presents of the
busiest swap chain in the measured window `(start, end]` and divides them by
the title frames. A ratio ≥ 1.5 means frame generation is on, with the
multiplier rounded. Lost events or lost buffers, queried from the session
itself, make the result `unavailable`. So do missing rights: an ETW session
needs an administrator or a member of "Performance Log Users".

The kernel's per-process present statistics (`D3DKMTQueryStatistics`) were
measured and rejected: they stay 0 for windowed flip-model swap chains.

**Background load without names.** Processes are counted with
`K32EnumProcesses` (IDs only). CPU comes from `GetSystemTimes` /
`GetProcessTimes`, RAM from `GlobalMemoryStatusEx` and the working sets of
the excluded processes. VRAM and GPU come from PDH
`\GPU Process Memory(*)\Local Usage` and
`\GPU Engine(*)\Utilization Percentage`. Only the numbers in the instance
names are parsed: process ID, adapter LUID and engine index. The title and
the runner (`BENCHFLIGHT_RUNNER_PID`) are excluded. `Dedicated Usage` was
measured and rejected: it reported 74 GB on a 16 GB card.

A run is `ELEVATED_BACKGROUND_LOAD` if any of these holds:

- other processes' CPU average ≥ 5 %,
- their GPU average ≥ 5 %,
- their VRAM average ≥ max(1 GiB, 15 % of the card),
- or available RAM drops below 1 GiB.

Otherwise it is `CLEAN`. The reasons are numeric.

## 10. Outputs

Each run writes three files, atomically (temp file plus rename):

- `run_NN.csv`: `# key: value` meta lines, then `frame_idx, elapsed_ms,
  dt_ms, inst_fps, pos_x, pos_y, pos_z, sys_pause, live`, one row per
  measured frame.
- `run_NN.json`: schema `benchflight.run` version 1, documented in
  `docs/schema/run.v1.schema.json`. A unit test keeps the schema file and
  the validator in step.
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
  - every hash;
  - the statistics, from the CSV;
  - the route path, from the route file;
  - the frame-generation and background records;
  - the CSV meta lines;
  - the privacy rule.

  It reports each check separately.
- A series ends with `series_summary.json/.txt`: mean, median, min, max and
  run-to-run spread of the measured runs, the prewarm runs listed apart, and
  the hashes of every run document.
  - `comparability` states whether the measured runs can be compared:
    `frame_generation` is the one state of all runs (`FG:Off`, `FG:x2`, ...)
    or `MIXED` / `FG:?`; `system_cleanliness` is `CLEAN`,
    `ELEVATED_BACKGROUND_LOAD` (with `elevated_runs`), `INCOMPLETE` (some
    runs not sampled) or `NOT_SAMPLED`. Each problem also adds a warning.
  - The verifier recomputes the block (`comparability_recomputed`).
- Then `report.html` (`html::render`): every run is read back from disk
  (JSON, CSV, the route file of the folder) and checked by
  `verify::verify_run` first, so the page shows exactly what a reader
  receives, with the verdict per run. The page is one file: no network,
  no external resource (Content-Security-Policy `default-src 'none'`).

## 11. Privacy

Nothing BenchFlight writes names another process, a window or a user.

- **Sources.** The background sampler uses only APIs that return IDs and
  numbers. A source-scan unit test (`asi/src/privacy.rs`) fails if any
  source file calls an API that returns process or module names, window
  titles or classes, or user names.
- **Paths.** Result files store file names only (`host_exe`, the route
  file). Free text that may quote a path (notes, reasons, log lines) passes
  `model::privacy::redact_user_paths`, which replaces the account folder of
  `X:\Users\<name>` with `<user>`.
  - The run and series writers redact the whole document before hashing.
  - The verifier fails a document that still names a profile path.
  - An end-to-end test writes a series under the user's temp folder and
    checks that no file names that path or the account.
- **Release binaries.** They are built by `tools/package.ps1` with
  `--remap-path-prefix` for the Cargo home and the repository. Without it,
  panic locations of registry crates would embed the builder's profile
  path. The script scans every binary for the profile path, the Cargo home,
  the repository path and the account name, as ASCII and UTF-16, and stops
  on any hit.

## 12. Binary verification

All values below belong to `game_scarlett_master.exe`, SHA-256
`e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993`, image
base `0x140000000`.

- **Source of truth.** They live in `crates/asi/src/title.rs`.
- **How they were checked.** In the Ghidra database, read-only, through the
  Ghidra MCP server.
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
