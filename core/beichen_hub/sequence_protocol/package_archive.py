"""Bounded, passive archive bytes. No extraction to executable owner paths."""
from __future__ import annotations

import hashlib
import io
import os
import stat
import unicodedata
import zipfile
import zlib
from pathlib import Path, PurePosixPath

from core.shared.agent_skill_material import reject_secret_material
from ..capabilities.engineering.filesystem import EngineeringFileService


MAX_FILE_BYTES = EngineeringFileService._MAX_FILE_BYTES
MAX_PACKAGE_BYTES = EngineeringFileService._MAX_ZIP_BYTES
MAX_PACKAGE_FILES = EngineeringFileService._MAX_ZIP_ENTRIES
MANIFEST_NAME = "portable_manifest.json"


def material_path(value: str) -> str:
    if (not isinstance(value, str) or not value or len(value) > 512
            or "\\" in value or value != PurePosixPath(value).as_posix()
            or any(ord(character) < 32 for character in value)):
        raise ValueError("Package members require normalized relative paths")
    path = EngineeringFileService._zip_member_path(zipfile.ZipInfo(value))
    if any(part in {".", ".."} for part in value.split("/")):
        raise ValueError("Package member traversal is forbidden")
    return path.as_posix()


def validate_member_set(paths: list[str]) -> None:
    if len(paths) > MAX_PACKAGE_FILES:
        raise ValueError("Package entry budget exceeded")
    seen: set[str] = set()
    for value in sorted(paths):
        name = unicodedata.normalize("NFC", material_path(value)).casefold()
        if name in seen:
            raise ValueError("Package contains duplicate or case-conflicting members")
        seen.add(name)
    for name in seen:
        parts = name.split("/")
        if any("/".join(parts[:index]) in seen for index in range(1, len(parts))):
            raise ValueError("Package file/directory prefix conflict")


def read_archive(data: bytes, *, max_expanded_bytes: int = MAX_PACKAGE_BYTES) -> dict[str, bytes]:
    if len(data) > MAX_PACKAGE_BYTES or not 0 <= max_expanded_bytes <= MAX_PACKAGE_BYTES:
        raise ValueError("Package archive byte budget exceeded")
    try:
        return _archive_members(data, max_expanded_bytes)
    except (zipfile.BadZipFile, zipfile.LargeZipFile, RuntimeError, NotImplementedError, zlib.error) as exc:
        raise ValueError("Package input is not a readable, supported ZIP archive") from exc


def _archive_members(data: bytes, max_expanded_bytes: int) -> dict[str, bytes]:
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        entries = EngineeringFileService._zip_entries(archive)
        if sum(item.file_size for item in entries) > max_expanded_bytes:
            raise ValueError("Expanded package archive byte budget exceeded")
        files = [item for item in entries if not item.is_dir()]
        validate_member_set([item.orig_filename for item in files])
        file_names = {item.filename.casefold() for item in files}
        for item in entries:
            mode = item.external_attr >> 16
            if stat.S_IFMT(mode) not in {0, stat.S_IFREG, stat.S_IFDIR}:
                raise ValueError("Package special-file members are forbidden")
            if item.is_dir() and item.filename.rstrip("/").casefold() in file_names:
                raise ValueError("Package directory conflicts with a file")
        result = {}
        for item in files:
            path = material_path(item.orig_filename)
            reject_secret_material(path)
            with archive.open(item) as handle:
                content = handle.read(item.file_size + 1)
            if len(content) != item.file_size:
                raise ValueError("Package member length mismatch")
            result[path] = content
        return result


def read_owned_file(path: Path, *, max_bytes: int = MAX_FILE_BYTES) -> bytes:
    # An exact current attachment/declared owner file grants this file only,
    # not its parent tree. Recheck the full chain and opened file identity.
    absolute = path.absolute()
    for part in [*reversed(absolute.parents), absolute]:
        info = part.lstat()
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
            raise ValueError("Linked/reparse package material is forbidden")
    before = absolute.stat()
    if not 0 < max_bytes <= MAX_PACKAGE_BYTES:
        raise ValueError("Invalid owned material byte budget")
    if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or before.st_size > max_bytes:
        raise ValueError("Package material is not a bounded, individually owned file")
    flags = os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0)
    with os.fdopen(os.open(absolute, flags), "rb") as handle:
        opened = os.fstat(handle.fileno())
        # Size was bounded above. Request one extra byte to detect growth without
        # reserving the entire per-file budget for every small Skill material.
        data = handle.read(before.st_size + 1)
        after = os.fstat(handle.fileno())
    fingerprint = lambda info: (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns)
    if (fingerprint(before) != fingerprint(opened) or fingerprint(opened) != fingerprint(after)
            or fingerprint(after) != fingerprint(absolute.stat()) or len(data) != after.st_size):
        raise ValueError("Package material changed during read")
    return data


def hash_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def archive_bytes(files: dict[str, bytes]) -> bytes:
    validate_member_set(list(files))
    if sum(len(value) for value in files.values()) > MAX_PACKAGE_BYTES:
        raise ValueError("Expanded package byte budget exceeded")
    output = io.BytesIO()
    # Stored members remain admissible under the original expansion-ratio
    # guard even for highly compressible owned material.
    with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_STORED) as archive:
        for name, content in sorted(files.items()):
            if len(content) > MAX_FILE_BYTES:
                raise ValueError("Package file byte budget exceeded")
            item = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            item.compress_type = zipfile.ZIP_STORED
            item.external_attr = (stat.S_IFREG | 0o600) << 16
            archive.writestr(item, content)
    data = output.getvalue()
    if len(data) > MAX_PACKAGE_BYTES:
        raise ValueError("Package archive byte budget exceeded")
    return data
