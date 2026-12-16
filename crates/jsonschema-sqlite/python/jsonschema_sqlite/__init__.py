"""The jsonschema-sqlite extension for Python's `sqlite3`."""

import sqlite3
import sys
from pathlib import Path

__all__ = ["library_path", "load"]

_LIBRARY_NAME = {
    "win32": "jsonschema_sqlite.dll",
    "darwin": "libjsonschema_sqlite.dylib",
}.get(sys.platform, "libjsonschema_sqlite.so")


def library_path() -> str:
    """Path to the compiled extension."""
    return str(Path(__file__).with_name(_LIBRARY_NAME))


def load(connection: sqlite3.Connection) -> None:
    """Load the extension into `connection`, leaving extension loading disabled afterwards."""
    if not hasattr(connection, "enable_load_extension"):
        raise sqlite3.NotSupportedError(
            "This Python's sqlite3 module cannot load extensions. "
            "With pyenv, reinstall Python with "
            'PYTHON_CONFIGURE_OPTS="--enable-loadable-sqlite-extensions"'
        )
    connection.enable_load_extension(True)
    try:
        connection.load_extension(library_path())
    finally:
        connection.enable_load_extension(False)
