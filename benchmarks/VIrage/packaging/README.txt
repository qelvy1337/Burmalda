VIrage @VERSION@ for Windows 10/11 x64

Reproducible in-game benchmarks. Nothing to install: no Python, Git or Visual
Studio. You provide a port that supports VICTORY_LOAD_DLLS, your own game files
(Xbox 1.0.2.1) and, so that runs can be compared, a reference save.

In PowerShell, from this folder:

  .\virage.exe --track virage-reference `
      --executable 'D:\Victory\victory.exe' `
      --game 'D:\Game\game_scarlett_master.exe' `
      --save 'D:\Saves\7952987A\saves'

A full run takes about 11 minutes. Results go in runs\ in the current folder.
.\virage.exe --help lists every option.

Guides:  https://github.com/VIrage-bench/VIrage/tree/v@VERSION@/docs
Sources: virage-v@VERSION@-source.zip, on the same release page:
         https://github.com/VIrage-bench/VIrage/releases/tag/v@VERSION@

LICENSES

VIrage's own code is under the MIT License (licenses\VIrage.txt).
The files in tools\ are built from ScriptHook VI, changed by VIrage, with
VIrage's plugins. Those binaries are distributed under the GNU General Public
License, version 3 or later (licenses\ScriptHook-VI.txt), without any warranty.
tools\shvi\natives\ adapts the GTA VI NativeDB from ScriptHook VI
(https://github.com/modpapi/scripthook-vi), licensed under CC BY 4.0
(licenses\NativeDB.txt): VIrage merged in the natives its scenarios call.
licenses\ also holds the licenses of the libraries included.

VIrage is not affiliated with the game's publisher. No game files are included.
