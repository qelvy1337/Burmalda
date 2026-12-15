# VIrage

Reproducible in-game benchmarks for Windows 10/11 x64, with extensible
measurement probes. The same camera flights run under recorded conditions, and
the raw results are kept.

```powershell
pip install virage-bench
virage --track virage-reference --executable 'D:\Victory\victory.exe' `
    --game 'D:\Game\game_scarlett_master.exe' --save 'D:\Saves\7952987A\saves'
```

With [uv](https://docs.astral.sh/uv/), `uvx virage-bench` runs it without installing.

You provide a port that can load DLLs (`VICTORY_LOAD_DLLS`), the game's Xbox
1.0.2.1 files and, so that runs can be compared, a reference save. ScriptHook VI
and the benchmark plugins are included. A full run takes about 11 minutes;
results go in `runs\` in the current folder.

- [Guides](https://github.com/VIrage-bench/VIrage/tree/main/docs)
- [Releases](https://github.com/VIrage-bench/VIrage/releases): the same tool as a
  zip that needs no Python, and the sources of each version

## Licenses

VIrage's own code is under the MIT License. The binaries in `virage/tools` are
built from a modified [ScriptHook VI](https://github.com/modpapi/scripthook-vi)
and distributed under the GNU General Public License, version 3 or later,
without any warranty. Their exact sources are in `virage-v<version>-source.zip`
on the page of the same release. The native table adapts the GTA VI NativeDB
from ScriptHook VI, under CC BY 4.0, with the natives VIrage's scenarios call
merged in. `virage/licenses` holds every license.

VIrage is not affiliated with the game's publisher. No game files are included.
