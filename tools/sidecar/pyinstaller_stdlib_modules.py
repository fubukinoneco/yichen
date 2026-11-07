from __future__ import annotations

from pathlib import Path
import sysconfig


_EXCLUDED_PARTS = frozenset(
    {
        "idlelib",
        "site-packages",
        "dist-packages",
        "test",
        "tests",
        "tkinter",
        "turtledemo",
    }
)
_NON_WINDOWS_TOP_LEVEL = frozenset(
    {
        "_aix_support",
        "_osx_support",
        "curses",
        "fcntl",
        "grp",
        "nis",
        "pty",
        "pwd",
        "resource",
        "syslog",
        "termios",
        "tty",
    }
)


def collect_windows_stdlib_modules() -> list[str]:
    """Return import names only; no build-machine paths enter the bundle."""
    stdlib = Path(sysconfig.get_path("stdlib")).resolve(strict=True)
    if not (stdlib / "os.py").is_file():
        raise RuntimeError("Python standard library root is incomplete")

    modules: set[str] = set()
    for source in stdlib.rglob("*.py"):
        relative = source.relative_to(stdlib)
        parts = relative.parts
        lowered = tuple(part.lower() for part in parts)
        if any(part in _EXCLUDED_PARTS for part in lowered):
            continue
        top_level = source.stem.lower() if len(parts) == 1 else lowered[0]
        if top_level in _NON_WINDOWS_TOP_LEVEL:
            continue

        module_parts = list(parts)
        if module_parts[-1] == "__init__.py":
            module_parts.pop()
        else:
            module_parts[-1] = source.stem
        if not module_parts or not all(part.isidentifier() for part in module_parts):
            continue
        modules.add(".".join(module_parts))
    return sorted(modules)
