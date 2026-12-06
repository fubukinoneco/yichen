"""Bind the fixed chart engines and their notices before collecting sidecar data."""

import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import stat


VENDOR = PurePosixPath("core/beichen_hub/data_chart_toolkit/assets/vendor")
LOCK = Path(__file__).with_name("beichen-data-chart-vendor.lock.json")


def _unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("Duplicate path or field in the fixed chart vendor lock")
    return result


def chart_vendor_pins():
    lock = json.loads(LOCK.read_bytes(), object_pairs_hook=_unique)
    if (not isinstance(lock, dict) or set(lock) != {"schema_version", "files"} or lock["schema_version"] != 1
            or not isinstance(lock["files"], dict) or not lock["files"]):
        raise ValueError("Invalid fixed chart vendor lock")
    result = {}
    for name, digest in lock["files"].items():
        parts = PurePosixPath(name).parts
        if (len(parts) < 2 or parts[0] not in {"archify", "charts", "mece-decompose"}
                or "/".join(parts) != name or name.casefold() in result
                or any(not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*", part) or part.endswith(".") for part in parts)
                or not isinstance(digest, str) or not re.fullmatch(r"[a-f0-9]{64}", digest)):
            raise ValueError("Invalid fixed chart vendor lock entry")
        result[name.casefold()] = (VENDOR.joinpath(*parts), digest)
    return dict(result.values())


def collect_chart_vendor(project_root):
    files = []
    for relative, expected in chart_vendor_pins().items():
        source = project_root.joinpath(*relative.parts)
        for parent in reversed(relative.parents[:-1]):
            info = project_root.joinpath(*parent.parts).lstat()
            if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
                raise ValueError(f"Fixed chart vendor parent must be an ordinary directory: {parent}")
        info = source.lstat()
        if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or getattr(info, "st_file_attributes", 0) & 0x400
                or not 0 < info.st_size <= 8 * 1024 * 1024):
            raise ValueError(f"Fixed chart vendor input must be an ordinary nonempty file: {relative}")
        with source.open("rb") as stream:
            content = stream.read(info.st_size + 1)
            if len(content) != info.st_size or hashlib.sha256(content).hexdigest() != expected:
                raise ValueError(f"Fixed chart vendor digest mismatch: {relative}")
        files.append((str(source), relative.parent.as_posix()))
    return files
