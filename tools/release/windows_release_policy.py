"""Durable Windows delivery rules; a later version must not fall back to legacy layout."""
from __future__ import annotations

import re


_CORE = r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
_IDENTIFIERS = r"[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*"
_VERSION = re.compile(rf"{_CORE}(?:-{_IDENTIFIERS})?(?:\+{_IDENTIFIERS})?")
_STABLE = re.compile(_CORE)
_FIRST_WIN11_RELEASE = (0, 2, 1)
_FIRST_BUNDLED_POWERSHELL_RELEASE = (0, 2, 2)


def _core(version: object, pattern: re.Pattern[str]) -> tuple[int, int, int] | None:
    match = pattern.fullmatch(version) if isinstance(version, str) else None
    if match is None or any(len(part) > 10 for part in match.groups()):
        return None
    major, minor, patch = (int(part) for part in match.groups())
    if max(major, minor, patch) > 2**31 - 1:  # System.Version used by the Windows builders.
        return None
    return major, minor, patch


def requires_windows_11_x64(version: object) -> bool:
    # Include development builds and never turn off the check for unknown input.
    core = _core(version, _VERSION)
    return core is None or core >= _FIRST_WIN11_RELEASE


def uses_bundled_windows_delivery(version: object) -> bool:
    # Published machine and offline assets still require a stable release version.
    core = _core(version, _STABLE)
    return core is not None and core >= _FIRST_WIN11_RELEASE


def requires_bundled_powershell(version: object) -> bool:
    core = _core(version, _VERSION)
    return core is not None and core >= _FIRST_BUNDLED_POWERSHELL_RELEASE
