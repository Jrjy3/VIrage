# VIrage

Reproducible in-game benchmarks for Windows 10/11 x64, with extensible
measurement probes. The same camera flights run under recorded conditions, and
the raw results are kept.

```powershell
pip install virage-bench
virage --track virage-reference --executable 'D:\Victory\victory.exe' `
    --game 'D:\Game\game_scarlett_master.exe'
```

With [uv](https://docs.astral.sh/uv/), `uvx virage-bench` runs it without installing.

You provide a port that runs the game and the game's Xbox 1.0.2.1 files. No
save is needed: every run starts a new game, straight into the world.
`virage.dll`, which flies the camera and records the frames, is included and
loaded into the port by VIrage. A full run takes about 11 minutes; results go in
`runs\` in the current folder.

- [Guides](https://github.com/VIrage-bench/VIrage/tree/main/docs)
- [Releases](https://github.com/VIrage-bench/VIrage/releases): the same tool as a
  zip that needs no Python, and the sources of each version

## Licenses

VIrage's own code is under the GNU General Public License, version 3 or later
(GPL-3.0-or-later). `virage/tools/virage.dll` is built from VIrage's Rust sources
with the windows-sys crate (MIT). Its native addresses come from ScriptHook VI's
GTA VI NativeDB (CC BY 4.0), credited in CREDITS.md.
The sources of each version are in `virage-v<version>-source.zip` on its release
page. `virage/licenses` holds every license.

VIrage is not affiliated with the game's publisher. No game files are included.
