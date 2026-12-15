# Install and use VIrage

## Install a release

Download `virage-v<version>-win-x64.zip` from the
[releases page](https://github.com/VIrage-bench/VIrage/releases) and unpack it.
It needs no Python, Git or Build Tools. Run `virage.exe` with the options this
guide gives for `record.py`:

~~~powershell
.\virage.exe --track virage-reference --executable 'D:\Victory\victory.exe' `
    --game 'D:\Game\game_scarlett_master.exe' --save 'D:\Saves\7952987A\saves'
~~~

Keep the folder together: `virage.exe` uses the `tools` and `tracks` folders next
to it. Results go in `runs\` in the current folder. The executables are not
signed, so Windows or an antivirus may warn about them. Compare the zip's
`Get-FileHash` value with `SHA256SUMS` from the release page.

## Install the Python package

`uvx virage-bench` runs VIrage from [PyPI](https://pypi.org/project/virage-bench/)
without installing it; `uv tool install virage-bench` or `pip install virage-bench`
installs the `virage` command. The options are the same as for `record.py`. The
package has the built tools and the tracks, and only exists for Windows x64.

## Install from a checkout

Install the [prerequisites](../README.md#prerequisites) first: Git, uv and Visual Studio 2022 Build Tools with **Desktop development with C++** (x64 compiler, Windows SDK, CMake), all available through winget. CMake can also come from PATH.

~~~powershell
uv sync --locked
uv run --locked python record.py --help
~~~

Prepare ScriptHook for Victory.

~~~powershell
uv run --locked python prepare_tools.py
~~~

uv selects Python 3.12 from `.python-version`. The runner uses the Python standard library. Preparation fetches and verifies the pinned ScriptHook VI commit and builds the runtime and plugins under `local/tools/`. It reuses an equivalent build. Use `--cmake` to select an executable explicitly.

## Record with Victory

Pass the port executable as `--executable` and the main game executable as `--game`. VIrage uses the latter’s parent directory for the game files. Both paths are required. Use a Victory-compatible port that [can load DLLs](../README.md#the-port-must-load-dlls), the supported title’s Xbox 1.0.2.1 files and optionally a local `<title-id>/saves` directory. Keep local inputs under `local/` and captures under `runs/`. Git ignores both directories.

~~~powershell
uv run --locked python record.py --track virage-reference --executable 'D:\Victory\victory.exe' `
    --game 'D:\Game\game_scarlett_master.exe' --save 'D:\Saves\7952987A\saves'
~~~

A track file supplies the route and measurement conditions. `virage-reference`
is the common baseline (the camera flies alone over six zones); `atlantic` and
`atlantic-day-night` fly a single longer route. See [track configuration](scenarios.md).

## How long a run takes

`virage-reference` takes about 11 minutes from launch to the report: about
80 s to load, then for each zone about 20 s to get there and warm up before
its measured flight. Four zones fly 51 to 60 s each, the walk through Jason's
house 46 s and the road at 180 km/h 172 s: about 7½ minutes measured. A first
launch that still prepares shaders, a slow disk or the wait for the PC to be
idle make it longer. `record.py` prints the expected duration of the chosen
track before it starts the game.

Set Victory options through its environment, `--arg=VALUE` or `--victory-arg=VALUE`. Use `--title-arg=VALUE` for title arguments and `--cache` for the derived-data cache. With `--save`, the runner copies and hashes the snapshot and routes Victory to it through `VICTORY_DATA_DIR`. Without it, Victory uses its usual data. The `--victory` shorthand remains supported.

### Record with the Kelvaroq engine

`kelvaroq-engine.exe` takes the same command line as Victory. The runner also sets each `VICTORY_*` input under its `KELVAROQ_*` name, so pass the engine as `--executable` directly. Use the save bundled with Kelvaroq. Add `--title-settings` with the player's Kelvaroq data folder. The runner then copies `settings.ini`, `storage/settings` and the profile settings stored with the saves next to the save copy, as Kelvaroq's launcher does. Without them the game stops on the legal notices.

~~~powershell
uv run --locked python record.py --track virage-reference `
    --executable 'C:\Program Files\Kelvaroq\native\kelvaroq-engine.exe' `
    --game 'D:\Game\game_scarlett_master.exe' `
    --save 'C:\Program Files\Kelvaroq\native\benchmark\virage\save\7952987A\saves' `
    --title-settings "$env:LOCALAPPDATA\Kelvaroq\data\7952987A"
~~~

Kelvaroq's own launcher stops a run after about 30 s without a new event. That cuts the 172-second fast drive short, so run a complete `virage-reference` capture through `record.py`.

The runner waits for two background-load samples below the limits. A breach during capture marks the run `contaminated`. Defaults are 15% total CPU and 20% for the busiest GPU engine outside Victory. Adjust them with `--max-background-cpu` and `--max-background-gpu`.

Use `--wpr` from an administrator terminal to [capture a Windows diagnostic trace](development.md#diagnose-a-flyover-freeze).

See the [scenario guide](scenarios.md) and [results guide](results.md).
