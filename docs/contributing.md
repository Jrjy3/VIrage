# Contributing

How the two maintainers (@enzofrnt, @fixafail) and their coding agents work
on VIrage. Agents read this page through [`AGENTS.md`](../AGENTS.md): what is
written here is what they follow.

## One issue, one branch, one pull request

- Every change starts from an issue. v1.0 work targets `dev-v1` and sits in
  the `1.0.0` milestone; `main` only takes v0.7.x fixes.
- One issue gives one branch and one pull request. A change that only does
  part of an issue says `Part of #N`; the one that finishes it says
  `Closes #N`.
- `dev-v1` is not the repository's default branch, so GitHub does not close
  issues when a pull request merges there. **The author of the pull request
  closes the issue by hand after the merge** and moves it to Done on the
  [project board](https://github.com/orgs/VIrage-bench/projects/1). There is
  no GitHub Action for this.
- Stacked pull requests are allowed when the first line says so. Merge them in
  order, and retarget the next one to `dev-v1` before deleting a branch, or
  GitHub closes it.

## Before asking for a review

1. **Run the CI's checks locally**, the same commands as
   [`ci.yml`](../.github/workflows/ci.yml):
   - `cargo clippy --workspace --all-targets --locked -- -D warnings`
     (`--all-targets` lints the tests too), and the headless variant
     `-p benchflight-asi --no-default-features`
   - `cargo test --workspace --locked`, and
     `cargo test -p benchflight-asi --no-default-features --locked`
   - `uv run --locked ruff check`, `uv run --locked ruff format --check`,
     `uv run --locked pytest`
   - when tracks, packaging or the runner change: `python package.py` then
     `python tests/check_package.py`
2. **Validate in game.** Every pull request that touches the game path (DLL,
   boot, tracks, measurement, runner, packaging) has at least one short run
   on a real port, summarized in the pull request: port and version, what
   was run, status, exit code, what the verifier said. Unit tests alone are
   not enough.
   - Day-to-day: VODKA, with a warm-up run before the measured ones (its
     first launch on a cold cache compiles pipelines). Victory checks for
     regressions. Kelvaroq and Legend, and the full reference, at the end of
     a feature or before a release (J4).
   - A pull request with no effect on the game (documentation, CI) writes
     "not applicable" and why.
   - **Say what is not validated**, and any run that failed on the way and
     how it was fixed.
3. **Open the pull request** with the [template](../.github/pull_request_template.md),
   the other maintainer as reviewer, the milestone and the `status: review`
   label.
4. **Wait for the CI.** Green: move on to the next task. Red: fix it before
   anything else; the reviewer only gets a green pull request. Same after
   every push.

## Review and merge

- Every pull request is reviewed and approved by the other maintainer before
  it merges. Exceptions are written in the pull request: an urgent fix on
  `main`, or a documentation-only change.
- The author merges once it is approved and green.
- Keep the `status:` labels and the board in step: Todo, WIP, Review, Done,
  Paused, Cancelled.
- Post in [discussion #33](https://github.com/VIrage-bench/VIrage/discussions/33)
  when a milestone step lands or a shared decision changes.

## What an agent does alone, and what needs a human

| An agent may | Only a maintainer |
| --- | --- |
| Create a branch, commit, push its own branch | Merge into `main`, or merge a pull request it was not asked to |
| Open a pull request or an issue, comment, update labels and the board | Publish a release, a package on PyPI or a tag |
| Run the checks and the in-game validation | Change a license or the repository's settings |
| Follow up in a discussion | Force-push, or rewrite history someone else built on |

A pull request written by an agent says so and names the model. An agent
never bypasses a port's license or activation check, and never publishes
saves, game files or anything that identifies a player.

## Writing

- New text in code, documentation, issues and pull requests uses the name
  **VIrage**. Existing names (`benchflight-asi`, `BenchFlight.asi`,
  `BenchFlightRunner`, `BENCHFLIGHT_*`) stay until the rename (#49), which
  keeps aliases.
- Follow the [project constitution](../.specify/memory/constitution.md) when a
  change touches a scenario or an output format: a track's fingerprint, a
  schema member or an exit code keeps its meaning once published.
