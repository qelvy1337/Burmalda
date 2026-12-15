"""Check a release as a player gets it: unpack the zip and install the wheel, then run
each against the fake port with only Windows on PATH.

python tests/check_package.py [dist]
"""

import hashlib
import json
import os
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

from check_tools import main as check_tools

FAKE_PORT = Path(__file__).resolve().with_name("fake_port.py")
TRACK = """\
[route]
motion = "camera"
start = [100.0, 0.0, 10.0]
end = [140.0, 0.0, 10.0]

[[passes]]
name = "one"
seconds = 8
"""


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_runner(work, virage, tools):
    """A whole run against the fake port, the built-in tracks and the tools' binaries."""
    work.mkdir(exist_ok=True)
    port, game = work / "port.cmd", work / "game/game.exe"
    port.write_text(f'@"{sys.executable}" "{FAKE_PORT}"\n', encoding="ascii")
    game.parent.mkdir()
    game.touch()
    (work / "track.toml").write_text(TRACK, encoding="utf-8")
    windows = Path(os.environ["SystemRoot"])
    path = [windows / "System32", windows / "System32/WindowsPowerShell/v1.0"]
    environment = {k: v for k, v in os.environ.items() if not k.upper().startswith("PYTHON")}
    environment.update(PATH=os.pathsep.join(map(str, path)), FAKE_PORT_MODE="packaged")
    command = [virage, "--executable", port, "--game", game]
    # The real load sampler runs, but a busy build machine must not fail the check.
    command += ["--track", "track.toml", "--max-background-cpu", "100"]
    command += ["--max-background-gpu", "100"]
    code = subprocess.run(command, cwd=work, env=environment, timeout=180).returncode
    [run] = (work / "runs").iterdir()
    report = json.loads((run / "run.json").read_text(encoding="utf-8"))
    errors = (run / "load.stderr.log").read_text(encoding="utf-8", errors="replace")
    assert code == 0, f"exit code {code}: {report.get('reason')}\n{errors}"
    assert report["status"] == "complete"
    revision = (tools / "shvi/revision.txt").read_text(encoding="utf-8").split()
    assert [report["build"]["hook_revision"], report["build"]["hook_patch"]] == revision
    log = (run / "victory.log").read_text(encoding="utf-8")
    assert "inherited: '' []" in log, f"the game inherits PyInstaller settings: {log}"

    # The built-in tracks are found wherever it is started: past them, the game is missing.
    command = [virage, "--executable", "absent", "--game", "absent"]
    result = subprocess.run(
        [*command, "--track", "virage-reference"], cwd=work, env=environment, capture_output=True
    )
    assert result.returncode == 2
    assert b"pass 6/6 fast-drive" in result.stdout, result.stderr
    # In a process of its own: Windows cannot delete DLLs this one has loaded.
    subprocess.run([sys.executable, __file__, "--tools", tools], check=True)


def main(dist):
    for line in (dist / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        expected, name = line.split("  ")
        assert digest(dist / name) == expected, f"{name} does not match SHA256SUMS"
    [archive] = dist.glob("virage-v*-win-x64.zip")
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temporary:
        # A folder with a space and an accent, as players have.
        work = Path(temporary).resolve() / "Jeux vidéo"
        with zipfile.ZipFile(archive) as content:
            content.extractall(work)
        app = work / archive.stem
        manifest = json.loads((app / "manifest.json").read_text(encoding="utf-8"))
        present = {p.relative_to(app).as_posix() for p in app.rglob("*") if p.is_file()}
        assert present == {*manifest["files"], "manifest.json"}, "files differ from the manifest"
        for name, expected in manifest["files"].items():
            assert digest(app / name) == expected, f"{name} does not match the manifest"

        check_runner(work, app / "virage.exe", app / "tools")

        # The wheel, installed in an environment of its own.
        [wheel] = dist.glob("*.whl")
        environment = Path(temporary) / "venv"
        python = environment / "Scripts/python.exe"
        subprocess.run(["uv", "venv", "--quiet", environment], check=True)
        subprocess.run(
            ["uv", "pip", "install", "--quiet", "--python", python, wheel.resolve()], check=True
        )
        package = environment / "Lib/site-packages/virage"
        check_runner(
            Path(temporary) / "wheel", environment / "Scripts/virage.exe", package / "tools"
        )
        assert digest(package / "tools/shvi/shvi_core.dll") == digest(
            app / "tools/shvi/shvi_core.dll"
        )
        assert (package / "licenses/ScriptHook-VI.txt").is_file()
    print(f"{archive.name}, {wheel.name}: OK")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--tools"]:
        sys.exit(check_tools(Path(sys.argv[2])))
    main(Path(sys.argv[1] if len(sys.argv) > 1 else "dist"))
