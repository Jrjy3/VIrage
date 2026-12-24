# BenchFlight self-audit

Scope: the whole workspace (`crates/model`, `crates/asi`, `crates/gui`) as
of 2026-12-13: the base build, the local commits after it, and the fixes
after five independent audits. Findings #1–#31 come from offline tests,
the release build and read-only Ghidra work; the game was not started for
them. Findings #32–#91 come from the audits after the first live run in
Legend v0.3.0, #92 from the live retest after them, #93–#95 from the first
live series and its retest.

## Method

1. **Independent review.** A reviewer with a fresh context read the `.asi`
   crate and reported 14 findings. Each one was checked against the code
   before it was accepted.
2. **Own review** of the changes that followed. It found eight more issues
   (#15–#22). Three of them showed up only because a test hung or failed.
   Reviews of the later commits found #23–#25. The review of the F6 work
   (settings reader, presets, seal) found #26–#31.
3. **Build gates:**
   - `cargo test --workspace` (241 tests: 113 in `asi`, 124 in `model`, 4 in the runner, plus the ignored hardware test of point 4);
   - `cargo clippy --workspace --all-targets -- -D warnings` (zero
     findings, with `undocumented_unsafe_blocks` on);
   - the release package checks of `tools/package.ps1`.
4. **Hardware test, run by hand.** The ignored test
   `presents::dxgi_events_count_the_presents_of_this_process` uses BenchFlight's
   own test window on a real GPU, not the game. Result: 120 of 120 presents
   counted, 0 events lost, and 2× frame generation detected as ×2.
5. **Ghidra re-read.** The PE identity and every code site were read again,
   read-only (`docs/ARCHITECTURE.md`, section 12). For F6 the same was done
   for the settings manager:
   - the twelve settings sites, byte for byte;
   - the manager vtable;
   - the writers of the six globals, through their cross-references;
   - the device query behind the base profile, down to the registry value.
6. **Browser check of `report.html`.** The comparison of a report with five
   sides was rendered with the release code and opened in headless Edge.
   The DOM was dumped and read back, and a screenshot was checked:
   - no script error;
   - the "Game settings" row with its verdicts;
   - the notes named with the right side letter;
   - the tables of differing settings.

7. **Five independent audits after the first live run** (#32–#91): see
   that section.
8. **Live series and retest** (#93–#95): a prewarm run and three measured
   runs in Legend v0.3.0 through the port's test bridge, diagnosed from the
   bridge's log and the port's own benchmark code (read only), fixed, and
   flown again with the same settings.

Severity:

- **major**: wrong results, a stuck player, a privacy breach, or a mod that
  does not work;
- **minor**: diagnostics, robustness, documentation or tests.

## Findings

| # | Severity | Area | Finding | Status |
|---|---|---|---|---|
| 1 | major | player restore | the restore was tried once | fixed |
| 2 | major | series | a hook fault did not stop the series | fixed |
| 3 | minor | series | a cancel press could be lost | fixed |
| 4 | minor | watchdog | the watchdog invalidated finished measurements | fixed |
| 5 | major | locks | the worker polled the engine lock | fixed |
| 6 | major | environment | DoF and wetness were not restored exactly | fixed |
| 7 | minor | docs | the INI documented wrong exit codes | fixed |
| 8 | minor | harness | a setup failure could quit an interactive session; hooks stayed live | fixed |
| 9 | minor | files | atomic writes were not durable | fixed |
| 10 | minor | hooks | check and write of the entry were not atomic | fixed |
| 11 | minor | loading | a failed module pin was ignored | fixed |
| 12 | minor | diagnostics | panics and hook activity were invisible | fixed |
| 13 | minor | timing | the previous run's frame time leaked into the next warm-up | fixed |
| 14 | minor | resources | a DXGI module reference was missing; samplers started late | fixed |
| 15 | major | hooks | `CONTEXT` was only 8-byte aligned | fixed |
| 16 | minor | hooks | two concurrent patchers could suspend each other | fixed |
| 17 | major | privacy | an absolute route path went into every report | fixed |
| 18 | minor | privacy | the TXT summary used unredacted notes | fixed |
| 19 | major | privacy | the release DLL contained the builder's profile path | fixed |
| 20 | minor | tests | the process-memory test was flaky | fixed |
| 21 | minor | build | code above the declared MSRV | fixed |
| 22 | minor | diagnostics | unreadable thread state was reported as "busy" | fixed |
| 23 | major | integrity | route hashes depended on the checkout's line ends | fixed |
| 24 | minor | build | the binary depended on the checkout's line ends | fixed |
| 25 | minor | tests | the privacy test could fail for a short account name | fixed |
| 26 | minor | schema | the published schema did not list how the image was found | fixed |
| 27 | minor | seal | an unread prewarm run was reported as a settings change | fixed |
| 28 | minor | series | skipped and invalid runs decided the comparability verdicts | fixed |
| 29 | minor | report | with three or more sides, notes named side B for every side | fixed |
| 30 | minor | docs | the Series S base profile was described by an API name, not by the verified registry path | fixed |
| 31 | minor | process | two agent findings were wrong and were corrected before use | fixed |
| 32 | major | integrity | a run document without its CSV, or a valid run without frames, passed the verifier | fixed |
| 33 | major | integrity | most members of the series summary were never checked | fixed |
| 34 | major | report | an A/B side with one run gave a verdict without any noise estimate | fixed |
| 35 | major | seal | `FAIR MATCH` ignored a settings change during the run and an unread end | fixed |
| 36 | minor | verifier | runs that ended in an engine stall failed the verifier | fixed |
| 37 | minor | schema | the schema's background columns differed from the writer, and no test validated whole documents | fixed |
| 38 | minor | schema | `run.of` had a minimum of 1, but a prewarm-only process writes 0 | fixed |
| 39 | major | integrity | route members came from the document, not the route file, and editing the mode skipped the restore check | fixed |
| 40 | major | integrity | an aborted run edited to valid passed when the route file was missing | fixed |
| 41 | minor | verifier | the CSV's `inst_fps` column was never read | fixed |
| 42 | minor | verifier | a line break in a CSV meta value made an honest file fail | fixed |
| 43 | minor | verifier | fixed constants and the run's INI rules were never checked | fixed |
| 44 | major | report | `report.html` aggregates included runs that failed the verifier | fixed |
| 45 | minor | report | the zoom of `report.html` never stopped, and the axis ticks could loop forever | fixed |
| 46 | minor | report | ordinary frames were labelled "hitch" | fixed |
| 47 | minor | docs | the canonical number format of the documents was not written down | fixed |
| 48 | major | harness | the exit code ignored a series summary, `report.html` or route copy that was not written | fixed |
| 49 | major | frame generation | the ETW session name was machine-wide: two game instances stopped each other's session, and a crash left a session behind | fixed |
| 50 | minor | engine | a clock step back after a complete measurement invalidated the run | fixed |
| 51 | minor | series | in the one-process-per-run mode every process wrote its own series with one planned run | fixed |
| 52 | minor | harness | an invalid prewarm-only process exited with 0 | fixed |
| 53 | minor | files | a label ending in a dot lost it in the folder name; two series in the same second shared a folder | fixed |
| 54 | minor | engine | one stalled frame could stand in for the whole warm-up | fixed |
| 55 | minor | docs | the harness wait for a live world has no limit of its own | documented |
| 56 | major | background | other processes' GPU load read 82 to 99 % while the title rendered at an unchanged frame rate, so every run was `ELEVATED_BACKGROUND_LOAD` | fixed |
| 57 | minor | settings | an upscaler chosen in the port's launcher is not in the settings record | documented |
| 58 | major | series | a run that was the first flight of its game process (cold caches) was not flagged | fixed |
| 59 | minor | definitions | dP95, the percentile rounding, the stutter window and the 1 % low wording were ambiguous | fixed |
| 60 | minor | records | no wall-clock time of the measurement | fixed |
| 61 | minor | records | `restore_error_m` is 0 by construction | documented |
| 62 | minor | log | no date header or session separator, no warning for an elevated baseline, Rust debug formatting in lines | fixed |
| 63 | major | hotkey | the default hotkey F8 is a hotkey of Legend | fixed |
| 64 | major | privacy | absolute paths reached the log, and the redaction only knew `X:\Users\` | fixed |
| 65 | minor | units | MB and MiB were mixed | fixed |
| 66 | minor | presentation | `FAIR MATCH` for a single run, a label under a fingerprint key, unclear table columns | fixed |
| 67 | minor | records | the flown distance and `auto_start_delay_s` were not in the documents | fixed |
| 68 | minor | docs | the others' RAM also holds the title's memory outside its working set | documented |
| 69 | major | runner | `BenchFlightRunner verify` was a stub; the runner crate was an empty window with unused dependencies | fixed |
| 70 | minor | schema | the schema's invalid reasons differed from the code | fixed |
| 71 | minor | config | `disable_dof = keep` was refused | fixed |
| 72 | major | privacy | the absolute path of a missing INI went into the run notes | fixed |
| 73 | minor | docs | "writes only into its own folder" did not mention the runner's series folder | fixed |
| 74 | minor | docs | the seal's reach was overstated: it pins neither single quality values nor the render scale | documented |
| 75 | minor | docs | stale statements: no live test yet, image probe interval, FG label, warm-up limit, roadmap numbers, environment variables | fixed |
| 76 | minor | docs | `vram_budget_mb` is the last sample's budget, not the first | fixed |
| 77 | major | weather | an unknown weather name gave a VALID run in unpinned, changing weather | fixed |
| 78 | minor | code | dead code | fixed |
| 79 | minor | loading | `InitializeASI` dropped the result of its module pin | fixed |
| 80 | minor | locks | the frame buffer was allocated under the engine lock | fixed |
| 81 | major | security | absolute and network paths were accepted for the route and the output (an SMB path makes Windows send credentials); a broken route echoed a line of the file | fixed |
| 82 | minor | privacy | the source scan covered one crate and missed several APIs | fixed |
| 83 | minor | privacy | the release scan missed non-ASCII account names | fixed |
| 84 | minor | docs | "matching an official build" suggested more than a self-reported hash proves | fixed |
| 85 | minor | legal | the legal notice did not name the game's code bytes in `title.rs` | fixed |
| 86 | minor | background | `BENCHFLIGHT_RUNNER_PID` could hide any process from the background load | fixed |
| 87 | major | security | `dxgi.dll` was loaded by its bare name and `pdh.dll` was a static import: a file of that name beside the game would have been loaded | fixed |
| 88 | minor | frame generation | the rights advice put the administrator first | fixed |
| 89 | minor | privacy | the host executable's path was logged before the build check | fixed |
| 90 | minor | legal | no copyright line; no license header in the runner and the INI; no source offer in the release | fixed |
| 91 | minor | hygiene | tests left temp folders, the log grew without end, LICENSE and README line ends depended on the checkout, a local path in the roadmap | fixed |
| 92 | minor | verifier | the verifier's restore line printed Rust's `Some(0.0)` (seen in the live retest) | fixed |

### 1. Player restore was tried once (major)

**Problem.** A player who sits in a vehicle at the end of a run cannot be
teleported. The restore gave up after one attempt and left the player
without collision.

**Fix.**

- The restore is retried for up to 90 script ticks.
- Collision that cannot be switched back on stays owed and is repaired as
  soon as the player is on foot. Repair attempts are logged.
- While the debt is open, no new run binds the player. The run is
  `INVALID (restore_failed)`.

**Proof.**

- `player::a_seated_player_is_retried_then_its_collision_is_owed_until_it_is_on_foot`
- `script::a_player_seated_at_the_restore_gets_its_collision_back_later_and_blocks_new_binds`

The reference implementation this logic was ported from has the same
one-shot restore. That code is a read-only reference and was not changed.

### 2. Hook faults did not stop a series (major)

**Problem.** A panic inside a hook callback disabled that hook, but the
series went on with runs that could not succeed.

**Fix.**

- `worker::runtime_fault` is checked before every run.
- `internal_error` and `previous_run_not_restored` abort the series.
- Skipped runs are written as invalid documents.

**Proof.** `runtime::hook_callbacks_drive_a_whole_run_through_the_runtime`
(last part). A fault injected into the camera hook (test builds only):

- is caught;
- ends the run as `internal_error`;
- keeps the hook off;
- still lets the script hook restore;
- makes `runtime_fault` report it.

Also: `worker::skipped_runs_are_written_as_invalid_documents`.

### 3. Cancel could be lost (minor)

**Problem.** A hotkey press during a wait loop could be consumed without
stopping the series.

**Fix.** The cancel flag is sticky for the whole series and is checked
again after the files are written.

**Proof.** Code review only (`worker::run_series`, `worker::fly`). The hotkey
needs a desktop window.

### 4. Watchdog invalidated finished measurements (minor)

**Problem.** If the title stopped committing frames during the camera
release (for example, a minimized window), the watchdog marked a complete
measurement invalid.

**Fix.** `force_finish` invalidates only during warm-up and measuring. Its
note says "run ended early during <phase>".

**Proof.**

- `engine::the_watchdog_keeps_a_complete_measurement_valid`
- `engine::watchdog_finish_keeps_the_restore_ordered_until_the_script_returns`

### 5. The worker polled the engine lock (major)

**Problem.** The render thread takes the engine lock once per frame. A
worker that was preempted while holding it could stall a frame inside the
hook.

**Fix.**

- Every engine caller refreshes a status copy while it holds the lock. Title
  threads use `try_lock` and never wait.
- The worker reads only the copy.
- The worker takes the engine lock only for start (with a plan built
  beforehand), cancel, the watchdog and taking the result.
- The samplers run on their own below-normal-priority thread and also read
  only the copy.

**Proof.** `runtime::hook_callbacks_drive_a_whole_run_through_the_runtime`.
While the test holds the status copy, ten more frames run through the real
callbacks without waiting. The engine advances, the copy stays behind, and
it catches up with the next frame.

### 6. Environment restore was not exact (major)

**Problems.**

- A depth-of-field manager that the title replaced during the run got the
  first manager's original mode.
- Drying the world (weather lock with `dry = 1`) was never undone.

**Fix.**

- Every changed manager is recorded with its own original mode.
- The two wetness accumulators are saved and written back. They are only
  touched if the run dried the world.
- The accumulators were verified in Ghidra: zeroed by `SET_WEATHER_TYPE` at
  `0x143E9514E`, stepped by `FUN_140D74BF0` / `FUN_140D74D60`.

**Proof.**

- `envlock::dof_managers_created_or_replaced_during_the_run_get_their_own_mode_back`
- `envlock::wetness_is_only_touched_when_the_run_dried_the_world`

### 7. INI documented wrong exit codes (minor)

**Problem.** The INI said `3 = player/world restore failed`. The code uses 3
for "setup failed", and a failed restore is an invalid run (2).

**Fix.** The INI text was corrected.

**Proof.** `worker::the_shipped_ini_documents_the_exit_codes_in_use` compares
the INI text with the exit-code constants.

### 8. A setup failure could quit an interactive session; hooks stayed live (minor)

**Fix.**

- The process exits on a setup failure only in harness mode
  (`auto_start && exit_after_run`).
- A setup failure after the hooks were installed sets `disabled`. Both
  callbacks then return at once.

**Proof.** `runtime::hook_callbacks_drive_a_whole_run_through_the_runtime`
(disabled callbacks do nothing).

### 9. Atomic writes were not durable (minor)

**Fix.** The temp file is synced before the rename and removed if the rename
fails.

**Proof.** `worker::atomic_writes_replace_and_hashes_stream`: a rename onto a
folder fails and leaves no temp file.

### 10. Check and write of a hook entry were not atomic (minor)

**Problem.** Another tool could patch the entry between BenchFlight's byte
comparison and its write.

**Fix.** `patch_code` compares the entry again while every other thread is
suspended. A changed entry gives `HookError::Changed`, and nothing is
written.

**Proof.** `hook::the_entry_is_compared_again_while_the_threads_are_stopped`

### 11. A failed module pin was ignored (minor)

**Fix.** `DllMain` records the result. Setup refuses to install hooks into a
module that could be unloaded: a thunk would jump into freed code.

**Proof.** Code review (`lib::pin_module`, `worker::setup`). The loader
behaviour itself cannot be provoked in a test.

### 12. Panics and hook activity were invisible (minor)

**Problem.** A game process has no stderr.

**Fix.**

- A panic hook writes the message and `file:line` (file name only) into
  the log, without blocking.
- The hook call counters are logged at every run start.

**Proof.** `log::panics_are_logged_with_message_and_file_name_only`

### 13. Previous run's frame time leaked into the next warm-up (minor)

**Fix.** `start()` no longer carries the last frame stamp over. The first
warm-up frame is only the time origin.

**Proof.** `engine::a_long_gap_without_frames_before_the_start_is_not_warm_up_time`

### 14. DXGI module reference and sampler start order (minor)

**Fix.**

- Adapter objects hold their own reference on `dxgi.dll`
  (`GetModuleHandleExW` + `FreeLibrary` on drop).
- The telemetry, background and ETW samplers are created before the run
  starts, so their one-time setup cost never lands in the warm-up or the
  measurement.

**Proof.**

- `sysinfo::this_machine_reports_real_values`
- `telemetry::sampler_follows_the_half_second_grid`
- code review of `worker::fly`

### 15. `CONTEXT` was only 8-byte aligned (major, found by a failing test)

**Problem.**

- `GetThreadContext` needs a 16-byte aligned `CONTEXT`. `windows-sys`
  declares the struct `repr(C)` only, so its alignment is 8.
- The old code worked because the stack slot happened to be aligned. A
  change of the stack frame made every hook installation fail with "busy".
  A release build with a different layout could have done the same.
- It failed safe: no hook, BenchFlight inactive.

**Fix.** A `Context16` wrapper with `repr(C, align(16))`, used for
`GetThreadContext` and `RtlCaptureContext`.

**Proof.**

- `hook::thread_contexts_are_16_byte_aligned`
- every hook test in debug and release builds

### 16. Concurrent patchers could suspend each other (minor, found by a hanging test run)

**Problem.** Two threads in `patch_code` at the same moment each suspend
the other, and both stop for good. The mod installs its hooks from one
thread; parallel tests do not. The hung test process was ended.

**Fix.** A process-wide lock, taken before any thread is suspended.

**Proof.** All hook tests pass in parallel, repeatedly. Another tool that
suspends threads at the same instant is outside BenchFlight's control; this
is inherent to every detour library.

### 17. Absolute route path in every report (major, privacy)

**Problem.** A shipped route missing on disk produced a note with the
absolute path. That note went into every run document. A game folder under
`C:\Users\<name>` would have published the account name.

**Fix.**

- The note now names the file only.
- Independent of the source, every run and series document is redacted
  before hashing (`model::privacy`).
- The verifier fails a document that still contains a profile path.

**Proof.**

- `privacy::*`
- `verify::profile_paths_are_redacted_by_the_writer_and_rejected_when_added`
- `verify::series_summary_verification`
- `worker::simulated_series_writes_files_that_pass_the_verifier`, which
  writes under the user's temp folder and checks that no file names that
  path or the account

### 18. TXT summary used unredacted notes (minor, privacy)

**Fix.** The TXT goes through the same redaction.

**Proof.** `verify::profile_paths_are_redacted_by_the_writer_and_rejected_when_added`

### 19. Release DLL contained the builder's profile path (major, privacy)

**Problem.**

- Panic locations of crates from the Cargo registry are compiled in with
  absolute paths, here `C:\Users\<account>\.cargo\registry\...`.
- `trim-paths` is not stable in Cargo 1.98.1.

**Fix.**

- `tools/package.ps1` builds the release with `--remap-path-prefix` for the
  Cargo home and the repository.
- It scans every binary for the profile path, the Cargo home, the
  repository path and the account name, as ASCII and UTF-16, and stops on
  any hit.

**Proof.** The old build has 3 hits and the packaged build 0. The script's
scan flags the old DLL and passes the new one.

### 20. Process-memory test was flaky (minor)

**Problem.** Other test threads allocate and free at the same time.

**Fix.** Up to five tries with a 128 MiB allocation.

### 21. Code above the declared MSRV (minor)

**Problem.** `PanicHookInfo::payload_as_str` needs Rust 1.91; the MSRV is
1.88.

**Fix.** The payload is downcast instead. Clippy's `incompatible_msrv` lint
reports any new case.

### 22. Unreadable thread state was reported as "busy" (minor)

**Fix.** A separate error, `ThreadState`: "could not read the registers of
a stopped thread".

### 23. Route hashes depended on the checkout's line ends (major, integrity)

**Problem.** `route_sha256` hashes the route file byte for byte. On a
Windows checkout with `core.autocrlf = true`, Git writes the shipped routes
with CRLF line ends; the same route then has a different hash than on a
machine with LF. Results from two machines would name two different routes,
and the verifier would call a shipped route "custom".

**Fix.** `.gitattributes` pins `*.flight` to LF on every checkout.

**Proof.** A fresh clone with `core.autocrlf = true` has LF-only route files
(and CRLF elsewhere). The test
`route::shipped_routes_have_lf_line_ends_on_every_checkout` fails on any CR
in a route compiled into the build.

### 24. The binary depended on the checkout's line ends (minor, build)

**Problem.** `BenchFlight.ini` and `report_template.html` are compiled into
`BenchFlight.asi` with `include_str!`. Their line ends followed
`core.autocrlf`, so the same commit, built with the same toolchain, gave a
different `mod_sha256` on a different checkout.

**Fix.** `.gitattributes` pins the INI to CRLF (for Notepad) and the
template to LF.

**Proof.** `config::shipped_ini_has_crlf_line_ends_on_every_checkout`,
`html::template_has_lf_line_ends_on_every_checkout`, and fresh clones with
`core.autocrlf = true` and `false` that give the same bytes for both files.

### 25. The privacy test could fail for a short account name (minor, tests)

**Problem.** The end-to-end privacy test searched the written files for the
account name as a substring. An account such as `dev` would match
`device_id` and fail the test without any leak.

**Fix.** The account must not appear as a whole word. Path forms are still
checked as substrings. In `report.html` only the embedded data is
searched; the static template has its own tests.

### 26. The published schema did not list how the image was found (minor, schema)

**Problem.** `docs/schema/run.v1.schema.json` gave `build.base_source` the
values `preferred`, `region_scan` and `anchor_scan`. The code writes
`preferred`, `module_handle`, `allocation_scan` and `anchor_scan`. A
document found through the module handle or the allocation walk would
fail validation against the published schema. No document could ever
contain `region_scan`.

**Fix.** The enum lists exactly the four values the code writes, each
described.

**Proof.** `image::every_base_source_is_in_the_published_schema` reads the
schema file and checks every `BaseSource` name against it.

### 27. An unread prewarm run was reported as a settings change (minor, seal)

**Problem.** A measured run whose prewarm run had no settings fingerprint
(the reader was off in that run) was sealed `NON-COMPLIANT` with the reason
"settings changed after the prewarm run". The seal was right, but the
reason was not: nothing was known to have changed.

**Fix.** That case has its own reason, "the settings of the prewarm run
... were not read". It is checked before the fingerprint comparison.

**Proof.** `settings::a_compliant_run_is_validated_and_each_rule_can_fail_it`
(case `unread_pre`): the new reason appears, "changed after" does not.

### 28. Skipped and invalid runs decided the comparability verdicts (minor, series)

**Problem.** `series_summary.comparability` was computed over every measured
run, valid or not. The aggregates, however, use the valid runs only.

A skipped run has no frame-generation result, no background sample and no
settings. Its presence alone turned the verdicts into the following:

- `MIXED` frame generation;
- `INCOMPLETE` background;
- `SETTINGS UNKNOWN`.

An aborted run with frame generation on had the same effect, although
neither run contributed a single number to the results. The error could
only raise false alarms, never hide a real difference.

**Fix.** The comparability block and its warnings cover the runs behind the
aggregates. Each run's own values stay in its row.

**Proof.**
`series::only_the_runs_behind_the_aggregates_decide_comparability` builds
a series with one skipped run and one aborted run that has frame generation
on, background load and other settings. The block reads `FG:Off`, `CLEAN`
and `FAIR MATCH` with no warning, and the rows keep `FG:?` and `FG:x2`. The
same documents, all marked valid, give `MIXED`, `ELEVATED_BACKGROUND_LOAD`
and `SETTINGS UNKNOWN`, so the test cannot pass by accident. The verifier
recomputes the block with the same code.

### 29. With three or more sides, notes named side B for every side (minor, report)

**Problem.** `report.html` compares every side with A through
`series::compare`. That function wrote "A and B used different route
files" and "B has runs with a suspected cold cache" whatever the side was.
A note about side C or D named side B. A note about A was repeated once for
every side.

**Fix.**

- `series::compare_sides` takes the names of the two sides; `compare` keeps
  "A" and "B" for the runner.
- The page shows each note once.

**Proof.**

- `series::ab_comparison_separates_signal_from_noise` checks both note
  forms.
- `html::sides_are_compared_with_a_on_their_game_settings` expects "A and
  D used different route files".
- The browser check (method, point 6) shows it.

### 30. The Series S base profile was described by an API name (minor, docs)

**Problem.** The model documented the Series S base profile as
`XSystemGetDeviceType() == 6`. That was a name, not something read in the
binary.

**Fix.** The documentation now gives the verified chain:

1. `FUN_145B56BC0` stores the base profile.
2. It asks `FUN_14501AD20`, whose cached device type comes from
   `FUN_1455DEB88`.
3. That function reads the registry value
   `HKLM\Software\Microsoft\Windows NT\CurrentVersion\OEM` `ConsoleMode`.
   `0x60` means type 6; a missing key or value means type 1.

This also shows a limit: a port that does not report a Series S always gets
the Series X base profile (known limits).

### 31. Two agent findings were wrong (minor, process)

Two findings of earlier analysis agents did not hold when re-read in Ghidra:

- `FUN_14375D6B0` was reported as a platform check. It is a language check
  (Japanese).
- The applied scaling mode's writer was given as `0x145EA77A0`. The only
  write cross-reference of the global is `0x145EB77A0`.

Neither value reached the code. Every address in `title.rs` is taken from
the Ghidra database itself, never from a report.

### 32–91. Five independent audits after the first live run

After the first live run in Legend v0.3.0, five reviewers with fresh
contexts audited the workspace, each in its own read-only copy, and were
asked for findings with evidence:

- **A**, the runtime: worker, engine, harness, ETW;
- **B**, the model and the verifier, with tests as evidence: 14 tests that
  describe the wanted behaviour failed on the code of that time;
- **C**, the documentation against the code;
- **D**, privacy, security and the legal side;
- **E**, the files of the live run: log, run and series documents.

Every finding was checked against the code, or against the live files,
before it was accepted. Audit B's tests were adapted into
`crates/model/src/regression_tests.rs` and pass. The table lists the source
of each finding (audit letter and its number), the fix and the test or
place that shows it.

| # | From | Fix | Evidence |
|---|---|---|---|
| 32 | B01 | a missing CSV is a failure; a valid run needs frames | `regression_tests::b01_a_run_without_its_csv_fails_and_a_valid_run_needs_frames` |
| 33 | B02 | every member is recomputed from the run documents (`summary_recomputed`); `runs_planned` must equal every run's `run.of` | `regression_tests::b02_every_member_of_the_series_summary_is_recomputed` |
| 34 | B03 | no verdict below two valid runs per side | `regression_tests::b03_single_run_sides_give_no_verdict` |
| 35 | B04 | both ends are compared; an unread end makes the settings unknown | `regression_tests::b04_a_settings_change_during_the_measurement_is_a_mismatch`, `regression_tests::b04_the_report_page_calls_a_mid_run_settings_change_no_fair_match` |
| 36 | B05 | telemetry after the last measured frame is left out by the writer and the verifier alike | `regression_tests::b05_a_genuine_engine_stall_run_verifies` |
| 37 | B06 | schema corrected; a test validator checks five kinds of real documents against the schema and catches edits | `regression_tests::b06_schema_background_columns_are_what_the_writer_emits`, `regression_tests::b06_the_schema_validates_every_kind_of_document` |
| 38 | B07 | minimum 0 | `regression_tests::b07_a_prewarm_only_process_meets_the_schema_minimum_of_run_of` |
| 39 | B08 | members recomputed from the route file; the restore check follows the route file's mode | `regression_tests::b08_route_members_come_from_the_route_file` |
| 40 | B09 | `route_time_s` is recomputed from the CSV; a valid run must have flown the whole route | `regression_tests::b09_an_aborted_run_marked_valid_fails_on_its_route_time` |
| 41 | B10 | every row's text is compared with the value the writer gives its `dt_ms` | `regression_tests::b10_the_inst_fps_column_is_parsed_and_checked` |
| 42 | B11 | meta values are kept on one line by the writer and the verifier alike | `regression_tests::b11_a_line_break_in_a_meta_value_stays_verifiable` |
| 43 | B12 | constants of this mod version and the strict and streaming-limit rules are checked | `regression_tests::b12_constants_and_ini_rules_are_checked` |
| 44 | B13 | only runs that pass enter the aggregates | `regression_tests::b13_report_aggregates_leave_out_runs_that_failed_the_verifier` |
| 45 | B14 | zoom clamped to the data; tick step bounded | the template's `ticks` and `clampDom` run in Node with the audit's inputs (see below) |
| 46 | B15/E-L9 | "hitch" only above 50 ms | `report_template.html` |
| 47 | B16 | documented and tested | `report::canonical_numbers_are_written_as_documented` |
| 48 | A1 | every file of the series decides the outcome | `worker::a_series_file_that_cannot_be_written_fails_the_series` |
| 49 | A2 | one session per process ID; sessions of ended BenchFlight processes are stopped first | `presents::session_names_carry_the_process_id`, `presents::running_processes_are_told_from_ended_ones`, `presents::the_session_query_lists_running_sessions_without_keeping_any` |
| 50 | A3 | only the warm-up and the measurement can fail on the clock | `engine::a_clock_step_back_after_a_complete_measurement_keeps_the_run_valid` |
| 51 | A4 | `BENCHFLIGHT_SERIES_RUNS`; every process summarizes all run files of the shared folder | `worker::fresh_process_mode_summarizes_every_run_of_the_folder` |
| 52 | A | the prewarm run decides the outcome of a process that flies nothing else | `worker::the_outcome_counts_measured_runs_and_a_lone_prewarm_run` |
| 53 | A | a label never starts or ends with a dot; folders of the same second get `-2`, `-3`, ... | `config::a_label_never_starts_or_ends_with_a_dot`, `worker::series_folders_of_the_same_second_get_their_own_names` |
| 54 | A | a frame over 10 s starts the warm-up clock over (noted, not failed) | `engine::a_stalled_frame_in_the_warm_up_starts_it_over` |
| 55 | A | kept by design (the outer harness's timeout ends such a session); the log notes every minute | `docs/ARCHITECTURE.md`, section 8 |
| 56 | E-H1 | the verdict uses the others' share of the title's busiest engine, and only in samples whose shares add up to at most 105 % | `background::gpu_contention_counts_only_consistent_samples_of_the_title_engine`, `background::totals_leave_out_the_excluded_processes_and_other_adapters` |
| 57 | E-M1 | README: name it in `label`; detection registered as roadmap F9 | `README.md`, `docs/ROADMAP.md` F9 |
| 58 | E-M2 | `first_flight_in_process` per run; `cold_start_runs` and a warning in the series | `regression_tests::first_flights_are_flagged_in_the_series`, `worker::simulated_series_writes_files_that_pass_the_verifier` |
| 59 | E-L1/E-L8 | the `definitions` texts say exactly what is computed | `report::new_metrics_appear_with_their_values` |
| 60 | E-L2 | `measurement_start_utc` (ms) and a UTC session line in the log | `worker::the_measurement_start_is_dated_from_a_qpc_and_clock_pair`, `regression_tests::edited_flown_distance_utc_or_paths_are_caught` |
| 61 | E-L3 | its definition says what it shows (the title took the position in that tick); later drift is a known limit | `definitions.restore_error_m` |
| 62 | E-L4 | UTC session line, `WARN` for a load before the run, `HH:MM` times | `worker.rs` log lines |
| 63 | E-L5 | default F6; the INI names the keys Legend uses | `config::hotkeys_and_override_resolution` |
| 64 | E-L6/D02 | every absolute path keeps only its last part, in documents and in the log; the verifier fails any absolute path | `privacy::absolute_paths_are_found_anywhere_and_ordinary_text_is_not`, `privacy::absolute_paths_keep_only_their_last_part`, `log::log_lines_lose_the_account_name`, `regression_tests::edited_flown_distance_utc_or_paths_are_caught` |
| 65 | E-L7 | every `*_mb` value is MiB, and the texts say so | `definitions.telemetry`, log |
| 66 | E-L9 | `SINGLE RUN (nothing to compare)` verdict, `settings_label` key, clearer columns | `settings::compare_finds_fair_matches_mismatches_and_unknown_settings`, `report::validated_seal_in_txt_json_and_csv_header` |
| 67 | E-L10/C19 | `flown_m` (checked by the verifier); the config block holds every INI key except `route`, `label` and `output_dir` | `regression_tests::honest_documents_pass_every_new_check` |
| 68 | E-L11 | said in the definitions and the architecture | `definitions.background`, `docs/ARCHITECTURE.md` section 9 |
| 69 | C01/C02/C21 | a real command-line runner: `verify`, `report` over several folders, `check-ini`; the GUI dependencies are gone | `gui::tests::*` (4 tests) |
| 70 | C03/C15 | one list of identifiers (`reasons.rs`); schema and README table are tested against it | `reasons::the_schema_lists_exactly_these_reasons`, `reasons::the_readme_table_lists_exactly_these_reasons` |
| 71 | C04 | accepted | `config::values_sections_comments_and_overrides` |
| 72 | C05 | the note names the file only; every note is redacted | `worker::missing_ini_and_missing_shipped_route_fall_back_with_notes` |
| 73 | C06 | `output_dir` must stay below the mod folder; the README names the one exception | `config::paths_stay_below_the_mod_folder_and_warnings_never_echo_values` |
| 74 | C08 | README says what a seal pins; compare by `cfg#` | `README.md` |
| 75 | C09/C12-C14/C16/C17 | corrected | `README.md`, `docs/ARCHITECTURE.md`, `docs/ROADMAP.md`, `BenchFlight.ini` |
| 76 | C18 | definition corrected | `definitions.telemetry` |
| 77 | C20 | the run ends in the warm-up as `weather_not_applied` | `engine::an_unknown_weather_ends_the_run_in_the_warm_up` |
| 78 | C22 | removed or moved into tests | build without warnings |
| 79 | C23 | the pin of either entry point is recorded | `lib::a_pin_by_either_entry_point_is_recorded` |
| 80 | C24 | allocated before the lock (`start_with_buffer`) | `worker.rs` (`fly`) |
| 81 | D03 | relative paths below the mod folder only (the runner's series folder: a local absolute folder); a route error names its line and at most 24 cleaned characters of the word, never a whole line | `config::paths_stay_below_the_mod_folder_and_warnings_never_echo_values`, `config::the_series_folder_of_the_runner_must_be_local_and_absolute` |
| 82 | D04 | every crate, examples included; module, computer-name, token and folder APIs added | `privacy::no_source_reads_foreign_process_window_or_user_names` |
| 83 | D05 | byte search of UTF-8 and UTF-16LE forms, lower and upper case, and any `:\Users\` path | `tools/package.ps1` self-check |
| 84 | D06 | README says what a matching `mod_sha256` shows | `README.md` |
| 85 | D07 | the notice names 22 sequences, 1026 bytes, and why; a test keeps the numbers exact | `title::the_legal_notice_names_every_embedded_game_byte` |
| 86 | D08 | removed: only the title's own process is left out | `background.rs` (`excluded` holds the title's process ID only) |
| 87 | D09 | both from `System32` only, by full path | `tools/package.ps1` import check (no `dxgi`, no `pdh`) |
| 88 | D10 | the group "Performance Log Users" first; a provider that refuses the process filter is never traced unfiltered | `presents.rs` |
| 89 | D11 | named (file name only) after the check | `worker.rs` (`setup`) |
| 90 | D13 | copyright and SPDX lines; `SOURCE.txt` names the repository and the commit | `tools/package.ps1` |
| 91 | D15 | cleanup in every test, log moved aside above 4 MiB, `eol=lf`, path removed | `log::a_large_log_is_moved_aside_and_only_one_older_file_is_kept`, `.gitattributes` |

**Report page (B14).** The template's `niceStep`, `ticks` and `clampDom`
were cut out of `report_template.html` by name and run in Node with the
audit's inputs. Every span (zero, reversed, below the resolution of the
numbers, infinite, NaN) returns a list of at most 1000 ticks within a
fraction of a millisecond. 200 zoom steps in a row stop at the 50 ms
minimum window, and every window stays inside the recording.

### 92. Verifier text with Rust's debug format (minor, live retest)

`BenchFlightRunner verify` on the live retest's folder printed
`restore_error_m Some(0.0)`. The restore line and the telemetry line now
print plain numbers (`0.000 m`), and the test of honest runs fails on any
`Some(` or `None` in the verifier's text
(`verify::honest_runs_pass_every_check`; with the old format the test
fails).

### 93. The story introduction took the player over (major, live series)

The first live series in Legend v0.3.0 (a prewarm run and three measured
runs of `city_60s`, preset `1440p-high`) ended with exit code 2:

- the prewarm run was valid;
- run 1 ended `INVALID (player_follow_failed)` ("no local player on
  foot"), and its restore left the player 33.98 m from the start;
- run 2 failed at once: the player's collision was still owed from run 1;
- run 3 failed after 2.7 s: the title had switched the player's collision
  back on by itself.

**Evidence.** In the bridge's log, about five seconds into run 1, the draw
calls rose from 850–1,730 to 2,390–5,000 a frame and the frame rate fell
from 58–72 to 37–55 fps. At the same time a looping movie (512x256) started,
later a looping 1920x1080 one: the title's story introduction taking over.
The port's own benchmark (`benchflight.rs` in the Legend launcher, read
only) says "player_flight requires a timed spline, startup skip, ...". Once
`IS_SCREEN_FADED_OUT` returns 0, it ends the script threads with the name
hashes `0x5B5EEFFE` (`STORY000_THREAD`) and `0x72E73A29` (`INTRO_THREAD`)
through vtable entry `+0x50`, then calls `RENDER_SCRIPT_CAMS(0, 0, 0, 1, 0, 0)`.
48 of the port's 51 runs on that day log both threads stopped (state
2 → 5); the other three (`v030-boat0`, `v030-boat1`, `rc030-warm`) log no
stop. Its 18 showcase runs of that day, and the 2 of the day before,
return the player with an error of 0.0000 m.

**Fix.** BenchFlight does the same in harness mode with `exit_after_run`
(`docs/ARCHITECTURE.md`, section 8, "Start-up scripts"). It depends on
seven code sites and three globals (section 12). Because the Ghidra server
was offline, they were read from the executable with `objdump`, read only;
the file's SHA-256 is the build's. The legal notice now names 29 sequences
and 1322 bytes (`title::the_legal_notice_names_every_embedded_game_byte`).

**Tests:**

- `startup::*` (7 tests): the name hash; both kills once the screen is
  visible, with the camera call right away and again 4 ticks later; the 25
  clean ticks; a script that starts again; the kill limit; the list of
  running scripts; a log line for every event;
- `title::startup_sites_prove_every_address_and_offset` and
  `title::startup_sites_and_globals_lie_in_their_sections`;
- `image::a_startup_mismatch_switches_off_only_the_startup_skip`;
- `game::start_up_scripts_are_read_and_ended_through_the_titles_own_entries`
  (machine code in a synthetic image);
- `script::the_start_up_skip_survives_a_run_and_reports_its_outcome`.

Each of these changes makes a test fail: removing the fade check, the state
check, the immediate camera call, the kill limit, the `.rdata` check of the
vtable or the stale-thread check.

**Live retest** (`20261213-171048Z_city_60s_legend-v0.3.0-series`, the same
settings and route):

- The log shows "ended story000 (thread 7, state 2 -> 5)", "ended script
  0x72E73A29 (thread 24, state 2 -> 5)" and, 1.6 s later, "no start-up
  script ran for 25 script ticks".
- The prewarm run and all three measured runs are valid. Each run has
  `restore_error_m` 0.000 m and the seal `VALIDATED · 1440P-HIGH`.
- The series is `FAIR MATCH (Identical Settings)`, with an average of
  31.63 fps and a run-to-run CV of 2.23 %. Exit code 0.
- `BenchFlightRunner verify --official <sha256 of that build>` passes every
  check of the four run documents and of the series summary.
- The background load was `ELEVATED` in every run, because the machine was
  in use. It is noted, not failed.

### 94. A log line named the wrong run (minor, live series)

"player collision switched back on (left off by the failed restore of run
2)" meant run 1: the engine's run counter also counts the prewarm run. The
collision debt now remembers the run's kind, and both log lines name the
run as its files do (`run_01`, `prewarm`). Test:
`script::log_lines_name_a_run_as_its_files_do`.

### 95. Runs during the story introduction measure a lighter scene (major, live retest)

Same port, settings (`cfg#c2f2b3ca76ef`) and route `city_60s` at
2560x1440. The bridge's log has one line every 5 s:

| Introduction | Draw calls a frame | Frame rate | GPU busy |
|---|---|---|---|
| running (second smoke run after loading, first series before the takeover) | 850 to 1,760 | 56 to 72 fps | 90 to 100 % |
| ended (retest, every line after loading) | median 7,520 (2,427 to 9,280) | 28 to 43 fps | 93 to 99 % |

The retest's lowest values (2,427, 3,500 and 4,066) fall at the changes
between runs, 76 s apart. The port's own runs of that day end both scripts
too (#93). Of those at 2560x1440, 28 log draw calls after both stops (the
showcase runs log none); the median of each lies between 5,925 and 7,543
a frame. So the retest measures the scene those runs measure.
The earlier smoke run (`20261213-163414Z`, `VALID`, 61.1 fps) measured the
lighter scene, and its numbers are not comparable with the retest.

The note of #93 covered player flights only. The lighter scene is a state
of the title, not of the flight mode, so it holds for camera flights too.
**Fix:** every run that starts while either script runs gets one note,
camera flights included: "the title renders a much lighter scene while it
runs, so this run is not comparable with runs without it". A player flight
adds that the introduction can take the player over. When the start-up
sites do not match, the setup log line says the same. Test:
`script::every_run_during_the_story_introduction_gets_one_note`, which also
covers a camera flight and a run without the introduction.

### 96 and later. Six independent audits after the live retest

After the live retest (#95), six reviewers with fresh contexts audited
commit `cf3a804`, each in its own read-only copy. Each finding needed
evidence: a failing test, a tampered folder that passes, or the line of
code. The audits covered:

- **V**, the verifier and the runner (CR-1, MJ-1 to MJ-4, MN-1 to MN-9);
- **R**, the report page (M1 to M5, m1 to m15);
- **L**, the binary, privacy and the legal side (F1 to F8, I1 to I3);
- **S**, the statistics (F-M1, F-m1 to F-m5);
- **D**, the documentation against the features (M1 to M3, m1 to m12);
- **A**, the core of the `.asi` (AC-1 to AC-10).

Every finding is checked against the code before it is fixed. Entries
follow as the fixes land. Audit V's tampered folders are verified again
with the runner of each fix.

### 96. The run files of a folder were not checked as one series (critical, V CR-1, V MN-1, R M1)

The verifier checked each run document on its own and the summary against
the run documents. A summary rebuilt from tampered files agrees with them,
and a deleted summary was not checked at all. So a folder whose worst runs
were replaced by copies of its best run passed `verify`, and `report`
called the page "verified against raw CSV & SHA-256".

**Fix:** `verify::verify_membership` checks the run files as one series,
with or without a summary: file names against the documents, no report,
CSV (with frames), measurement start or run number twice, one series ID,
no gap in the run numbers and none beyond `run.of`, the same `run.of` in
every document, the summary of a complete series, and the prewarm
reference of every run (before, it was checked only next to a summary: V
MN-1). `BenchFlightRunner verify` runs it on every folder, and `report`
and the series' own `report.html` show each failure as `SERIES CHECK
FAILED` and claim "verified" only when every series check passed. Runs
missing at the end stay an `INFO`, because a cancelled series looks the
same (see Known limits).

Tests: `verify::copied_missing_renamed_and_foreign_run_files_break_the_series`,
`gui::tests::a_copied_run_fails_the_folder_and_the_page_names_it`,
`html::the_comparison_graphic_and_the_footer_carry_the_verification_line`,
`worker::simulated_series_writes_files_that_pass_the_verifier` (an honest
series still passes).

Audit V's folders, with `--official` set to the release hash (exit code of
`verify`, 0 = all passed):

| Case | Before | Now | Failing check |
|---|---|---|---|
| C01: run 1 and run 3 replaced by copies of run 2, summary rebuilt | 0 | 1 | `file_names`, `no_duplicates`, `run_numbers` |
| C01b: the same, summary deleted | 0 | 1 | the same |
| C05: run 2 from another series, summary rebuilt | 0 | 1 | `one_series` |
| C06b: run 2 and the summary deleted | 0 | 1 | `run_numbers` ("run(s) 2 missing before run 3") |
| C07: prewarm run and run 1 swapped, summary rebuilt | 0 | 1 | `file_names` |
| C09b: prewarm run and summary deleted | 0 | 1 | `summary_present`, `prewarm_reference` (3 runs) |
| S01: run 1 alone, sealed `VALIDATED` | 0 | 1 | `prewarm_reference` |
| T33: summary deleted | 0 | 1 | `summary_present` |
| C06: run 3 deleted, summary rebuilt | 0 | 0 | `INFO` "2 of 3 planned measured run(s) present: a cancelled or unfinished series" |

The four real folders of the live runs still pass; the oldest one
(`20261213-143325Z`, a pre-release format) fails as before.

### 97. One unreadable argument hid every other result (minor, V MN-9, R m13)

`verify <good folder> missing.json` printed only a usage error. An
unreadable file is now a failed `readable` check next to the results of
every other argument. `report .` named the side `.`; the folder is now
resolved first, so the side carries its folder name. Tests:
`gui::tests::*` (the verify test expects `[FAIL] readable`).

### 98. A new definition failed every older document (minor, found while fixing #96)

The overlay record (#99) added a member and its text to `definitions`.
The verifier compared the stored texts with its own list, so every
document written before failed `constants: definitions differ`. Now every
stored text must equal the verifier's text, and a text may be missing only
when its member is missing from the document too. Test:
`verify::a_document_without_a_later_member_keeps_its_definitions_valid`;
the live folders pass again.

### 99. A failed setup gave no answer to the hotkey (major, D M3)

When setup failed (no matching game build, a broken route), BenchFlight
went silent: the hotkey did nothing, and the reason was only in the log.
Now the overlay shows the failure, and the hotkey answers with the failure
sound, a log line and the panel. While BenchFlight is still looking for
the game build, a press says so. Done with the overlay (stage C, commit
`5211600`): `worker::inactive_loop`, `worker::sleep_answering`,
`overlay::tests::every_stage_says_what_happens_and_what_comes_next`. A
live check in the game is open.

## Checklist

| Item | Result |
|---|---|
| `DllMain` and the loader lock | `DllMain` only calls `DisableThreadLibraryCalls`, pins the module and creates the worker thread, which starts after the loader lock is released. No file I/O, no waiting, no `LoadLibrary`. `InitializeASI` shares the one start (`lib::dllmain_and_initialize_asi_start_one_worker`). |
| Races | Lock discipline in `runtime.rs`, see `docs/ARCHITECTURE.md` section 7. Title threads never wait for the worker (#5). The script side runs under `try_lock`. Hook installation happens with every other thread suspended (#10, #16). |
| `unsafe` and SEH | Every `unsafe` block carries a `SAFETY` comment (clippy gate). Title heap objects are read and written through `ReadProcessMemory` / `WriteProcessMemory`, so a stale pointer fails instead of faulting. `.data` globals are accessed directly only after the build check. Thunks have unwind data (`hook::thunk_layout_and_unwind_data`). Callbacks catch panics (#2). |
| Hook collisions | Foreign patches are classified and never chained (`hook::foreign_or_different_code_is_refused_untouched`, `image::build_check_reports_every_site_and_foreign_hooks`). Entries are re-checked inside the write window (#10). |
| Leaks over repeated runs | Hooks are installed once per process. Per-run objects (plan, frames, ETW session, PDH query, DXGI adapter, sampler threads) are owned values, dropped after the run and outside the engine lock. The previous plan is handed out by `start` and freed by the worker. |
| Missing INI or route | A missing INI gives the defaults and a note. A missing shipped route flies the identical built-in copy, with a note that names the file only. A missing custom route, a broken route or an oversized route stops setup with the reason (`worker::missing_ini_and_missing_shipped_route_fall_back_with_notes`). |
| Unicode paths | Module, INI, log and result paths are wide-character paths throughout (`worker::paths_follow_the_module_name_including_unicode_folders`, with `Größe 端末`). |
| Warnings | `cargo build`, `cargo test` and `cargo clippy -D warnings` produce no warnings. The localized linker message of a German Visual Studio is avoided with `/NOIMPLIB /NOEXP` (`crates/asi/build.rs`) instead of silencing the lint. |
| Privacy | No source file of any crate calls an API that returns process, module, window, user or computer names or the user's folders (`privacy::no_source_reads_foreign_process_window_or_user_names`, #82). Every absolute path in documents and logs keeps only its last part, and the verifier fails a document with one (#17, #18, #64). Release binaries are scanned byte for byte (#19, #83). Every file of a series, `report.html` included, is scanned for the profile path and the account (`worker::simulated_series_writes_files_that_pass_the_verifier`, #25). |
| Settings reader | It only reads, through `ReadProcessMemory`: no title call, no write, the settings file is never touched. It runs only when its twelve code sites, the two manager vtable slots and the six globals match. Otherwise only the reader goes off, never the benchmark (`image::a_settings_mismatch_switches_off_only_the_settings_reader`). Pointers and both vtables are checked on every read (`settings::refuses_anything_but_this_builds_settings_manager`). A copy counts only when two reads in a row agree (`settings::a_change_during_the_copy_is_read_again`). The reader is tested on the memory of the test process (`settings::reads_real_memory_of_this_process`). The worker reads exactly at the start and at the end of the measurement (`worker::settings_are_read_at_the_edges_of_the_measurement`). |
| Comparison graphic and verification line | Requested on 2026-12-13. `html::the_comparison_graphic_and_the_footer_carry_the_verification_line` pins its parts. **Browser check:** three reports of the live series were opened in headless Edge through the DevTools protocol: one side, two sides, and one side with a CSV changed by a single digit. Both download buttons were clicked, and the browser saved both files. Results: no script error. The line is the last of the graphic and ends 28 px from its right edge (x 1172 of 1200, y 729 of 749); on the page it ends at the footer's right edge. In the SVG the line has no stroke, filter or shadow attribute; on the page `text-shadow`, `outline` and `text-decoration` are `none`. The claim is printed on the two honest reports; the changed one reads "NOT verified: 1 of 4 run files failed the check against raw CSV & SHA-256". The SVG file parses as XML in the SVG namespace, holds no script, image or link, and renders on its own like the PNG. |
| Static CRT and imports | `tools/package.ps1` reads the PE import table. Imports: `kernel32`, `user32`, `gdi32` (the overlay's text, since #99), `advapi32`, `ntdll`, `api-ms-win-core-synch-l1-2-0`. No C runtime DLL, no graphics DLL, no `pdh.dll` (DXGI and PDH come from `System32` at run time, #87). Exports exactly `DllMain` and `InitializeASI`. |

## Known limits

- **Live runs in one port only.** BenchFlight has run inside the title in
  Legend v0.3.0, started through the port's test bridge in an isolated
  copy of the port. Other ports have not been tried; there, everything
  title-specific still rests on the Ghidra verification and the simulated
  title of the tests.
- **MSRV.** 1.88 is declared and linted, but the workspace has only been
  built with Rust 1.98.1. A CI job with 1.88 is open.
- **ETW rights and cost.** The frame-generation check needs a member of
  "Performance Log Users" (the advised way) or an administrator. Without that it
  reports `unavailable`, and a run with a preset is sealed `NON-COMPLIANT`
  ("frame generation not verified"). The real-time session and its consumer
  thread cost some CPU during
  the run. That cost has not been measured inside the title yet. The
  background sampler records its own cost per sample (`cost_ms`).
- **Collision with other tools.** A tool that patches the same entries
  after BenchFlight, or that suspends threads at the same instant as
  BenchFlight's installer, is outside BenchFlight's control. It is detected
  where possible (#10, the build check) but cannot be prevented.
- **Series S base profile on ports.** The title loads the Series S base
  profile only when the registry value `ConsoleMode` is `0x60`
  (`docs/ARCHITECTURE.md`, section 9). A port that does not report a
  Series S always runs with the Series X base profile. On such a port,
  `1080p-standard` cannot validate: it seals every run `NON-COMPLIANT`
  ("base profile Series X ..."). That is correct, but it means the preset
  needs a port that reports a Series S.
- **`enforce_preset` is not implemented.** Applying a preset would need the
  title's setter, a complete settings block and certainty that the title
  does not write the settings file. Restart-bound changes and the base
  profile cannot be applied at all (`docs/ARCHITECTURE.md`, section 9).
  BenchFlight checks the settings; the user sets them.
- **What the seal pins.** `VALIDATED` pins the output size, the base
  profile, motion blur, frame generation, the prewarm run, unchanged and
  applied settings and validity, not single quality values or the render
  scale. Results are comparable when their `cfg#` codes match (#74).
- **The port's own upscaler** is not in the settings record (#57, roadmap
  F9).
- **`restore_error_m`** is read in the same script tick as the placement.
  It shows that the title took the position; where physics moves the
  player afterwards is not measured (#61).
- **Older documents.** Documents written by earlier pre-release builds do
  not pass the verifier: the format gained members (route time, flown
  distance, first flight, measurement start) on the way to the first
  release.
- **The story introduction outside harness mode.** BenchFlight ends it
  only in harness mode with `exit_after_run`; elsewhere it is only noted
  (#95). Whether `story000` keeps running after the introduction in normal
  play is not known. If it does, every run of such a session carries the
  note. The reference's mask of `Story000_StartContentMode` is not ported:
  it never triggered in the reference's logs. The seven start-up sites were
  verified with `objdump` because the Ghidra server was offline; a Ghidra
  re-read is open.
- **A deleted last run.** A series whose last runs were deleted and whose
  summary was rebuilt looks like a cancelled series: the verifier names it
  (`INFO`, "2 of 3 planned measured run(s) present") but cannot tell the
  two apart (#96).
- **The overlay** is done in code and tested off screen; a live check in
  the game and an A/B of `on` against `between_runs` are open.
- **Not implemented yet**, see `docs/ROADMAP.md`:
  - the graphical runner (the command-line runner is done);
  - the proof snapshots and the runner part of F6;
  - the runner part of the background load (F7);
  - weather and time-of-day extensions (F8);
  - the port's upscaler in the record (F9).
