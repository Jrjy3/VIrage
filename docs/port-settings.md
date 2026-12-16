# Port settings

Ports change how the game renders outside its own settings menu: VRAM and
texture-cache budgets, render threads, shader caches, upscalers, lighting
options. Two runs with the same game settings can run under very different
port settings, so every run document records them, next to the game
settings' `cfg#` fingerprint.

## What a run records

`run_NN.json` `port_settings`:

| Member | Meaning |
| --- | --- |
| `source` | `manifest` when the port published `port.json`; `environment` when read from the port's variables; `unknown` when neither |
| `port`, `version`, `commit` | The port, as the manifest names it (`version` and `commit` only from a manifest) |
| `settings` | Key → value, as text |
| `fingerprint` | `port_cfg#` and 12 hex digits of SHA-256 over the port's name and the sorted `key=value` lines; `null` when unknown |

`series_summary.json` keeps the first run's `port_settings` under
`comparability`, and `port_settings_differ_runs` lists the runs whose
fingerprint differs from it. Comparing two series whose fingerprints differ
gives **`PORT SETTINGS MISMATCH`**, with the keys that differ, and the
comparison is not comparable. A run with `source: unknown` is still compared,
but nothing can be said about its port.

## Without the port's help

The in-game DLL reads the variables of the known ports in the game's own
process: `VICTORY_*`, `KELVAROQ_*`, `LARP_*`, `VODKA_*`. It leaves out the
variables that name a file, a folder or DLLs (`*_DIR`, `*_PATH`, `*_FILE`,
`*_DLL`, `*_DLLS`, `*_MODS`, `*_LOG`) or that may hold a secret or an identity
(a `TOKEN`, `SECRET`, `PASSWORD`, `KEY`, `AUTH`, `COOKIE`, `SESSION`, `USER`,
`ACCOUNT` or `EMAIL` part). A value that looks like a path or an address
(`\`, `/`, `:`, `@`, `~`), or is longer than 64 characters, is recorded as
`<redacted>`.

This only sees what the port reads from its environment. Options set in a
launcher or a configuration file need a manifest.

## Publishing a manifest

A port that wants its effective settings recorded writes `port.json` once
they are applied: in the folder `BENCHMARK_METRICS_DIR` names (the same as
the [collectors](collectors.md)), or at the path in `BENCHMARK_PORT_MANIFEST`.
At most 64 KiB.

~~~json
{
  "schema_version": 1,
  "port": "vodka",
  "version": "0.7.6",
  "commit": "abc1234",
  "settings": {
    "vram_budget_mib": 12288,
    "texture_cache_mib": 2048,
    "upscaler": "fsr3",
    "frame_generation": false,
    "render_threads": 6
  }
}
~~~

- `schema_version` (1) and `port` are required; `settings` is an object.
- A setting is a string, a number or a boolean; other values are skipped.
  Keys are letters, digits, `_`, `.` or `-`, up to 64 characters.
- Write the **values in effect**, not the defaults the user could change.
- The same redaction applies: never put a path, a user name or a key in it.

A manifest that cannot be read is ignored with a warning in the log, and the
variables are used instead.
