# Agent guide

| Task | Start here |
| --- | --- |
| Install, launch via the port or configure a save | [Usage](docs/usage.md) |
| Add emulator-specific counters | [Collector contract](docs/collectors.md) |
| Record a port's own settings (VRAM, upscaler…) with each run | [Port settings](docs/port-settings.md) |
| Run or edit an in-game scenario or track | [Scenarios](docs/scenarios.md) |
| Read, filter or compare captures | [Results](docs/results.md) |
| Edit code, build plugins or diagnose a freeze | [Development](docs/development.md) |
| Run a benchmark from a port's own launcher, without Python | [Launcher contract](docs/launcher.md) |
| Handle a run's exit code or failure in a tool or launcher | [Failure codes](docs/failures.md) |
| A run failed or the game shows an error screen | [Troubleshooting](docs/troubleshooting.md) |
| Open an issue or a pull request, review, merge | [Contributing](docs/contributing.md) |

Follow the [contributing rules](docs/contributing.md) for every pull request
(in-game validation, CI green before review, cross-review), and the
[project constitution](.specify/memory/constitution.md) when
changing a scenario or output format. Keep game data, saves, local tools and
capture artifacts in Git-ignored locations. See the development guide for
checks that run without the game.
