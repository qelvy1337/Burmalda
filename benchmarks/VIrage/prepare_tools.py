"""Build ScriptHook VI from a pinned upstream revision for the local recorder."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
SCRIPTHOOK_REPOSITORY = "https://github.com/modpapi/scripthook-vi.git"
# Upstream with the owner tick (ABI 1.10, script_owner_tick): the scripted camera
# must be created and destroyed on a tick that follows a script able to own it.
REVISION = "bfb9a3e3b48bc6299fcce8296d1768f9ef941de9"
HOST_START = """return shvi::Start(shvi::HostInfoFromTitle(static_cast<HMODULE>(i->image_base), i->exe_path),
                               shvi::StartKind::Hosted);"""
HOST_WITH_ROOT = r"""auto host = shvi::HostInfoFromTitle(static_cast<HMODULE>(i->image_base), i->exe_path);
            wchar_t root[32768];
            auto length = GetEnvironmentVariableW(L"BENCHMARK_SHVI_ROOT", root, static_cast<DWORD>(std::size(root)));
            if (length >= std::size(root)) return SHVI_E_UNSUPPORTED;
            if (length) {
                host.exeDir.assign(root, length);
                host.shviDir = host.exeDir + L"\\shvi";
            }
            return shvi::Start(std::move(host), shvi::StartKind::Hosted);"""
SCENARIO_NATIVES = (
    "PLAYER_PED_ID",
    "GET_ENTITY_COORDS",
    "IS_SCREEN_FADED_IN",
    "SET_CLOCK_TIME",
    "IS_GAMEPLAY_CAM_RENDERING",
    "IS_PLAYER_PLAYING",
    "GET_GAMEPLAY_CAM_ROT",
    "GET_CLOCK_HOURS",
    "GET_FINAL_RENDERED_CAM_COORD",
    "FREEZE_ENTITY_POSITION",
    "SET_ENTITY_COORDS",
    "SET_WEATHER_TYPE",
    "GET_NEXT_WEATHER_TYPE_HASH_NAME",
    "SET_PED_DENSITY_MULTIPLIER_THIS_FRAME",
    "SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME",
    "SET_ENTITY_COORDS_NO_OFFSET",
    "IS_PED_IN_ANY_VEHICLE",
    "SET_ENTITY_COLLISION",
    "GET_ENTITY_COLLISION_DISABLED",
    "START_PLAYER_TELEPORT",
    "GET_PLAYER_INDEX",
    "GET_ENTITY_HEADING",
    "TASK_FLY_TO_COORD",
    "SET_PED_GRAVITY",
    "SET_ENTITY_HAS_GRAVITY",
    # Actor flight: face the route and steer the camera along it.
    "SET_ENTITY_ROTATION",
    "SET_ENTITY_HEADING",
    "SET_CONTROL_VALUE_NEXT_FRAME",
    "GET_FINAL_RENDERED_CAM_ROT",
    # Actor flight under a scripted camera held to the actor.
    "CREATE_CAMERA_WITH_PARAMS",
    "ATTACH_CAM_TO_ENTITY",
    "SET_CAM_ROT",
    "SET_CAM_ACTIVE",
    "RENDER_SCRIPT_CAMS",
    "DESTROY_CAM",
    # Camera motion: a free camera flies the route, the character stays hidden.
    "SET_CAM_COORD",
    "SET_ENTITY_VISIBLE",
    "SET_FOCUS_POS_AND_VEL",
    "CLEAR_FOCUS",
)
AIRCRAFT_NATIVES = (
    "GET_ENTITY_MODEL",
    "SET_PED_INTO_VEHICLE",
    "SET_VEHICLE_ENGINE_ON",
    "IS_PED_IN_VEHICLE",
    "SET_ENTITY_VELOCITY",
    "GET_ENTITY_HEIGHT_ABOVE_GROUND",
)
PRESENT_ENTRY = "void OnPresent(IDXGISwapChain* sc, ID3D12CommandQueue* lastDirect) {"


def replace_once(path, before, after):
    source = path.read_text(encoding="utf-8")
    if source.count(before) != 1:
        raise ValueError(f"ScriptHook patch target changed: {path.name}")
    path.write_text(source.replace(before, after), encoding="utf-8")


def find_cmake(explicit):
    if explicit:
        resolved = shutil.which(explicit)
        if resolved:
            return resolved
        raise ValueError(f"CMake executable not found: {explicit}")
    if resolved := shutil.which("cmake"):
        return resolved

    program_files = os.environ.get("ProgramFiles(x86)")
    if program_files:
        vswhere = Path(program_files) / "Microsoft Visual Studio/Installer/vswhere.exe"
        if vswhere.is_file():
            installations = subprocess.check_output(
                [
                    vswhere,
                    "-products",
                    "*",
                    "-version",
                    "[17.0,18.0)",
                    "-requires",
                    "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                    "-property",
                    "installationPath",
                ],
                text=True,
            ).splitlines()
            for installation in installations:
                cmake = (
                    Path(installation)
                    / "Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe"
                )
                if cmake.is_file():
                    return str(cmake)
    raise ValueError("Install CMake or pass its executable path with --cmake")


def prepare(root, cmake, sources_output=None):
    """Build into `root`. With `sources_output`, always build, and copy there the exact
    sources used: ScriptHook with our changes and the libraries CMake fetched."""
    root.mkdir(parents=True, exist_ok=True)
    probe = (ROOT / "present-probe.inc").read_text(encoding="utf-8")
    scenarios = ("benchmark_lighting", "benchmark_flyover", "benchmark_aircraft", "route_scout")
    sources = {
        name: (ROOT / "plugins" / name).with_suffix(".cpp").read_text(encoding="utf-8")
        for name in scenarios
    }
    headers = {
        name: (ROOT / "plugins" / name).read_text(encoding="utf-8")
        for name in ("benchmark_scene.hpp", "benchmark_route.hpp")
    }
    natives = SCENARIO_NATIVES + AIRCRAFT_NATIVES
    inputs = (
        HOST_WITH_ROOT
        + probe
        + "".join(headers.values())
        + "".join(sources.values())
        + repr(natives)
    )
    patch_id = hashlib.sha256(inputs.encode()).hexdigest()
    revision = f"{REVISION}\n{patch_id}\n"
    bundle = root / "shvi"
    marker = bundle / "revision.txt"
    if (
        sources_output is None
        and marker.is_file()
        and marker.read_text(encoding="utf-8") == revision
        and all(
            (bundle / item).is_file()
            for item in (
                "shvi_core.dll",
                "plugins/hello_engine.asi",
                "natives/1794606036.json",
                *(f"scenarios/{name}.asi" for name in scenarios),
            )
        )
    ):
        print(f"ScriptHook VI: {bundle}")
        return

    if not shutil.which("git"):
        raise ValueError("Install Git for Windows and add git to PATH")
    cmake = find_cmake(cmake)
    with tempfile.TemporaryDirectory(dir=root, prefix="shvi-build-") as temp:
        project = Path(temp) / "source"
        build = Path(temp) / "build"
        subprocess.run(["git", "init", "--quiet", project], check=True)
        subprocess.run(
            [
                "git",
                "-C",
                project,
                "fetch",
                "--depth",
                "1",
                SCRIPTHOOK_REPOSITORY,
                REVISION,
            ],
            check=True,
        )
        subprocess.run(
            ["git", "-C", project, "checkout", "--quiet", "--detach", "FETCH_HEAD"], check=True
        )
        verified = subprocess.check_output(
            ["git", "-C", project, "rev-parse", "HEAD"], text=True
        ).strip()
        if verified != REVISION:
            raise ValueError(f"Unexpected ScriptHook revision: {verified}")
        replace_once(project / "src/core/core_main.cpp", HOST_START, HOST_WITH_ROOT)
        replace_once(
            project / "src/core/overlay_d3d12.cpp",
            PRESENT_ENTRY,
            f"{probe}\n{PRESENT_ENTRY}\n    if (BenchmarkPresent(sc)) return;",
        )
        for name, header in headers.items():
            (project / name).write_text(header, encoding="utf-8")
        with (project / "CMakeLists.txt").open("a", encoding="utf-8") as cmake_file:
            for name, source in sources.items():
                (project / f"{name}.cpp").write_text(source, encoding="utf-8")
                cmake_file.write(f"\nshvi_add_mod({name} SOURCES {name}.cpp NO_INSTALL)\n")
        subprocess.run(
            [cmake, "-S", project, "-B", build, "-G", "Visual Studio 17 2022", "-A", "x64"],
            check=True,
        )
        subprocess.run(
            [
                cmake,
                "--build",
                build,
                "--config",
                "Release",
                "--parallel",
                "4",
                "--target",
                "shvi_core",
                "hello_engine",
                *scenarios,
            ],
            check=True,
        )
        marker.unlink(missing_ok=True)
        for target, destination in (
            ("shvi_core.dll", "shvi_core.dll"),
            ("hello_engine.asi", "plugins/hello_engine.asi"),
            *((f"{name}.asi", f"scenarios/{name}.asi") for name in scenarios),
        ):
            [artifact] = build.rglob(target)
            output = bundle / destination
            output.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(artifact, output)
        native_table = bundle / "natives/1794606036.json"
        native_table.parent.mkdir(parents=True, exist_ok=True)
        crossmaps = sorted((project / "crossmap").glob("*_xbox_1.0.2.1.json"))
        if len(crossmaps) != 1:
            raise ValueError(f"Expected one Xbox 1.0.2.1 crossmap, found {len(crossmaps)}")
        base = json.loads(crossmaps[0].read_text(encoding="utf-8"))
        extended = json.loads(
            (project / "nativedb/db/1794606036/native_table_full.json").read_text(encoding="utf-8")
        )
        for name in natives:
            if name not in base["natives"]:
                base["natives"][name] = extended["natives"][name]
        native_table.write_text(json.dumps(base, indent=2) + "\n", encoding="utf-8")
        if sources_output:
            ignore = shutil.ignore_patterns(".git")
            shutil.copytree(project, sources_output / "scripthook-vi", ignore=ignore)
            for library in sorted((build / "_deps").glob("*-src")):
                name = library.name.removesuffix("-src")
                shutil.copytree(library, sources_output / "libraries" / name, ignore=ignore)
        marker.write_text(revision, encoding="utf-8")
        print(f"ScriptHook VI: {bundle}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tools", type=Path, default=Path("local/tools"))
    parser.add_argument("--cmake", help="CMake executable (auto-detected by default)")
    args = parser.parse_args()
    if os.name != "nt":
        parser.error("ScriptHook preparation requires Windows")
    try:
        prepare(args.tools.resolve(), args.cmake)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"ScriptHook preparation failed: {error}\n")
