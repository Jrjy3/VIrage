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
     `cargo clippy -p virage-asi --no-default-features --all-targets --locked -- -D warnings`
   - `cargo test --workspace --locked`, and
     `cargo test -p virage-asi --no-default-features --locked`
   - `uv run --locked ruff check`, `uv run --locked ruff format --check`,
     `uv run --locked pytest`
   - when the DLL, the runner or packaging change:
     `powershell -ExecutionPolicy Bypass -File tools\package.ps1` and the same
     with `-Headless`, then `VIrage-App.exe check-ini` on each
     package's `mods\VIrage.ini`
   - when tracks, packaging or the runner change:
     `uv run --locked --group release python package.py` then
     `uv run --locked python tests/check_package.py`
2. **Validate in game.** Every pull request that touches the game path (DLL,
   boot, tracks, measurement, runner, packaging) has at least one short run
   on a real port **before it merges**, summarized in the pull request: port
   and version, what was run, status, exit code, what the verifier said.
   Unit tests alone are not enough.
   - Day-to-day: VODKA, with a warm-up run before the measured ones (its
     first launch on a cold cache compiles pipelines), and Kelvaroq. Legend,
     XEL and the full reference at the end of a feature or before a release
     (J4).
   - **No local setup for a port?** The author still runs every offline check
     (tests, packaging), writes "Pending reviewer validation (no local port
     setup)" in the table and lists the unrun checks under **Not validated**.
     The other maintainer runs the live check during the review, before
     approving. A port neither of us has (XEL, Legend) waits until one of us
     can run it.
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
  it merges. Two exceptions, written in the pull request:
  - **Editorial documentation fixes** only: typos, broken links, formatting.
    A change to a public contract or schema (`docs/failures.md`,
    `docs/results.md`, `docs/collectors.md`, `docs/port-settings.md`,
    `docs/schema/`) or to the shared workflow (`docs/contributing.md`,
    `AGENTS.md`, `.specify/memory/constitution.md`) is always reviewed.
  - **An urgent fix on `main`**: the other maintainer is tagged for a review
    after the merge.
- v0.7.x maintenance on `dev` and `main` is tested and merged by its author
  without waiting for the other maintainer; each fix that also applies to
  v1.0 gets its own pull request to `dev-v1`, which is reviewed as above.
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
| Follow up in a discussion | Approve a pull request (an agent may draft review findings; a maintainer decides) |
| | Force-push a shared branch (`main`, `dev`, `dev-v1`) or rewrite history someone else built on; `--force-with-lease` on your own unmerged branch is fine |

A pull request written by an agent says so and names the model. An agent
never bypasses a port's license or activation check, and never publishes
saves, game files or anything that identifies a player.

## Writing

- New text in code, documentation, issues and pull requests uses the name
  **VIrage**. Old names (`BenchFlight.asi`, `BenchFlight.ini`,
  `BenchFlightRunner`, `BENCHFLIGHT_*`) are still read during the rename
  (#49) and for all of 1.x: write the new name, read both.
- Follow the [project constitution](../.specify/memory/constitution.md) when a
  change touches a scenario or an output format: a track's fingerprint, a
  schema member or an exit code keeps its meaning once published.
