from __future__ import annotations

import hashlib
import io
import mimetypes
import os
import stat
import tempfile
import threading
import zipfile
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path, PurePosixPath, PureWindowsPath
from typing import Any

from ...contracts import (
    AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, ControlMode,
)
from ...errors import (
    HUB_ENGINEERING_BINARY_FILE_DENIED,
    HUB_ENGINEERING_FILE_EXISTS,
    HUB_ENGINEERING_HASH_MISMATCH,
    HUB_ENGINEERING_PATH_NOT_FOUND,
    HUB_ENGINEERING_PATH_INVALID,
    HUB_ENGINEERING_PATH_TYPE_INVALID,
    HUB_ENGINEERING_READ_LIMIT_EXCEEDED,
    HUB_ENGINEERING_REPLACEMENT_MISMATCH,
    HUB_ENGINEERING_WRITE_LIMIT_EXCEEDED,
    HubRuntimeError,
)
from .config import EngineeringConfig
from .scope import EngineeringScopeResolver, ResolvedEngineeringPath


_WRITE_LOCKS_GUARD = threading.Lock()
_WRITE_LOCKS: dict[str, tuple[Any, int]] = {}


@contextmanager
def _file_write_lock(path: Path) -> Iterator[None]:
    # Shared by every service instance in this process, not external editors.
    key = os.path.normcase(str(path))
    with _WRITE_LOCKS_GUARD:
        lock, users = _WRITE_LOCKS.get(key, (threading.Lock(), 0))
        _WRITE_LOCKS[key] = (lock, users + 1)
    try:
        with lock:
            yield
    finally:
        with _WRITE_LOCKS_GUARD:
            _, users = _WRITE_LOCKS[key]
            if users == 1:
                del _WRITE_LOCKS[key]
            else:
                _WRITE_LOCKS[key] = (lock, users - 1)


