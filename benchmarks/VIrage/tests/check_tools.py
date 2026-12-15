"""Check the binaries prepare_tools.py built: complete, x64, loadable, and with no
need for the Visual C++ runtime, which a player's PC may not have.

Run after prepare_tools.py: python tests/check_tools.py [local/tools]
"""

import ctypes
import json
import re
import struct
import sys
from pathlib import Path

SCENARIOS = ("benchmark_lighting", "benchmark_flyover", "benchmark_aircraft", "route_scout")
BINARIES = (
    "shvi_core.dll",
    "plugins/hello_engine.asi",
    *(f"scenarios/{name}.asi" for name in SCENARIOS),
)
# Windows 10 and later ship ucrtbase.dll, not these.
RUNTIME = re.compile(r"(vcruntime|msvcp|concrt|vcomp)\d+.*\.dll|ucrtbased\.dll", re.I)


def imports(data):
    """The DLL names in a PE file's import and delay-import tables."""
    [pe] = struct.unpack_from("<I", data, 0x3C)
    if data[pe : pe + 4] != b"PE\0\0":
        raise ValueError("not a PE file")
    machine, sections = struct.unpack_from("<HH", data, pe + 4)
    [optional_size] = struct.unpack_from("<H", data, pe + 20)
    optional = pe + 24
    if machine != 0x8664 or data[optional : optional + 2] != b"\x0b\x02":
        raise ValueError("not an x64 binary")
    table = [
        struct.unpack_from("<IIII", data, optional + optional_size + 40 * index + 8)
        for index in range(sections)
    ]

    def offset(rva):
        for size, start, raw_size, raw in table:
            if start <= rva < start + max(size, raw_size):
                return rva - start + raw
        raise ValueError(f"address outside every section: {rva:#x}")

    names = []
    # (data directory, descriptor size, position of the name in it)
    for directory, size, position in ((1, 20, 12), (13, 32, 4)):
        [rva] = struct.unpack_from("<I", data, optional + 112 + 8 * directory)
        if not rva:
            continue
        entry = offset(rva)
        while name := struct.unpack_from("<I", data, entry + position)[0]:
            start = offset(name)
            names.append(data[start : data.index(b"\0", start)].decode("ascii"))
            entry += size
    return names


def main(tools):
    bundle = tools.resolve() / "shvi"
    errors = []
    for name in BINARIES:
        path = bundle / name
        try:
            needed = imports(path.read_bytes())
            if runtime := [dll for dll in needed if RUNTIME.fullmatch(dll)]:
                errors.append(f"{name}: needs {', '.join(runtime)}")
            ctypes.WinDLL(str(path))
            print(f"{name}: {', '.join(needed)}")
        except (OSError, ValueError, struct.error) as error:
            errors.append(f"{name}: {error}")
    core = ctypes.WinDLL(str(bundle / "shvi_core.dll")) if not errors else None
    if core and not hasattr(core, "victory_on_title_mapped"):
        errors.append("shvi_core.dll: the port's entry point victory_on_title_mapped is missing")
    natives = json.loads((bundle / "natives/1794606036.json").read_text(encoding="utf-8"))
    if not natives["natives"]:
        errors.append("natives/1794606036.json: no natives")
    if len((bundle / "revision.txt").read_text(encoding="utf-8").splitlines()) != 2:
        errors.append("revision.txt: expected the ScriptHook revision and the patch hash")
    for error in errors:
        print(f"error: {error}", file=sys.stderr)
    return bool(errors)


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1] if len(sys.argv) > 1 else "local/tools")))
