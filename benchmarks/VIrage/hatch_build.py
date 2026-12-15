"""Adds the tools package.py built to the wheel, which then only fits Windows x64.

Without VIRAGE_BUNDLE, as in `uv sync`, the package has no tools: prepare_tools.py
builds them in local/tools.
"""

import os
from pathlib import Path

from hatchling.builders.hooks.plugin.interface import BuildHookInterface


class BundleHook(BuildHookInterface):
    def initialize(self, version, build_data):
        bundle = os.environ.get("VIRAGE_BUNDLE")
        if not bundle or version == "editable":
            return
        for name in ("tools", "licenses"):
            folder = Path(bundle) / name
            if not folder.is_dir():
                raise FileNotFoundError(folder)
            build_data["force_include"][str(folder)] = f"virage/{name}"
        build_data["pure_python"] = False
        build_data["tag"] = "py3-none-win_amd64"
