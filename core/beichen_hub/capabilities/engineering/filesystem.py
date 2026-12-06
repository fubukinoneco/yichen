from __future__ import annotations

import hashlib
import io
import json
import mimetypes
import os
import stat
import struct
import tempfile
import threading
import zipfile
import zlib
from bisect import bisect_left
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path, PurePosixPath, PureWindowsPath
from time import monotonic
from typing import Any

from ...archive_diagnostics import MAX_ZIP_ENTRIES, safe_zip_error_details
from ...contracts import (
    AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, ControlMode,
)
from ...errors import (
    HUB_CAPABILITY_EXECUTION_CANCELLED,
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
_ZIP_MEMBER_DISPLAY_CHARACTERS = 4096
_ZIP_COMPRESSORS = {
    zipfile.ZIP_STORED: None,
    **{
        getattr(zipfile, constant): backend
        for constant, backend in (
            ("ZIP_DEFLATED", "zlib"),
            ("ZIP_BZIP2", "bz2"),
            ("ZIP_LZMA", "lzma"),
            ("ZIP_ZSTANDARD", "zstd"),
        )
        if hasattr(zipfile, constant)
    },
}
_ZIP_DECOMPRESSION_ERRORS = (
    zlib.error,
    *(
        (zipfile.lzma.LZMAError,)
        if getattr(zipfile, "lzma", None) is not None
        else ()
    ),
    *(
        (zipfile.zstd.ZstdError,)
        if getattr(zipfile, "zstd", None) is not None
        else ()
    ),
)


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
    _MAX_ZIP_ENTRIES = MAX_ZIP_ENTRIES
    _DIRECTORY_PAGE_SECONDS = 8.0
    _DIRECTORY_PAGE_BYTES = 128 * 1024

    def list_zip(self, *, path: str, offset: int, limit: int, control_mode: ControlMode) -> dict[str, Any]:
        target = self._bounded_zip_file(path, control_mode)
        with self._open_zip(target.path) as archive:
            entries = self._zip_entries(archive)
            selected = entries[offset:offset + min(limit, self.config.max_directory_entries)]
            next_offset = offset + len(selected)
            return {
                "path": str(target.path),
                "entries": [
                    {
                        "member_index": index,
                        **self._zip_member_display(item.filename),
                        "size_bytes": item.file_size,
                        "directory": item.is_dir(),
                    }
                    for index, item in enumerate(selected, start=offset + 1)
                ],
                "next_offset": next_offset if next_offset < len(entries) else None,
                "entry_count": len(entries),
                "verification_level": "metadata_only",
            }

    def read_zip_text(
        self, *, path: str, member: str,
        start_line: int, max_lines: int, control_mode: ControlMode,
    ) -> dict[str, Any]:
        target = self._bounded_zip_file(path, control_mode)
        with self._open_zip(target.path) as archive:
            entries = self._zip_entries(archive)
            selected_entry = next(
                ((index, item) for index, item in enumerate(entries, start=1) if item.filename == member),
                None,
            )
            if selected_entry is None or selected_entry[1].is_dir():
                raise self._zip_error(
                    HUB_ENGINEERING_PATH_NOT_FOUND, "member", "member_not_found",
                    "The requested member is not a ZIP file entry. Select an exact, untruncated name from list_zip.",
                    selected_entry[0] if selected_entry is not None else None,
                )
            selected_index, item = selected_entry
            selected: list[str] = []
            size = 0
            next_line = None
            with self._open_zip_member(archive, item, selected_index) as raw:
                with io.TextIOWrapper(raw, encoding="utf-8-sig", newline="") as handle:
                    for number, line in enumerate(handle, 1):
                        if "\x00" in line:
                            raise self._zip_error(
                                HUB_ENGINEERING_BINARY_FILE_DENIED, "member", "text_encoding_invalid",
                                "The ZIP member is not UTF-8 text (contains NUL bytes).", selected_index,
                            )
                        if number < start_line:
                            continue
                        line_size = len(line.encode("utf-8"))
                        if line_size > self.config.max_read_bytes:
                            raise self._zip_error(
                                HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "member", "text_line_limit",
                                "A ZIP text line exceeded the configured read limit.", selected_index,
                            )
                        if len(selected) >= max_lines or size + line_size > self.config.max_read_bytes:
                            next_line = number
                            break
                        selected.append(line)
                        size += line_size
                    if next_line is None:
                        self._verify_zip_member_size(raw.tell(), item, selected_index)
            return {"path": str(target.path), "member": self._zip_member_display(item.filename)["name"],
                    "member_index": selected_index, "content": "".join(selected),
                    "start_line": start_line, "next_start_line": next_line,
                    "limit_reached": next_line is not None, "size_bytes": item.file_size}

    def extract_zip(self, *, path: str, destination: str, control_mode: ControlMode) -> dict[str, Any]:
        source = self._bounded_zip_file(path, control_mode)
        target = self.resolver.resolve(destination, control_mode, for_write=True)
        if target.path.exists():
            raise HubRuntimeError(HUB_ENGINEERING_FILE_EXISTS, "ZIP extraction requires a new destination directory.")
        if not target.path.parent.is_dir():
            raise self._not_found("The extraction parent directory does not exist.")
        with self._open_zip(source.path) as archive:
            entries = self._zip_entries(archive)
            # Validate every member before any extraction; never use extractall.
            members = [self._zip_member_path(item) for item in entries]
            for member_path in members:
                self.resolver.revalidate_member(target, target.path / member_path, for_write=True)
            with tempfile.TemporaryDirectory(prefix=".beichen-unzip-", dir=target.path.parent) as staging:
                for index, (item, member_path) in enumerate(zip(entries, members, strict=True), start=1):
                    output = Path(staging) / member_path
                    if item.is_dir():
                        output.mkdir(parents=True, exist_ok=True)
                        continue
                    output.parent.mkdir(parents=True, exist_ok=True)
                    with output.open("xb") as handle:
                        with self._open_zip_member(archive, item, index) as raw:
                            remaining = item.file_size
                            while chunk := raw.read(min(65536, remaining + 1)):
                                remaining -= len(chunk)
                                if remaining < 0:
                                    raise self._zip_error(
                                        HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "member", "member_size_mismatch",
                                        "The ZIP member exceeded its declared size.", index,
                                    )
                                handle.write(chunk)
                            self._verify_zip_member_size(item.file_size - remaining, item, index)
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
        artifact_request = self._artifact_scope_request(control_mode)
        artifact = self.resolver.resolve(artifact_request, control_mode, for_write=True).path
        artifact.mkdir(parents=True, exist_ok=True)
        artifact = self.resolver.resolve(artifact_request, control_mode, for_write=True).path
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

    def _artifact_scope_request(self, control_mode: ControlMode) -> str:
        spelling = str(self.artifact_root)
        prefix = "\\\\?\\"
        if os.name != "nt" or not spelling.startswith(prefix):
            return spelling
        local = PureWindowsPath(spelling[len(prefix):])
        if not local.is_absolute() or len(local.drive) != 2 or not local.drive[0].isascii() or not local.drive[0].isalpha():
            return spelling
        # Only the configured local artifact directory can use this translation.
        # Resolve the relative name normally so links and write scopes are still checked.
        root = PureWindowsPath(str(self.resolver.active_root(control_mode)).removeprefix(prefix))
        try:
            return local.relative_to(root).as_posix()
        except ValueError:
            return spelling

    def _bounded_file(self, path: str, control_mode: ControlMode) -> ResolvedEngineeringPath:
        target = self.resolver.resolve(path, control_mode)
        if not target.path.is_file():
            raise self._not_found()
        if target.path.stat().st_size > self._MAX_FILE_BYTES:
            raise HubRuntimeError(HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "The file exceeds 64 MiB.")
        return target

    def _bounded_zip_file(self, path: str, control_mode: ControlMode) -> ResolvedEngineeringPath:
        target = self.resolver.resolve(path, control_mode)
        if not target.path.is_file():
            raise self._not_found()
        return target

    @classmethod
    @contextmanager
    def _open_zip(cls, path: Path) -> Iterator[zipfile.ZipFile]:
        try:
            handle = path.open("rb")
        except OSError as exc:
            raise cls._zip_error(
                HUB_ENGINEERING_PATH_TYPE_INVALID, "container", "archive_io_error",
                "The ZIP file could not be opened.",
            ) from exc
        with handle:
            try:
                if os.fstat(handle.fileno()).st_size > cls._MAX_FILE_BYTES:
                    raise cls._zip_error(
                        HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "container", "container_size_limit",
                        "The ZIP file exceeds the compressed input size limit.",
                    )
                archive = zipfile.ZipFile(handle)
            except UnicodeDecodeError as exc:
                raise cls._zip_error(
                    HUB_ENGINEERING_PATH_TYPE_INVALID, "container", "filename_encoding_invalid",
                    "The ZIP central directory declares an invalid member filename encoding.",
                ) from exc
            except NotImplementedError as exc:
                raise cls._zip_error(
                    HUB_ENGINEERING_PATH_TYPE_INVALID, "container", "unsupported_zip_version",
                    "The ZIP archive requires an unsupported ZIP version.",
                ) from exc
            except (zipfile.BadZipFile, zipfile.LargeZipFile, EOFError, struct.error) as exc:
                if isinstance(exc.__cause__, UnicodeDecodeError):
                    raise cls._zip_error(
                        HUB_ENGINEERING_PATH_TYPE_INVALID, "container", "filename_encoding_invalid",
                        "The ZIP central directory declares an invalid member filename encoding.",
                    ) from exc
                if cls._has_unsupported_archive_signature(handle):
                    raise cls._zip_error(
                        HUB_ENGINEERING_PATH_TYPE_INVALID, "container", "unsupported_archive_format",
                        "This input has a gzip or ustar signature but is not a readable ZIP. "
                        "This tool does not read TAR or gzip archives.",
                    ) from exc
                raise cls._zip_error(
                    HUB_ENGINEERING_PATH_TYPE_INVALID, "container", "invalid_zip",
                    "The ZIP container or central directory is invalid or truncated.",
                ) from exc
            except OSError as exc:
                raise cls._zip_error(
                    HUB_ENGINEERING_PATH_TYPE_INVALID, "container", "archive_io_error",
                    "The ZIP file could not be read.",
                ) from exc
            with archive:
                yield archive

    @staticmethod
    def _has_unsupported_archive_signature(handle: io.BufferedReader) -> bool:
        # Classify only recognizable signatures, and only after ZIP parsing fails.
        try:
            handle.seek(0)
            header = handle.read(265)
        except OSError:
            return False
        return header.startswith(b"\x1f\x8b\x08") or header[257:263] in {b"ustar\x00", b"ustar "}

    @classmethod
    @contextmanager
    def _open_zip_member(
        cls, archive: zipfile.ZipFile, item: zipfile.ZipInfo, index: int,
    ) -> Iterator[zipfile.ZipExtFile]:
        try:
            raw = archive.open(item)
        except UnicodeDecodeError as exc:
            raise cls._zip_error(
                HUB_ENGINEERING_PATH_TYPE_INVALID, "member", "filename_encoding_invalid",
                "The ZIP member header declares an invalid filename encoding.", index,
            ) from exc
        except NotImplementedError as exc:
            raise cls._zip_error(
                HUB_ENGINEERING_PATH_TYPE_INVALID, "member", "unsupported_member_feature",
                "This ZIP member requires a feature the ZIP reader does not support.", index,
            ) from exc
        except (zipfile.BadZipFile, EOFError, struct.error, ValueError) as exc:
            raise cls._zip_invalid_member(index) from exc
        except OSError as exc:
            raise cls._zip_member_io_error(index) from exc
        try:
            with raw:
                yield raw
        except UnicodeDecodeError as exc:
            raise cls._zip_error(
                HUB_ENGINEERING_BINARY_FILE_DENIED, "member", "text_encoding_invalid",
                "The ZIP member is not valid UTF-8 text.", index,
            ) from exc
        except zipfile.BadZipFile as exc:
            # zipfile uses BadZipFile for both CRC and structural failures.
            # Interpret only its fixed CRC prefix, never expose the member name.
            if str(exc).startswith("Bad CRC-32 for file "):
                raise cls._zip_error(
                    HUB_ENGINEERING_PATH_TYPE_INVALID, "member", "crc_mismatch",
                    "The ZIP member failed its CRC-32 integrity check.", index,
                ) from exc
            raise cls._zip_invalid_member(index) from exc
        except (EOFError, ValueError, struct.error, *_ZIP_DECOMPRESSION_ERRORS) as exc:
            raise cls._zip_invalid_member(index) from exc
        except OSError as exc:
            if exc.errno is None and item.compress_type == zipfile.ZIP_BZIP2:
                raise cls._zip_invalid_member(index) from exc
            raise cls._zip_member_io_error(index) from exc

    @classmethod
    def _zip_entries(cls, archive: zipfile.ZipFile) -> list[zipfile.ZipInfo]:
        entries = archive.infolist()
        if len(entries) > cls._MAX_ZIP_ENTRIES:
            raise cls._zip_error(
                HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "metadata", "entry_count_limit",
                "The ZIP archive exceeds the member count limit.",
            )
        if sum(item.file_size for item in entries) > cls._MAX_ZIP_BYTES:
            raise cls._zip_error(
                HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "metadata", "expanded_size_limit",
                "The ZIP archive exceeds the total expanded size limit.",
            )
        names: dict[str, tuple[int, bool]] = {}
        selectors: set[str] = set()
        header_offsets: set[int] = set()
        for index, item in enumerate(entries, start=1):
            path = cls._zip_member_path(item, index)
            name = path.as_posix().casefold()
            if name in names:
                raise cls._zip_path_error("duplicate_member_path", "The normalized member path duplicates another entry.", index)
            if item.filename in selectors:
                raise cls._zip_path_error("duplicate_member_path", "The ZIP member name cannot uniquely select an entry.", index)
            if item.header_offset in header_offsets:
                raise cls._zip_path_error(
                    "duplicate_member_header", "Multiple ZIP members refer to the same local header.", index,
                )
            if item.flag_bits & 1:
                raise cls._zip_path_error("encrypted_member", "Encrypted ZIP members are not supported.", index)
            if stat.S_ISLNK(item.external_attr >> 16):
                raise cls._zip_path_error("linked_member", "Linked ZIP members are not permitted.", index)
            if item.file_size > cls._MAX_FILE_BYTES:
                raise cls._zip_error(
                    HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "metadata", "member_size_limit",
                    "The ZIP member exceeds the expanded member size limit.", index,
                )
            if item.file_size > max(1, item.compress_size) * 1000:
                raise cls._zip_error(
                    HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "metadata", "compression_ratio_limit",
                    "The ZIP member exceeds the allowed expansion ratio.", index,
                )
            backend = _ZIP_COMPRESSORS.get(item.compress_type)
            if item.compress_type not in _ZIP_COMPRESSORS or (
                backend is not None and getattr(zipfile, backend, None) is None
            ):
                raise cls._zip_error(
                    HUB_ENGINEERING_PATH_TYPE_INVALID, "metadata", "unsupported_compression",
                    "The ZIP member uses an unsupported compression method.", index,
                )
            names[name] = (index, item.is_dir())
            selectors.add(item.filename)
            header_offsets.add(item.header_offset)
        ordered_names = sorted(names)
        for name, (_, directory) in names.items():
            if directory:
                continue
            prefix = name + "/"
            nested = bisect_left(ordered_names, prefix)
            if nested < len(ordered_names) and ordered_names[nested].startswith(prefix):
                raise cls._zip_path_error(
                    "member_path_prefix_conflict", "The member is nested under another file entry.",
                    names[ordered_names[nested]][0],
                )
        return entries

    @classmethod
    def _zip_member_path(cls, item: zipfile.ZipInfo, index: int | None = None) -> PurePosixPath:
        # zipfile can substitute a Unicode extra-field filename for display
        # and lookup. Neither spelling may bypass the shared safety checks.
        path = cls._zip_path(item.orig_filename, index)
        if item.filename != item.orig_filename:
            cls._zip_path(item.filename, index)
        return path

    @classmethod
    def _zip_path(cls, original: str, index: int | None) -> PurePosixPath:
        name = original.replace("\\", "/")
        path = PurePosixPath(name)
        if "\x00" in name:
            raise cls._zip_path_error("member_path_nul", "The ZIP member path contains a NUL character.", index)
        if not path.parts:
            raise cls._zip_path_error("empty_member_path", "The ZIP member path is empty.", index)
        if path.is_absolute():
            raise cls._zip_path_error("absolute_member_path", "Absolute ZIP member paths are not permitted.", index)
        if ":" in name or PureWindowsPath(name).drive:
            raise cls._zip_path_error("member_stream_or_drive", "ZIP member drives and alternate streams are not permitted.", index)
        if ".." in path.parts:
            raise cls._zip_path_error("parent_traversal", "ZIP member paths cannot traverse parent directories.", index)
        reserved = getattr(os.path, "isreserved", None)
        for part in path.parts:
            if part.endswith((".", " ")):
                raise cls._zip_path_error(
                    "windows_trailing_dot_or_space", "ZIP member path segments cannot end in a dot or space.", index,
                )
            if any(ord(character) < 32 or character in '<>"|?*' for character in part):
                raise cls._zip_path_error(
                    "windows_invalid_character", "The ZIP member path contains a Windows-invalid character.", index,
                )
            is_reserved = reserved(part) if reserved is not None else PureWindowsPath(part).is_reserved()
            if is_reserved:
                raise cls._zip_path_error(
                    "windows_reserved_name", "The ZIP member path uses a Windows-reserved name.", index,
                )
        return path

    @classmethod
    def _zip_path_error(cls, reason: str, message: str, index: int | None) -> HubRuntimeError:
        return cls._zip_error(HUB_ENGINEERING_PATH_INVALID, "metadata", reason, message, index)

    @classmethod
    def _zip_invalid_member(cls, index: int) -> HubRuntimeError:
        return cls._zip_error(
            HUB_ENGINEERING_PATH_TYPE_INVALID, "member", "invalid_member_data",
            "The ZIP member header or compressed data is invalid or truncated.", index,
        )

    @classmethod
    def _zip_member_io_error(cls, index: int) -> HubRuntimeError:
        return cls._zip_error(
            HUB_ENGINEERING_PATH_TYPE_INVALID, "member", "archive_io_error",
            "The ZIP member could not be read.", index,
        )

    @classmethod
    def _verify_zip_member_size(cls, actual_size: int, item: zipfile.ZipInfo, index: int) -> None:
        if actual_size != item.file_size:
            raise cls._zip_error(
                HUB_ENGINEERING_PATH_TYPE_INVALID, "member", "member_size_mismatch",
                "The ZIP member length does not match its declared size.", index,
            )

    @staticmethod
    def _zip_error(
        code: str, stage: str, reason: str, message: str, member_index: int | None = None,
    ) -> HubRuntimeError:
        if member_index is not None:
            message = f"ZIP member #{member_index}: {message}"
        if reason not in {"archive_io_error", "member_not_found"}:
            message += " Do not retry the unchanged input or request broader permissions for this error."
        return HubRuntimeError(
            code,
            message,
            details=safe_zip_error_details(
                {"archive_stage": stage, "archive_reason": reason, "member_index": member_index}
            ),
        )

    @staticmethod
    def _zip_member_display(name: str) -> dict[str, Any]:
        # The JSON serializer escapes control characters in the admitted name;
        # never present an unusable prefix as an exact member selector.
        if len(name) > _ZIP_MEMBER_DISPLAY_CHARACTERS:
            return {"name": None, "name_preview": name[:256], "name_truncated": True}
        return {"name": name, "name_truncated": False}

    def list_directory(
        self,
        *,
        path: str,
        offset: int,
        limit: int,
        control_mode: ControlMode,
        cancellation_check: Callable[[], bool] | None = None,
    ) -> dict[str, Any]:
        deadline = monotonic() + self._DIRECTORY_PAGE_SECONDS

        def check_cancelled() -> None:
            if cancellation_check is not None and cancellation_check():
                raise HubRuntimeError(HUB_CAPABILITY_EXECUTION_CANCELLED, "The directory listing was cancelled.")

        check_cancelled()
        target = self.resolver.resolve(path, control_mode)
        if not target.path.exists():
            raise self._not_found()
        if not target.path.is_dir():
            raise self._wrong_type("The requested path is not a directory.")
        actual_limit = min(limit, self.config.max_directory_entries)
        selected = []
        bytes_used = 0
        index = 0
        truncation = None
        # Sorting first requires reading the entire directory even for a one-entry page.
        with os.scandir(target.path) as entries:
            while True:
                check_cancelled()
                if monotonic() >= deadline:
                    truncation = "directory_time_limit"
                    break
                item = next(entries, None)
                if item is None:
                    break
                if index >= offset:
                    if len(selected) >= actual_limit:
                        truncation = "page_limit"
                        break
                    row = self._directory_entry(item, target)
                    bytes_used += len(json.dumps(row, ensure_ascii=True)) + 1
                    if bytes_used > self._DIRECTORY_PAGE_BYTES:
                        truncation = "page_byte_limit"
                        break
                    selected.append(row)
                index += 1

        check_cancelled()
        self.resolver.revalidate(target)
        limited = truncation is not None
        return {
            "path": target.relative_path,
            "root_kind": target.root_kind,
            "entries": selected,
            "offset": offset,
            "next_offset": offset + len(selected) if limited and selected else None,
            "order": "filesystem",
            "outcome": "limit_exceeded" if limited else "complete",
            "limit_reached": limited,
            "truncation_reason": truncation,
        }

    def read_text(
        self,
        *,
        path: str,
        start_line: int,
        max_lines: int,
        control_mode: ControlMode,
        include_sha256: bool = True,
    ) -> dict[str, Any]:
        try:
            target = self.resolver.resolve(path, control_mode)
        except HubRuntimeError as error:
            if error.code not in {"HUB-ENGINEERING-ROOT-ACCESS-REQUIRED", "HUB-ENGINEERING-ROOT-ACCESS-EXPIRED"}:
                raise
            borrowed = self.resolver.read_native_attachment_text(path, control_mode, start_line, max_lines,
                                                                 self.config.max_read_bytes)
            if borrowed is None:
                raise
            return borrowed
        if not target.path.exists():
            raise self._not_found()
        if not target.path.is_file():
            raise self._wrong_type("The requested path is not a file.")
        if self._contains_nul(target.path):
            raise HubRuntimeError(
                HUB_ENGINEERING_BINARY_FILE_DENIED,
                "Binary files cannot be read through read_text.",
            )
        digest = self._sha256(target.path) if include_sha256 else None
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
            **({"sha256": digest} if include_sha256 else {}),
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
        return {
            "path": target.relative_path,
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
        return {
            "path": target.relative_path,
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
        return {
            "path": target.relative_path,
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
            request = (self.resolver.managed_relative_path(temporary, target.control_mode)
                       if target.root_kind == "managed" else str(temporary))
            self.resolver.resolve(request, target.control_mode, for_write=True)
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
    def _directory_entry(entry: os.DirEntry[str], target: ResolvedEngineeringPath) -> dict[str, Any]:
        path = target.path / entry.name
        kind, size = "other", None
        try:
            info = entry.stat(follow_symlinks=False)
        except FileNotFoundError:
            pass  # It was exchanged after enumeration.
        else:
            if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0):
                kind = "reparse_point"
            elif stat.S_ISDIR(info.st_mode):
                kind = "directory"
            elif stat.S_ISREG(info.st_mode):
                kind, size = "file", info.st_size
        return {
            "name": path.name,
            "path": path.relative_to(target.root).as_posix(),
            "query_relative_path": path.relative_to(target.path).as_posix(),
            "kind": kind,
            "size_bytes": size,
        }

    @staticmethod
    def _not_found(
        message: str = "The requested engineering path does not exist.",
    ) -> HubRuntimeError:
        return HubRuntimeError(HUB_ENGINEERING_PATH_NOT_FOUND, message)

    @staticmethod
    def _wrong_type(message: str) -> HubRuntimeError:
        return HubRuntimeError(HUB_ENGINEERING_PATH_TYPE_INVALID, message)
