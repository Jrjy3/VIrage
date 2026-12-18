# Credits

VIrage × BenchFlight is free software under the [GNU General Public License, version 3 or later](LICENSE) (GPL-3.0-or-later), co-authored and maintained by `enzofrnt` and `fixafail`. It builds on the work below.

| Project | What VIrage takes from it | How |
| --- | --- | --- |
| [ScriptHook VI](https://hexm.net/) ([former GitHub](https://github.com/modpapi/scripthook-vi)) and its GTA VI NativeDB (CC BY 4.0) | The addresses and argument layouts of the game's script functions (natives); how its script tick and story-mode gate work | Up to 0.7.x: the DLL of v0.7 (`crates/virage`, removed in v1.0) called natives at addresses from its table and followed its tick rules, rewritten in Rust. VIrage used ScriptHook VI itself until 0.6; since 0.7 none of its code is built or shipped, and the v1.0 DLL does not use its table |
| [BenchFlight](https://github.com/fixafail/BenchFlight) | Co-author & unified Rust core (per-frame engine, W^X/SEH hooks, ETW frame-generation check, RAGE-9 settings reader, native PDH monitor, verifier, Win32 overlay, offline `report.html`) | Merged into `VIrage-bench/VIrage` on `dev-v1` as the joint VIrage × BenchFlight v1.0 benchmark |
| [GTAVI-Bench](https://github.com/Kiloutre/GTAVI-Bench) | The camera-only flight: a scripted camera flies the route, the character stays put | `motion = "camera"`. Ideas only: none of its code is used |
| [Victory](https://github.com/modpapi/scripthook-vi/blob/main/hosts/victory/load_host_dlls.patch) and Kelvaroq | The ports VIrage was built on, and their `LOAD_DLLS` support | Launched by `record.py`, like any other port |
| [Androtim](https://github.com/VIrage-bench/VIrage/pull/22) | MiniXS support: recognising the port, its `LARP_*` settings, its `play` command and its separate log | `virage/record.py`, from pull request #22 |
| [windows-sys](https://github.com/microsoft/windows-rs) (MIT) | Windows API bindings | Compiled into `virage.dll` |

If you take natives from another table, such as Menyoo DX12, credit it here and next
to the code that uses them.
