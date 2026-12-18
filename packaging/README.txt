VIrage @VERSION@ for Windows 10/11 x64

Reproducible in-game benchmarks. Nothing to install: no Python, Git or Visual
Studio. You provide a port that runs the game and your own game files (Xbox
1.0.2.1). No save is needed: every run starts a new game.

In PowerShell, from this folder:

  .\virage.exe --track virage-reference `
      --executable 'D:\Victory\victory.exe' `
      --game 'D:\Game\game_scarlett_master.exe'

A full run takes about 11 minutes. Results go in runs\ in the current folder.
.\virage.exe --help lists every option.

Guides:  https://github.com/VIrage-bench/VIrage/tree/v@VERSION@/docs
Sources: virage-v@VERSION@-source.zip, on the same release page:
         https://github.com/VIrage-bench/VIrage/releases/tag/v@VERSION@

LICENSES

VIrage's own code is under the GNU General Public License, version 3 or later
(GPL-3.0-or-later, licenses\VIrage.txt).
tools\virage.dll is built from VIrage's Rust sources with the windows-sys crate
(MIT, licenses\windows-sys.txt). tools\BenchFlightRunner.exe links Rust crates
whose notices and full license texts are in licenses\THIRD_PARTY_LICENSES.txt.
Native addresses come from ScriptHook VI's GTA VI NativeDB
(https://github.com/modpapi/scripthook-vi, CC BY 4.0).
licenses\ also holds the licenses of Python and the libraries included.

VIrage is not affiliated with the game's publisher. No game files are included.
