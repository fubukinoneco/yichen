from __future__ import annotations

import json
import hashlib
import os
import secrets
import stat
from pathlib import Path

from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes


def ordinary(path: Path) -> os.stat_result:
    info = path.lstat()
    if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
        raise ValueError("unexpected link or reparse point in owner storage")
    return info


def atomic_bytes(path: Path, data: bytes) -> int:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f".{path.name}.{secrets.token_hex(8)}.tmp")
    try:
        with temporary.open("xb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)
    return len(data)


def atomic_json(path: Path, value) -> int:
    return atomic_bytes(path, canonical_json_bytes(value))


def load_json(path: Path, default=None):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return default


def read_verified_json(directory: Path, filename: str, sha256: str, *, maximum: int):
    if not stat.S_ISDIR(ordinary(directory).st_mode):
        raise ValueError("invalid owner readback directory")
    path = directory / filename
    info = ordinary(path)
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not 0 < info.st_size <= maximum:
        raise ValueError("invalid owner readback")
    with path.open("rb") as handle:
        data = handle.read(info.st_size + 1)
        after = os.fstat(handle.fileno())
    if (len(data) != info.st_size or
            (after.st_dev, after.st_ino, after.st_mtime_ns, after.st_size, after.st_nlink) !=
            (info.st_dev, info.st_ino, info.st_mtime_ns, info.st_size, info.st_nlink)
            or hashlib.sha256(data).hexdigest() != sha256):
        raise ValueError("owner readback content does not match receipt")
    return json.loads(data)
