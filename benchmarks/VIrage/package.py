"""Build the release: virage.exe with its tools, the wheel, the sources and checksums."""

import argparse
import hashlib
import importlib.metadata
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

from prepare_tools import REVISION, prepare
from virage.track_config import read_track

ROOT = Path(__file__).resolve().parent


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def git(*arguments):
    return subprocess.check_output(["git", "-C", ROOT, *arguments], text=True, encoding="utf-8")


def fill(template, output, **values):
    text = (ROOT / "packaging" / template).read_text(encoding="utf-8")
    for name, value in values.items():
        text = text.replace(f"@{name}@", value)
    output.write_text(text, encoding="utf-8", newline="\r\n")


def copy_licenses(sources, output):
    """Every license a binary distribution must carry. A missing one stops the build."""
    output.mkdir()
    files = {
        "VIrage": ROOT / "LICENSE",
        "ScriptHook-VI": sources / "scripthook-vi/LICENSE",
        "NativeDB": sources / "scripthook-vi/nativedb/db/LICENSE",
        "Python": Path(sys.base_prefix) / "LICENSE.txt",
    }
    [files["PyInstaller"]] = [
        file.locate()
        for file in importlib.metadata.files("pyinstaller")
        if file.name == "COPYING.txt"
    ]
    files["libffi"] = ROOT / "packaging/libffi-LICENSE.txt"
    for library in (sources / "libraries").iterdir():
        [files[library.name]] = library.glob("LICENSE*")
    for name, source in files.items():
        shutil.copyfile(source, output / f"{name}.txt")


def package(output, cmake):
    version = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"][
        "version"
    ]
    name = f"virage-v{version}"
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output, prefix="package-") as temporary:
        work = Path(temporary)
        sources = work / f"{name}-source"
        prepare(work / "tools", cmake, sources)
        subprocess.run(
            [sys.executable, "-m", "PyInstaller", "--onedir", "--console", "--noupx"]
            + ["--noconfirm", "--log-level", "WARN", "--name", "virage"]
            + ["--distpath", work / "dist", "--workpath", work / "build", "--specpath", work]
            # Optional modules the runner does without; they bring OpenSSL and others along.
            + [f"--exclude-module={module}" for module in ("_hashlib", "_ssl", "_bz2", "_lzma")]
            + [ROOT / "record.py"],
            check=True,
        )

        app = work / f"{name}-win-x64"
        (work / "dist/virage").rename(app)
        shutil.copytree(work / "tools", app / "tools")
        shutil.copytree(ROOT / "tracks", app / "tracks")
        shutil.copy2(ROOT / "sample-load.ps1", app)
        fill("README.txt", app / "README.txt", VERSION=version)
        copy_licenses(sources, app / "licenses")
        hook_revision, hook_patch = (
            (app / "tools/shvi/revision.txt").read_text(encoding="utf-8").splitlines()
        )
        manifest = {
            "schema": 1,
            "version": version,
            "commit": git("rev-parse", "HEAD").strip(),
            "modified": bool(git("status", "--porcelain").strip()),
            "hook_revision": hook_revision,
            "hook_patch": hook_patch,
            "tracks": {
                path.stem: read_track(path)[0].track_sha256
                for path in sorted((app / "tracks").glob("*.toml"))
            },
            "files": {
                path.relative_to(app).as_posix(): digest(path)
                for path in sorted(app.rglob("*"))
                if path.is_file()
            },
        }
        (app / "manifest.json").write_text(
            json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n"
        )

        # The wheel carries the same tools and licenses as the zip.
        subprocess.run(
            ["uv", "build", "--wheel", "--out-dir", work / "wheel", ROOT],
            env=os.environ | {"VIRAGE_BUNDLE": str(app)},
            check=True,
        )
        [wheel] = (work / "wheel").glob("*.whl")

        # The working files rather than a commit: what was built, whatever its state.
        listed = git("ls-files", "-z", "--cached", "--others", "--exclude-standard").split("\0")
        for file in filter(None, listed):
            if (ROOT / file).is_file():
                target = sources / "virage" / file
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(ROOT / file, target)
        fill(
            "SOURCE.txt",
            sources / "README.txt",
            VERSION=version,
            REVISION=REVISION,
            LIBRARIES=" ".join(
                f"-DFETCHCONTENT_SOURCE_DIR_{library.name.upper()}=../libraries/{library.name}"
                for library in sorted((sources / "libraries").iterdir())
            ),
        )

        archives = [
            Path(shutil.make_archive(output / folder.name, "zip", work, folder.name))
            for folder in (app, sources)
        ]
        archives.append(Path(shutil.copy2(wheel, output)))
    (output / "SHA256SUMS").write_text(
        "".join(f"{digest(path)}  {path.name}\n" for path in archives),
        encoding="utf-8",
        newline="\n",
    )
    for path in archives:
        print(f"{path} ({path.stat().st_size / 1e6:.1f} MB)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=Path("dist"))
    parser.add_argument("--cmake", help="CMake executable (auto-detected by default)")
    args = parser.parse_args()
    try:
        package(args.output.resolve(), args.cmake)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"Packaging failed: {error}\n")
