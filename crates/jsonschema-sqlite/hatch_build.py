"""Puts the compiled extension into the wheel and tags the wheel with its platform."""

import os
import sysconfig
from pathlib import Path

from hatchling.builders.hooks.plugin.interface import BuildHookInterface


class LibraryHook(BuildHookInterface):
    def initialize(self, version, build_data):
        library = Path(os.environ["JSONSCHEMA_SQLITE_LIBRARY"])
        # Set when the library is built for another platform than the one running the build.
        platform = (
            os.environ.get("JSONSCHEMA_SQLITE_PLATFORM") or sysconfig.get_platform()
        )
        build_data["force_include"][str(library)] = f"jsonschema_sqlite/{library.name}"
        build_data["pure_python"] = False
        build_data["tag"] = "py3-none-" + platform.replace("-", "_").replace(".", "_")
