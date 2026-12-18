<!-- `Closes #N`, or `Part of #N` for part of an issue. Stacked on another pull request? Say so here. -->
Closes #

## What
<!-- What changes, and why. -->

## Checks
<!-- The CI's commands run locally (docs/contributing.md), and any new test. -->
- [ ] `cargo clippy --workspace --all-targets --locked -- -D warnings` (and headless, `--all-targets`)
- [ ] `cargo test --workspace --locked` (and headless)
- [ ] `ruff check`, `ruff format --check`, `pytest`
- [ ] `tools\package.ps1` (and `-Headless`) + `BenchFlightRunner.exe check-ini` (DLL, runner, packaging)
- [ ] `uv run --locked --group release python package.py` + `uv run --locked python tests/check_package.py` (tracks, packaging, runner)

## In-game validation
<!-- Port and version, what was run, status, exit code, verifier. "Not applicable" (and why) only for changes with no effect on the game. No local setup for a port: "Pending reviewer validation (no local port setup)", and the reviewer runs it before approving. -->
| Port | What | Result |
|---|---|---|
|  |  |  |

**Not validated:**
<!-- What these runs do not cover, and any failed run with its fix. -->

<!-- Written by an agent? Name the model. -->
