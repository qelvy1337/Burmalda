# Develop VIrage

| File | Responsibility |
| --- | --- |
| [virage/record.py](../virage/record.py) | CLI, launch, supervision, load monitoring and reports |
| [sample-load.ps1](../sample-load.ps1) | Windows CPU and GPU load sampling |
| [virage/track_config.py](../virage/track_config.py) | Read and validate tracks |
| [record.py](../record.py) | Run `virage` from a checkout |
| [prepare_tools.py](../prepare_tools.py) | Fetch, verify and build the pinned ScriptHook VI revision |
| [tracks/](../tracks/) | Built-in routes, timing and starting conditions |
| [plugins/](../plugins/) | C++ scenarios and shared functions |
| [present-probe.inc](../present-probe.inc) | Capture DXGI presentation calls |
| [package.py](../package.py) | Build the release files: zip, wheel and sources |
| [hatch_build.py](../hatch_build.py) | Put the built tools in the wheel |
| [tests/](../tests/) | Tests that run without the game, and the check of built binaries |
| [Specification](../specs/001-reproducible-benchmark/spec.md) | Scope and acceptance criteria in the Spec Kit source |

## VS Code

Run `uv sync --locked` and install the workspace’s recommended Python,
Ruff and Even Better TOML extensions. Verify that VS Code uses the `.venv` interpreter. Saving a
Python file applies Ruff formatting and safe lint fixes. Ruff reads the
project rules from `pyproject.toml` and prefers the version from the environment.
Even Better TOML formats TOML files on save, including files in `tracks/`.

## Checks without the game

~~~powershell
uv sync --locked
uv run --locked ruff check
uv run --locked ruff format --check
uv run --locked python -m compileall -q virage record.py prepare_tools.py path_tool.py package.py
uv run --locked python record.py --help
uv run --locked pytest
git diff --check
~~~

The tests check the tracks, the frame statistics and the exit codes, and run
`record.py` against a fake port that finishes, crashes, freezes or reports an
error. They do not replace a reference run in the game.

`test_reference_is_unchanged` pins the `track.sha256` of `virage-reference`.
If you change that track or one of its zones on purpose, update the value in
`tests/test_tracks.py`: results from before the change are no longer comparable.

[CI](../.github/workflows/ci.yml) runs these checks on every pull request and
on `main`. It also builds the
release package from scratch and runs it on another machine against the fake port.

Ruff and pytest are installed with the development dependencies. To fix lint issues
that Ruff can fix safely and then format the Python code, run:

~~~powershell
uv run --locked ruff check --fix
uv run --locked ruff format
~~~

After changing a plugin or probe, use `uv run --locked python prepare_tools.py` to rebuild without launching the game, then `uv run --locked python tests/check_tools.py` to check that every binary loads and needs no Visual C++ runtime. See [build prerequisites](usage.md#install-from-a-checkout).

For collection changes, check the raw format, timestamps and whether partial data remains readable after an interruption. Changes to the in-game measurement path require a reference run under the [project constitution](../.specify/memory/constitution.md). [Spec Kit](https://github.com/github/spec-kit) manages project specifications.

## Publish a release

A release holds `virage-v<version>-win-x64.zip`, the wheel for PyPI, the sources
of everything in them and `SHA256SUMS`. ScriptHook VI is under the GPL, so always publish the
source archive with the binaries.

1. Set `version` in `pyproject.toml`, run `uv lock` and merge to `main`.
2. Push the tag `v<version>` on that commit. The
   [release workflow](../.github/workflows/release.yml) runs CI, then creates a
   **draft** release with the package CI checked and a provenance attestation.
3. Download the zip from the draft and make a complete `virage-reference` run in
   the game with it. CI cannot do this.
4. Publish the draft if the run is `complete`. The
   [PyPI workflow](../.github/workflows/pypi.yml) then uploads that same wheel. Otherwise delete the draft, fix
   the problem and release a new version.

A version cannot be uploaded to PyPI twice, even after deleting it.

PyPI accepts the workflow as a trusted publisher, without a token. Set it up once,
before the first upload: on PyPI, under *Publishing*, add a pending publisher for
project `virage-bench`, owner `VIrage-bench`, repository `VIrage`, workflow
`pypi.yml`, environment `pypi`.

To build the same files in `dist/` and check them locally:

~~~powershell
uv run --locked --group release python package.py
uv run --locked python tests/check_package.py
~~~

## Diagnose a flyover freeze

Open a Windows terminal as administrator and append `--wpr` to the usual
`record.py` command. VIrage starts Windows Performance Recorder before the
game launches and saves CPU, disk, file and handle activity to
`diagnostics.etl` in the run directory, including after a freeze. Open the
trace in Windows Performance Analyzer. Runs marked `diagnostic: true` in
`run.json` are for troubleshooting.

Set `trace = true` in the relevant track pass to write calls to `p<pass>-flight-native.csv`. A `move_returned` marker means control returned, including after an exception caught by ScriptHook. Check `shvi/shvi.log` and `victory.log` for the actual result.

After twelve seconds without a presentation, the runner attempts to save thread stacks and synchronization handles to `flight-hang.dmp`. If the process is still alive two seconds later, it captures `flight-hang-followup.dmp` so you can see which threads remain blocked. Open both dumps in WinDbg and use `~* kn` to compare thread stacks. If retained, Victory’s PDB is in its build folder.
