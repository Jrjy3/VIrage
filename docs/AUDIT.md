# BenchFlight self-audit

Scope: the whole workspace (`crates/model`, `crates/asi`; `crates/gui` is not
implemented yet) as of 2026-12-13: the base build and the local commits
after it. The game was not started for any of this; every result below
comes from offline tests, the release build and read-only Ghidra work.

## Method

1. **Independent review.** A reviewer with a fresh context read the `.asi`
   crate and reported 14 findings. Each one was checked against the code
   before it was accepted.
2. **Own review** of the changes that followed. It found eight more issues
   (#15–#22). Three of them showed up only because a test hung or failed.
   Reviews of the later commits found #23–#25. The review of the F6 work
   (settings reader, presets, seal) found #26–#31.
3. **Build gates:**
   - `cargo test --workspace` (177 tests: 84 in `asi`, 93 in `model`, plus the ignored hardware test of point 4);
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
| Privacy | No API that returns process, module, window or user names is called (`privacy::no_source_reads_foreign_process_window_or_user_names`). Documents and logs are redacted (#17, #18). Release binaries are scanned (#19). Every file of a series, `report.html` included, is scanned for the profile path and the account (`worker::simulated_series_writes_files_that_pass_the_verifier`, #25). |
| Settings reader | It only reads, through `ReadProcessMemory`: no title call, no write, the settings file is never touched. It runs only when its twelve code sites, the two manager vtable slots and the six globals match. Otherwise only the reader goes off, never the benchmark (`image::a_settings_mismatch_switches_off_only_the_settings_reader`). Pointers and both vtables are checked on every read (`settings::refuses_anything_but_this_builds_settings_manager`). A copy counts only when two reads in a row agree (`settings::a_change_during_the_copy_is_read_again`). The reader is tested on the memory of the test process (`settings::reads_real_memory_of_this_process`). The worker reads exactly at the start and at the end of the measurement (`worker::settings_are_read_at_the_edges_of_the_measurement`). |
| Static CRT and imports | `tools/package.ps1` reads the PE import table. Imports: `kernel32`, `user32`, `advapi32`, `ntdll`, `pdh`, `api-ms-win-core-synch-l1-2-0`. No C runtime DLL, no graphics DLL. Exports exactly `DllMain` and `InitializeASI`. |

## Known limits

- **No live test yet.** The mod has never run inside the title: the
  developer does not start the game. The first live run is done by
  testers. Everything title-specific rests on the Ghidra verification and
  the simulated title of the tests.
- **MSRV.** 1.88 is declared and linted, but the workspace has only been
  built with Rust 1.98.1. A CI job with 1.88 is open.
- **ETW rights and cost.** The frame-generation check needs an
  administrator or a member of "Performance Log Users". Without that it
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
- **Not implemented yet**, see `docs/ROADMAP.md`:
  - the runner GUI;
  - the overlay;
  - the proof snapshots and the runner and overlay parts of F6;
  - the overlay and runner parts of the background load (F7);
  - weather and time-of-day extensions (F8).
