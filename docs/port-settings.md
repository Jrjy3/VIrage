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
| `port`, `version`, `commit` | The port: from its manifest, else from the name of the executable running the game (`victory`, `kelvaroq`, `vodka`, `larp`, `minixs`, `xel`; the name itself is never recorded). `version` and `commit` only from a manifest |
| `settings` | Key → value, as text: the settings that are compared |
| `info` | Manifest only: informational fields (build id, live budgets...), recorded but never compared |
| `fingerprint` | `port_cfg#` and 12 hex digits of SHA-256 over `virage.port_settings.v1`, the port's name and the sorted `key=value` settings; `null` when unknown. The verifier recomputes it |

`series_summary.json` keeps the first run's `port_settings` under
`comparability`, `port_settings_differ_runs` lists the runs whose fingerprint
differs from it, and a warning names the fingerprints when runs differ.

Comparing two series:

- **Same port, different fingerprints:** **`PORT SETTINGS MISMATCH`**, with the
  keys that differ; the comparison is not comparable. A port on its defaults
  (none of its variables set) has no setting, so a side that sets one differs.
- **Different ports** (Victory against VODKA, say): compared as usual. The note
  names both ports; their own settings are listed, not compared.
- **Settings that change between the runs of one series:** not comparable.
- **`source: unknown`** on one side: compared, but nothing can be said about
  its port.

## Without the port's help

The in-game DLL reads the variables of the port running the game, in the
game's own process: `VICTORY_*` for Victory, `KELVAROQ_*` for Kelvaroq,
`VODKA_*` and `LARP_*` for VODKA, `LARP_*` for LARP and MiniXS, `XEL_*` for
XEL. Variables of other ports (the runner sets some for every port) are
ignored. It leaves out:

- variables that name a file, a folder, a log, DLLs or mods (a `DIR`, `PATH`,
  `FILE`, `ROOT`, `FOLDER`, `LOG`, `DLL`, `MODS` part, plural forms included);
- variables that may identify the user or the machine, or hold a secret (a
  `KEY`, `KEYS`, `TOKEN`, `SECRET`, `PASSWORD`, `COOKIE`, `SESSION`, `ACCOUNT`,
  `EMAIL`, `LICENSE`, `PROFILE`, `HOME`, `HOST`, `HOSTNAME`, `PROXY`, `SAVE`,
  `TARGET`, `PROCESS`, `PID` or `URL` part, or a part starting with `AUTH`,
  `USER`, `PASS`, `SECRET`, `TOKEN` or `CRED`);
- settings whose value looks like a path or an address (`\`, `/`, `@`, `://`,
  a leading `~` or drive letter, a `%VARIABLE%` reference), contains a control
  character or is longer than 64 characters. They are dropped, not redacted, so
  a path set on one machine only never changes the fingerprint. A ratio such as
  `21:9` is kept.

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
  },
  "info": {
    "build_id": "b99f876b",
    "dxgi_budget_mib": 15100
  }
}
~~~

- `schema_version` (1) and a non-empty `port` are required; `settings` is an
  object. `info` (optional, an object) holds what describes the build or the
  machine without being a choice: build ids, hashes, live budgets. It is
  recorded, never compared, so a new build or a budget that moves does not
  make two runs incomparable.
- A setting is a string, a number or a boolean; other values are skipped.
  Keys are letters, digits, `_`, `.` or `-`, up to 64 characters.
- Write the **values in effect**, not the defaults the user could change.
- The same filtering applies: a path, a user name or a key is dropped.

A manifest that cannot be read, or is larger than 64 KiB, is ignored with a
warning in the log, and the variables are used instead. A link is not
followed. An empty `BENCHMARK_PORT_MANIFEST` counts as unset. The location is
still being agreed with port developers (#61).