class EngineeringFileService:
    def __init__(
        self,
        resolver: EngineeringScopeResolver,
        config: EngineeringConfig,
        *,
        artifact_root: str | Path | None = None,
    ) -> None:
        self.resolver = resolver
        self.config = config
        self.artifact_root = Path(artifact_root or resolver.workspace_root / "artifacts")

    _MAX_FILE_BYTES = 64 * 1024 * 1024
    _MAX_ZIP_BYTES = 256 * 1024 * 1024
    _MAX_ZIP_ENTRIES = 4096

    def list_zip(self, *, path: str, offset: int, limit: int, control_mode: ControlMode) -> dict[str, Any]:
        target = self._bounded_file(path, control_mode)
        with self._open_zip(target.path) as archive:
            entries = self._zip_entries(archive)
            selected = entries[offset:offset + min(limit, self.config.max_directory_entries)]
            next_offset = offset + len(selected)
            return {
                "path": str(target.path),
                "entries": [{"name": item.filename, "size_bytes": item.file_size,
                             "directory": item.is_dir()} for item in selected],
                "next_offset": next_offset if next_offset < len(entries) else None,
                "entry_count": len(entries),
            }

    def read_zip_text(self, *, path: str, member: str, start_line: int, max_lines: int, control_mode: ControlMode) -> dict[str, Any]:
        target = self._bounded_file(path, control_mode)
        with self._open_zip(target.path) as archive:
            entries = self._zip_entries(archive)
            item = next((item for item in entries if item.filename == member), None)
            if item is None or item.is_dir():
                raise self._not_found("The requested ZIP member is not a file.")
            selected: list[str] = []
            size = 0
            next_line = None
            try:
                with archive.open(item) as raw, io.TextIOWrapper(raw, encoding="utf-8-sig", newline="") as handle:
                    for number, line in enumerate(handle, 1):
                        if number < start_line:
                            continue
                        if "\x00" in line:
                            raise UnicodeError("binary ZIP member")
                        line_size = len(line.encode("utf-8"))
                        if line_size > self.config.max_read_bytes:
                            raise HubRuntimeError(HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "A ZIP text line exceeded the read limit.")
                        if len(selected) >= max_lines or size + line_size > self.config.max_read_bytes:
                            next_line = number
                            break
                        selected.append(line)
                        size += line_size
            except UnicodeError as exc:
                raise HubRuntimeError(HUB_ENGINEERING_BINARY_FILE_DENIED, "The ZIP member is not valid UTF-8 text.") from exc
            return {"path": str(target.path), "member": member, "content": "".join(selected),
                    "start_line": start_line, "next_start_line": next_line,
                    "limit_reached": next_line is not None, "size_bytes": item.file_size}

    def extract_zip(self, *, path: str, destination: str, control_mode: ControlMode) -> dict[str, Any]:
        source = self._bounded_file(path, control_mode)
        target = self.resolver.resolve(destination, control_mode, for_write=True)
        if target.path.exists():
            raise HubRuntimeError(HUB_ENGINEERING_FILE_EXISTS, "ZIP extraction requires a new destination directory.")
        if not target.path.parent.is_dir():
            raise self._not_found("The extraction parent directory does not exist.")
        with self._open_zip(source.path) as archive:
            entries = self._zip_entries(archive)
            # Validate every member before any extraction; never use extractall.
            for item in entries:
                self.resolver.resolve(str(target.path / self._zip_member_path(item)), control_mode, for_write=True)
            with tempfile.TemporaryDirectory(prefix=".beichen-unzip-", dir=target.path.parent) as staging:
                for item in entries:
                    output = Path(staging) / self._zip_member_path(item)
                    if item.is_dir():
                        output.mkdir(parents=True, exist_ok=True)
                        continue
                    output.parent.mkdir(parents=True, exist_ok=True)
                    with archive.open(item) as raw, output.open("xb") as handle:
                        remaining = item.file_size
                        while chunk := raw.read(min(65536, remaining + 1)):
                            remaining -= len(chunk)
                            if remaining < 0:
                                raise HubRuntimeError(HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "ZIP member exceeded its declared size.")
                            handle.write(chunk)
                self.resolver.revalidate(target, for_write=True)
                if target.path.exists():
                    raise HubRuntimeError(HUB_ENGINEERING_FILE_EXISTS, "The extraction destination already exists.")
                os.rename(staging, target.path)
        return {"path": str(target.path), "entry_count": len(entries), "status": "completed"}

    def deliver_file(self, *, path: str, media_type: str, control_mode: ControlMode, filename: str | None = None) -> dict[str, Any]:
        target = self._bounded_file(path, control_mode)
        if filename is not None and (
            not filename or len(filename) > 255 or Path(filename.replace("\\", "/")).name != filename
            or PureWindowsPath(filename).drive or any(ord(character) < 32 for character in filename)
        ):
            raise HubRuntimeError(HUB_ENGINEERING_PATH_INVALID, "The delivery filename must be a plain filename.")
        artifact = self.resolver.resolve(str(self.artifact_root), control_mode, for_write=True).path
        artifact.mkdir(parents=True, exist_ok=True)
        self.resolver.resolve(str(artifact), control_mode, for_write=True)
        attachment = AttachmentReference(
            media_type=AttachmentMediaType(media_type), filename=filename or target.path.name,
            mime_type=mimetypes.guess_type(target.path.name)[0] or "application/octet-stream",
            size_bytes=target.path.stat().st_size,
            locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(target.path), temporary=True)],
        )
        if target.path != artifact and artifact not in target.path.parents:
            output = artifact / f"{attachment.attachment_id}{target.path.suffix}"
            try:
                with target.path.open("rb") as source, output.open("xb") as destination:
                    remaining = self._MAX_FILE_BYTES
                    while chunk := source.read(min(65536, remaining + 1)):
                        remaining -= len(chunk)
                        if remaining < 0:
                            raise HubRuntimeError(HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "The file exceeded the delivery limit.")
                        destination.write(chunk)
            except BaseException:
                output.unlink(missing_ok=True)
                raise
            attachment = attachment.model_copy(update={
                "locators": [attachment.locators[0].model_copy(update={"value": str(output)})],
                "size_bytes": output.stat().st_size,
            })
        return {"status": "queued_for_delivery", "filename": attachment.filename,
                "size_bytes": attachment.size_bytes,
                "_response_attachments": [attachment.model_dump(mode="json")]}

    def _bounded_file(self, path: str, control_mode: ControlMode) -> ResolvedEngineeringPath:
        target = self.resolver.resolve(path, control_mode)
        if not target.path.is_file():
            raise self._not_found()
        if target.path.stat().st_size > self._MAX_FILE_BYTES:
            raise HubRuntimeError(HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "The file exceeds 64 MiB.")
        return target

    @staticmethod
    def _open_zip(path: Path) -> zipfile.ZipFile:
        try:
            return zipfile.ZipFile(path)
        except (zipfile.BadZipFile, OSError) as exc:
            raise HubRuntimeError(HUB_ENGINEERING_PATH_TYPE_INVALID, "The file is not a readable ZIP archive.") from exc

    @classmethod
    def _zip_entries(cls, archive: zipfile.ZipFile) -> list[zipfile.ZipInfo]:
        entries = archive.infolist()
        if len(entries) > cls._MAX_ZIP_ENTRIES or sum(item.file_size for item in entries) > cls._MAX_ZIP_BYTES:
            raise HubRuntimeError(HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "ZIP archive exceeds the entry or expanded-size limit.")
        names: set[str] = set()
        for item in entries:
            name = cls._zip_member_path(item).as_posix().casefold()
            if name in names or item.flag_bits & 1 or stat.S_ISLNK(item.external_attr >> 16):
                raise HubRuntimeError(HUB_ENGINEERING_PATH_INVALID, "ZIP contains duplicate, encrypted, or linked members.")
            names.add(name)
            if item.file_size > cls._MAX_FILE_BYTES or item.file_size > max(1, item.compress_size) * 1000:
                raise HubRuntimeError(HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "ZIP member exceeds the expansion limit.")
        return entries

    @staticmethod
    def _zip_member_path(item: zipfile.ZipInfo) -> PurePosixPath:
        name = item.orig_filename.replace("\\", "/")
        path = PurePosixPath(name)
        reserved = getattr(os.path, "isreserved", lambda value: PureWindowsPath(value).is_reserved())
        if (not path.parts or "\x00" in name or ":" in name or path.is_absolute()
                or PureWindowsPath(name).drive or ".." in path.parts
                or any(part.endswith((".", " ")) or reserved(part) for part in path.parts)):
            raise HubRuntimeError(HUB_ENGINEERING_PATH_INVALID, "ZIP member has an unsafe path.")
        return path

    def list_directory(
        self,
        *,
        path: str,
        offset: int,
        limit: int,
        control_mode: ControlMode,
    ) -> dict[str, Any]:
        target = self.resolver.resolve(path, control_mode)
        if not target.path.exists():
            raise self._not_found()
        if not target.path.is_dir():
            raise self._wrong_type("The requested path is not a directory.")
        actual_limit = min(limit, self.config.max_directory_entries)
        entries = sorted(
            target.path.iterdir(),
            key=lambda item: (item.name.casefold(), item.name),
        )
        selected = entries[offset : offset + actual_limit]
        has_more = offset + actual_limit < len(entries)
        return {
            "path": target.relative_path,
            "entries": [
                self._directory_entry(item, target.root)
                for item in selected
            ],
            "offset": offset,
            "next_offset": (
                offset + len(selected) if has_more else None
            ),
            "outcome": "limit_exceeded" if has_more else "complete",
            "limit_reached": has_more,
        }

    def read_text(
        self,
        *,
        path: str,
        start_line: int,
        max_lines: int,
        control_mode: ControlMode,
    ) -> dict[str, Any]:
        target = self.resolver.resolve(path, control_mode)
        if not target.path.exists():
            raise self._not_found()
        if not target.path.is_file():
            raise self._wrong_type("The requested path is not a file.")
        if self._contains_nul(target.path):
            raise HubRuntimeError(
                HUB_ENGINEERING_BINARY_FILE_DENIED,
                "Binary files cannot be read through read_text.",
            )
        digest = self._sha256(target.path)
        selected: list[str] = []
        selected_bytes = 0
        next_start_line: int | None = None
        current_line = 0
        try:
            with target.path.open(
                "r",
                encoding="utf-8-sig",
                newline="",
            ) as handle:
                for line in handle:
                    current_line += 1
                    if current_line < start_line:
                        continue
                    encoded_size = len(line.encode("utf-8"))
                    if encoded_size > self.config.max_read_bytes:
                        raise HubRuntimeError(
                            HUB_ENGINEERING_READ_LIMIT_EXCEEDED,
                            "A single text line exceeded the read limit.",
                        )
                    if (
                        len(selected) >= max_lines
                        or selected_bytes + encoded_size
                        > self.config.max_read_bytes
                    ):
                        next_start_line = current_line
                        break
                    selected.append(line)
                    selected_bytes += encoded_size
        except UnicodeDecodeError as exc:
            raise HubRuntimeError(
                HUB_ENGINEERING_BINARY_FILE_DENIED,
                "The file is not valid UTF-8 text.",
            ) from exc
        return {
            "path": target.relative_path,
            "content": "".join(selected),
            "start_line": start_line,
            "end_line": (
                start_line + len(selected) - 1 if selected else None
            ),
            "next_start_line": next_start_line,
            "outcome": (
                "limit_exceeded"
                if next_start_line is not None
                else "complete"
            ),
            "limit_reached": next_start_line is not None,
            "size_bytes": target.path.stat().st_size,
            "sha256": digest,
        }

    def write_text(
        self,
        *,
        path: str,
        content: str,
        expected_sha256: str | None,
        create_parents: bool,
        control_mode: ControlMode,
    ) -> dict[str, Any]:
        encoded = content.encode("utf-8")
        self._check_write_size(encoded)
        target = self.resolver.resolve(
            path,
            control_mode,
            for_write=True,
        )
        if target.path.exists():
            if not target.path.is_file():
                raise self._wrong_type("The write target is not a file.")
            if expected_sha256 is None:
                raise HubRuntimeError(
                    HUB_ENGINEERING_FILE_EXISTS,
                    "Overwriting an existing file requires expected_sha256.",
                )
            self._check_hash(target.path, expected_sha256)
            created = False
        else:
            if expected_sha256 is not None:
                raise HubRuntimeError(
                    HUB_ENGINEERING_HASH_MISMATCH,
                    "The target does not exist for the supplied hash.",
                )
            created = True
        if not target.path.parent.exists():
            if not create_parents:
                raise self._not_found(
                    "The target parent directory does not exist."
                )
            target.path.parent.mkdir(parents=True, exist_ok=True)
        self.resolver.revalidate(target, for_write=True)
        self._atomic_write(
            target,
            encoded,
            expected_sha256=expected_sha256,
            expect_absent=created,
        )
        validated = self.resolver.revalidate(target, for_write=True)
        return {
            "path": validated.relative_path,
            "created": created,
            "size_bytes": len(encoded),
            "sha256": hashlib.sha256(encoded).hexdigest(),
        }

    def read_text_snapshot(
        self,
        *,
        path: str,
        control_mode: ControlMode,
    ) -> dict[str, Any]:
        target = self.resolver.resolve(path, control_mode)
        if not target.path.exists():
            raise self._not_found()
        if not target.path.is_file():
            raise self._wrong_type("The requested path is not a file.")
        raw = self._read_file_bytes(target.path, self.config.max_read_bytes)
        return {
            "path": target.relative_path,
            "content": self._decode_text_bytes(raw),
            "size_bytes": len(raw),
            "sha256": hashlib.sha256(raw).hexdigest(),
        }

    def append_text(
        self,
        *,
        path: str,
        content: str,
        expected_sha256: str,
        control_mode: ControlMode,
    ) -> dict[str, Any]:
        addition = content.encode("utf-8")
        self._check_write_size(addition, max_bytes=self.config.max_read_bytes)
        target = self.resolver.resolve(path, control_mode, for_write=True)
        if not target.path.exists():
            raise self._not_found()
        if not target.path.is_file():
            raise self._wrong_type("The append target is not a file.")
        original = self._read_file_bytes(target.path, self.config.max_read_bytes)
        self._check_content_hash(original, expected_sha256)
        encoded = original + addition
        self._check_write_size(encoded, max_bytes=self.config.max_read_bytes)
        self._decode_text_bytes(encoded)
        self._atomic_write(
            target, encoded, expected_sha256=expected_sha256, expect_absent=False,
            max_bytes=self.config.max_read_bytes,
        )
        validated = self.resolver.revalidate(target, for_write=True)
        return {
            "path": validated.relative_path,
            "size_bytes": len(encoded),
            "sha256": hashlib.sha256(encoded).hexdigest(),
        }

    def write_text_current(
        self,
        *,
        path: str,
        content: str,
        create_parents: bool,
        control_mode: ControlMode,
    ) -> dict[str, Any]:
        target = self.resolver.resolve(path, control_mode, for_write=True)
        expected_sha256: str | None = None
        if target.path.exists():
            if not target.path.is_file():
                raise self._wrong_type("The write target is not a file.")
            expected_sha256 = self._sha256(target.path)
        return self.write_text(
            path=path,
            content=content,
            expected_sha256=expected_sha256,
            create_parents=create_parents,
            control_mode=control_mode,
        )

    def replace_text(
        self,
        *,
        path: str,
        expected_sha256: str,
        replacements: list[dict[str, Any]],
        control_mode: ControlMode,
        max_bytes: int | None = None,
    ) -> dict[str, Any]:
        target = self.resolver.resolve(
            path,
            control_mode,
            for_write=True,
        )
        if not target.path.exists():
            raise self._not_found()
        if not target.path.is_file():
            raise self._wrong_type("The replace target is not a file.")
        if max_bytes is None:
            self._check_hash(target.path, expected_sha256)
        try:
            original_bytes = self._read_file_bytes(target.path, max_bytes)
            self._check_content_hash(original_bytes, expected_sha256)
            has_bom = original_bytes.startswith(b"\xef\xbb\xbf")
            original = (
                self._decode_text_bytes(original_bytes)
                if max_bytes is not None
                else original_bytes.decode("utf-8-sig")
            )
        except UnicodeDecodeError as exc:
            raise HubRuntimeError(
                HUB_ENGINEERING_BINARY_FILE_DENIED,
                "The file is not valid UTF-8 text.",
            ) from exc
        updated = original
        applied: list[dict[str, Any]] = []
        for index, replacement in enumerate(replacements):
            old = str(replacement["old"])
            new = str(replacement["new"])
            expected_count = int(replacement["expected_count"])
            actual_count = updated.count(old)
            if actual_count != expected_count:
                raise HubRuntimeError(
                    HUB_ENGINEERING_REPLACEMENT_MISMATCH,
                    "A replacement did not match its expected count.",
                    details={
                        "replacement_index": index,
                        "expected_count": expected_count,
                        "actual_count": actual_count,
                    },
                )
            if max_bytes is not None:
                projected_size = len(updated.encode("utf-8")) + actual_count * (
                    len(new.encode("utf-8")) - len(old.encode("utf-8"))
                ) + (3 if has_bom else 0)
                if projected_size > min(max_bytes, self.config.max_write_bytes):
                    raise HubRuntimeError(
                        HUB_ENGINEERING_WRITE_LIMIT_EXCEEDED,
                        "The text replacement would exceed the configured size limit.",
                    )
            updated = updated.replace(old, new)
            applied.append(
                {
                    "replacement_index": index,
                    "count": actual_count,
                }
            )
        encoded = updated.encode("utf-8")
        if has_bom:
            encoded = b"\xef\xbb\xbf" + encoded
        self._check_write_size(encoded, max_bytes=max_bytes)
        if max_bytes is not None:
            self._decode_text_bytes(encoded)
        self.resolver.revalidate(target, for_write=True)
        if max_bytes is None:
            self._check_hash(target.path, expected_sha256)
        self._atomic_write(
            target,
            encoded,
            expected_sha256=expected_sha256,
            expect_absent=False,
            max_bytes=max_bytes,
        )
        validated = self.resolver.revalidate(target, for_write=True)
        return {
            "path": validated.relative_path,
            "replacements": applied,
            "size_bytes": len(encoded),
            "sha256": hashlib.sha256(encoded).hexdigest(),
        }

    def replace_text_current(
        self,
        *,
        path: str,
        replacements: list[dict[str, Any]],
        control_mode: ControlMode,
    ) -> dict[str, Any]:
        target = self.resolver.resolve(path, control_mode, for_write=True)
        if not target.path.exists():
            raise self._not_found()
        if not target.path.is_file():
            raise self._wrong_type("The replace target is not a file.")
        return self.replace_text(
            path=path,
            expected_sha256=self._sha256(target.path),
            replacements=replacements,
            control_mode=control_mode,
        )

    def _atomic_write(
        self,
        target: ResolvedEngineeringPath,
        content: bytes,
        *,
        expected_sha256: str | None,
        expect_absent: bool,
        max_bytes: int | None = None,
    ) -> None:
        temporary: Path | None = None
        original_mode: int | None = None
        if target.path.exists():
            original_mode = stat.S_IMODE(target.path.stat().st_mode)
        try:
            with tempfile.NamedTemporaryFile(
                "wb",
                dir=target.path.parent,
                prefix=f".{target.path.name}.",
                suffix=".tmp",
                delete=False,
            ) as handle:
                temporary = Path(handle.name)
                handle.write(content)
                handle.flush()
                os.fsync(handle.fileno())
            if original_mode is not None:
                os.chmod(temporary, original_mode)
            self.resolver.resolve(
                str(temporary),
                target.control_mode,
                for_write=True,
            )
            with _file_write_lock(target.path):
                self.resolver.revalidate(target, for_write=True)
                if expect_absent:
                    if target.path.exists():
                        raise HubRuntimeError(
                            HUB_ENGINEERING_FILE_EXISTS,
                            "The target appeared before the atomic write.",
                        )
                elif expected_sha256 is not None:
                    self._check_hash(target.path, expected_sha256, max_bytes=max_bytes)
                os.replace(temporary, target.path)
        finally:
            if temporary is not None:
                temporary.unlink(missing_ok=True)

    def _check_write_size(self, encoded: bytes, *, max_bytes: int | None = None) -> None:
        limit = self.config.max_write_bytes
        if max_bytes is not None:
            limit = min(limit, max_bytes)
        if len(encoded) > limit:
            raise HubRuntimeError(
                HUB_ENGINEERING_WRITE_LIMIT_EXCEEDED,
                "The text write exceeded the configured size limit.",
            )

    @staticmethod
    def _read_file_bytes(path: Path, max_bytes: int | None) -> bytes:
        with path.open("rb") as handle:
            raw = handle.read() if max_bytes is None else handle.read(max_bytes + 1)
        if max_bytes is not None and len(raw) > max_bytes:
            raise HubRuntimeError(
                HUB_ENGINEERING_READ_LIMIT_EXCEEDED,
                "The document exceeded the complete-text read limit.",
            )
        return raw

    @staticmethod
    def _decode_text_bytes(raw: bytes) -> str:
        try:
            if b"\x00" in raw:
                raise UnicodeError("binary text")
            return raw.decode("utf-8-sig")
        except UnicodeError as exc:
            raise HubRuntimeError(
                HUB_ENGINEERING_BINARY_FILE_DENIED,
                "The document is not valid UTF-8 text.",
            ) from exc

    @staticmethod
    def _check_content_hash(raw: bytes, expected_sha256: str) -> None:
        if hashlib.sha256(raw).hexdigest() != expected_sha256.casefold():
            raise HubRuntimeError(
                HUB_ENGINEERING_HASH_MISMATCH,
                "The file changed since it was read; read it again before retrying.",
            )

    @staticmethod
    def _check_hash(path: Path, expected_sha256: str, *, max_bytes: int | None = None) -> None:
        if not path.exists() or not path.is_file():
            raise HubRuntimeError(
                HUB_ENGINEERING_HASH_MISMATCH,
                "The file disappeared or changed type since it was read.",
            )
        actual = (
            EngineeringFileService._sha256(path)
            if max_bytes is None
            else hashlib.sha256(EngineeringFileService._read_file_bytes(path, max_bytes)).hexdigest()
        )
        if actual != expected_sha256.casefold():
            raise HubRuntimeError(
                HUB_ENGINEERING_HASH_MISMATCH,
                "The file changed since it was read.",
                details={"actual_sha256": actual},
            )

    @staticmethod
    def _sha256(path: Path) -> str:
        digest = hashlib.sha256()
        with path.open("rb") as handle:
            for chunk in iter(lambda: handle.read(64 * 1024), b""):
                digest.update(chunk)
        return digest.hexdigest()

    @staticmethod
    def _contains_nul(path: Path) -> bool:
        with path.open("rb") as handle:
            return b"\x00" in handle.read(8192)

    @staticmethod
    def _directory_entry(path: Path, root: Path) -> dict[str, Any]:
        reparse = EngineeringScopeResolver._is_reparse_point(path)
        if reparse:
            kind = "reparse_point"
        elif path.is_dir():
            kind = "directory"
        elif path.is_file():
            kind = "file"
        else:
            kind = "other"
        return {
            "name": path.name,
            "path": path.relative_to(root).as_posix(),
            "kind": kind,
            "size_bytes": (
                path.stat().st_size if kind == "file" else None
            ),
        }

    @staticmethod
    def _not_found(
        message: str = "The requested engineering path does not exist.",
    ) -> HubRuntimeError:
        return HubRuntimeError(HUB_ENGINEERING_PATH_NOT_FOUND, message)

    @staticmethod
    def _wrong_type(message: str) -> HubRuntimeError:
        return HubRuntimeError(HUB_ENGINEERING_PATH_TYPE_INVALID, message)
