"""Bounded text and directory operations over retained project objects."""

from __future__ import annotations

from contextlib import contextmanager
from fnmatch import fnmatchcase
import hashlib
import heapq
import io
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import stat
from threading import RLock
from uuid import uuid4
import zipfile

from core.yichen_llm_workbench.v2.conversations.history import _load_json, _regular, _signature, require_id
from core.yichen_llm_workbench.v2.store.store import (
    _PinnedDirectoryAuthority, _atomic_write_bytes, _fsync_directory, _open_windows_regular_file,
    _file_identity_from_descriptor, _read_pinned_regular_file, _write_pinned_regular_file,
)

from .contracts import FrameworkError
from .engineering_tools import EngineeringRestored, EngineeringUncertain, EngineeringUnavailable
from .storage import STORAGE_FAILURES, canonical, digest


MAX_EDIT_BYTES = 512 * 1024
MAX_TEXT_FILE_BYTES = 8 * 1024 * 1024
MAX_PAGE_BYTES = 20 * 1024
MAX_SCAN_ENTRIES = 4096
MAX_SCAN_BYTES = 32 * 1024 * 1024
MAX_ZIP_BYTES = 64 * 1024 * 1024
_MAX_ZIP_MEMBERS = 4096
_MAX_EXPANDED_BYTES = 256 * 1024 * 1024
_ARCHIVE_SYMLINK = 0o120000
_UNSUPPORTED_ARCHIVE_SIGNATURES = (
    (b"Rar!\x1a\x07\x00", "RAR"),
    (b"Rar!\x1a\x07\x01\x00", "RAR"),
    (b"7z\xbc\xaf\x27\x1c", "7z"),
)
_BACKUP_RECEIPT_VERSION = 1
_BACKUP_NAME = re.compile(r"(?:[a-f0-9]{64}\.(?:bin|json)|\.[a-f0-9]{64}\.json\.[0-9]+\.[0-9]+\.[a-f0-9]{32}\.tmp)")
_FILE_ATTR_REPARSE_POINT = 0x400
_VERBATIM_DRIVE = re.compile(r"\\\\\?\\[A-Za-z]:")
_EXCLUDED_NAMES = frozenset({"__pycache__", ".mypy_cache", ".pytest_cache", ".ruff_cache", "node_modules"})


def file_digest(content):
    return hashlib.sha256(content).hexdigest()


def comparison_path(path):
    """Fold the native launcher drive prefix for comparisons only, never for I/O."""
    if isinstance(path, PureWindowsPath) and path.is_absolute() and _VERBATIM_DRIVE.fullmatch(path.drive):
        return PureWindowsPath(str(path)[4:])
    return path


def safe_parts(value):
    # Refuse Win32 device names, alternate streams, trailing-dot aliases and
    # DOS short-name spellings on both platforms so grants mean the same thing.
    if type(value) is not str or not value or value.strip() != value or len(value) > 4096:
        raise EngineeringUnavailable("engineering_path_unsafe")
    normalized = value.replace("\\", "/")
    windows = PureWindowsPath(normalized)
    if normalized.startswith("//") or ".." in windows.parts or ".." in normalized.split("/"):
        raise EngineeringUnavailable("engineering_path_unsafe")
    path = Path(normalized)
    if (windows.drive and not path.is_absolute()) or (windows.root and not path.is_absolute()):
        raise EngineeringUnavailable("engineering_path_unsafe")
    parts = path.parts[1:] if path.is_absolute() else path.parts
    reserved = getattr(os.path, "isreserved", lambda name: PureWindowsPath(name).is_reserved())
    if len(parts) > 64 or any(len(part.encode("utf-16-le")) > 510 or part.endswith((" ", "."))
            or any(ord(char) < 32 or 127 <= ord(char) <= 159 or char in '<>:"|?*~' for char in part)
            or reserved(part) for part in parts):
        raise EngineeringUnavailable("engineering_path_unsafe")
    return path


def _backup_receipt_target(value):
    if type(value) is not str:
        raise EngineeringUnavailable("engineering_path_unsafe")
    path = Path(value)
    # A receipt can contain the spelling supplied by a native grant, but its
    # raw ordinary portion must pass the same checks before any normalization.
    spelling = value[4:] if comparison_path(path) != path else value
    checked = safe_parts(spelling)
    if not checked.is_absolute() or str(checked) != spelling or str(path) != value:
        raise EngineeringUnavailable("engineering_backup_unavailable")
    return path


def _stat_kind(info):
    if getattr(info, "st_file_attributes", 0) & _FILE_ATTR_REPARSE_POINT:
        raise EngineeringUnavailable("engineering_path_unsafe")
    if stat.S_ISDIR(info.st_mode):
        return "directory"
    if stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
        return "file"
    raise EngineeringUnavailable("engineering_path_unsafe")


def inspect_target(path):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    return _stat_kind(info), _signature(info)


def target_file_identity(path):
    if os.name != "nt":
        return None
    handle, identity = _open_windows_regular_file(path, desired_access=0x80000000, share_mode=1,
        creation_disposition=3, flags_and_attributes=0x80 | 0x00200000,
        descriptor_flags=os.O_RDONLY | os.O_BINARY, mode="rb")
    with handle:
        _stat_kind(os.fstat(handle.fileno()))
        return identity.volume_or_device, identity.file_id


def _decode(content):
    if b"\0" in content:
        raise EngineeringUnavailable("engineering_not_text")
    try:
        return content.decode("utf-8-sig")
    except UnicodeError as error:
        raise EngineeringUnavailable("engineering_not_text") from error


def _encoded(value):
    try:
        data = value.encode("utf-8")
    except UnicodeError as error:
        raise EngineeringUnavailable("engineering_not_text") from error
    if b"\0" in data:
        raise EngineeringUnavailable("engineering_not_text")
    if len(data) > MAX_EDIT_BYTES:
        raise EngineeringUnavailable("engineering_edit_limit")
    return data


@contextmanager
def pinned_root(path, expected=None):
    # The framework grant stores os.stat identities; on Windows the pinned
    # kernel handle additionally checks the final path and native file ID.
    with _PinnedDirectoryAuthority((path,), create=False, borrow_live_epoch=False) as owner:
        info = _regular(path, directory=True)
        if expected is not None and (info.st_dev, info.st_ino) != expected:
            raise EngineeringUnavailable("engineering_path_changed")
        if os.name == "nt":
            # The retained handle verifies the final path remains stable; also
            # compare that final path to the grant spelling (except for the
            # native drive prefix) to reject aliases to protected ancestors.
            for lexical, _, _, final in owner._handles:
                if final != os.path.normcase(os.path.normpath(str(comparison_path(lexical)))):
                    raise EngineeringUnavailable("engineering_path_unsafe")
            yield owner, None
        else:
            if not hasattr(os, "O_NOFOLLOW") or not hasattr(os, "O_DIRECTORY"):
                raise EngineeringUnavailable("engineering_unsupported_volume")
            directory = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
            try:
                held = owner.identity_for(path)
                opened = os.fstat(directory)
                if (opened.st_dev, opened.st_ino) != (held.volume_or_device, held.file_id):
                    raise EngineeringUnavailable("engineering_path_changed")
                yield owner, directory
            finally:
                os.close(directory)


@contextmanager
def _open_leaf(path, parent, directory_fd, *, writable=False):
    try:
        if os.name == "nt":
            handle, _ = _open_windows_regular_file(path, desired_access=0xC0000000 if writable else 0x80000000,
                share_mode=0 if writable else 1, creation_disposition=3,
                flags_and_attributes=0x80 | 0x00200000,
                descriptor_flags=(os.O_RDWR if writable else os.O_RDONLY) | os.O_BINARY,
                mode="r+b" if writable else "rb")
        else:
            flags = (os.O_RDWR if writable else os.O_RDONLY) | os.O_NOFOLLOW | os.O_NONBLOCK
            handle = os.fdopen(os.open(path.name, flags, dir_fd=directory_fd),
                               "r+b" if writable else "rb", buffering=0)
    except STORAGE_FAILURES as error:
        raise EngineeringUnavailable("engineering_path_unavailable") from error
    with handle:
        opened = os.fstat(handle.fileno())
        if _stat_kind(opened) != "file" or (os.name != "nt" and _signature(opened) != _signature(_regular(path))):
            raise EngineeringUnavailable("engineering_path_changed")
        parent.verify_live_epoch_hold()
        yield handle, opened


def _write_bytes(handle, data):
    handle.seek(0)
    if handle.write(data) != len(data):
        raise OSError("incomplete text write")
    handle.truncate(len(data))
    handle.flush()
    os.fsync(handle.fileno())
    handle.seek(0)
    if handle.read(len(data) + 1) != data:
        raise OSError("text write readback mismatch")


@contextmanager
def _create_windows_temporary(path):
    handle, _ = _open_windows_regular_file(path, desired_access=0xC0000000,
        share_mode=1, creation_disposition=1, flags_and_attributes=0x80 | 0x00200000,
        descriptor_flags=os.O_RDWR | os.O_BINARY, mode="r+b")
    with handle:
        yield handle


def _temporary_is_current(path, proof, descriptor):
    try:
        current = path.lstat() if descriptor is None else os.stat(path.name, dir_fd=descriptor, follow_symlinks=False)
        return _stat_kind(current) == "file" and _signature(current)[:2] == proof[:2]
    except (EngineeringUnavailable, FileNotFoundError):
        return False


class EngineeringBackups:
    """Original bytes and exact restoration facts are private to one history."""

    def __init__(self, root):
        self.root = root
        self._guard = RLock()
        self.root.mkdir(exist_ok=True)
        with pinned_root(root):
            pass

    def save(self, history_id, project_id, path, effect_id, original):
        revision = file_digest(original)
        ref = digest([project_id, history_id, str(path), effect_id, revision])
        parent = self.root / require_id(history_id)
        try:
            with self._guard, pinned_root(self.root):
                parent.mkdir(exist_ok=True)
                with pinned_root(parent):
                    target = parent / (ref + ".bin")
                    receipt = parent / (ref + ".json")
                    try:
                        data = _read_pinned_regular_file(target, max_bytes=MAX_EDIT_BYTES)
                    except FileNotFoundError:
                        data = _write_pinned_regular_file(target, original, create_only=True)
                    if data != original or _read_pinned_regular_file(target, max_bytes=MAX_EDIT_BYTES) != original:
                        raise EngineeringUnavailable("engineering_backup_failed")
                    metadata = {"version": _BACKUP_RECEIPT_VERSION, "project_id": project_id, "history_id": history_id,
                                "target": str(path), "sha256": revision, "effect_id": effect_id}
                    encoded = canonical(metadata)
                    try:
                        actual = _read_pinned_regular_file(receipt, max_bytes=32 * 1024)
                    except FileNotFoundError:
                        _atomic_write_bytes(receipt, encoded, stage="conversation.engineering_backup")
                        actual = _read_pinned_regular_file(receipt, max_bytes=32 * 1024)
                    if actual != encoded:
                        raise EngineeringUnavailable("engineering_backup_failed")
        except STORAGE_FAILURES as error:
            raise EngineeringUnavailable("engineering_backup_failed") from error
        return ref

    def recovery_data(self, history_id, project_id, ref):
        if type(ref) is not str or len(ref) != 64 or any(char not in "0123456789abcdef" for char in ref):
            raise EngineeringUnavailable("engineering_backup_unavailable")
        parent = self.root / require_id(history_id)
        try:
            with self._guard, pinned_root(parent):
                receipt = parent / (ref + ".json")
                metadata = _load_json(_read_pinned_regular_file(receipt, max_bytes=32 * 1024))
                data = _read_pinned_regular_file(parent / (ref + ".bin"), max_bytes=MAX_EDIT_BYTES)
                revision = file_digest(data)
                stored_target = metadata["target"]
                path = _backup_receipt_target(stored_target)
                if (metadata.get("version") != _BACKUP_RECEIPT_VERSION or metadata.get("project_id") != project_id
                        or metadata.get("history_id") != history_id
                        or metadata.get("sha256") != revision
                        or digest([project_id, history_id, stored_target, metadata.get("effect_id"), revision]) != ref):
                    raise EngineeringUnavailable("engineering_backup_unavailable")
                return data, path, revision, len(data), _regular(receipt).st_mtime_ns // 1_000_000
        except (*STORAGE_FAILURES, TypeError, ValueError, AttributeError, KeyError) as error:
            raise EngineeringUnavailable("engineering_backup_unavailable") from error

    def load(self, history_id, project_id, path, ref):
        data, original_path, *_ = self.recovery_data(history_id, project_id, ref)
        if comparison_path(original_path) != comparison_path(path):
            raise EngineeringUnavailable("engineering_backup_unavailable")
        return data

    def _list(self, history_id, project_id, *, before, limit, authorize_target, assert_current):
        parent = self.root / require_id(history_id)
        # Select only one bounded page in ID order without retaining the full
        # directory or introducing a second persistent backup index.
        with self._guard, pinned_root(self.root):
            if not parent.exists():
                return {"backups": [], "next_before": None}
            with pinned_root(parent), os.scandir(parent) as entries:
                def matching():
                    for entry in entries:
                        assert_current()
                        name = entry.name
                        if not name.endswith(".json") or _BACKUP_NAME.fullmatch(name) is None:
                            continue
                        ref = name[:-5]
                        if before is not None and ref >= before:
                            continue
                        receipt = Path(entry.path)
                        try:
                            metadata = _load_json(_read_pinned_regular_file(receipt, max_bytes=32 * 1024))
                            if (type(metadata) is not dict or metadata.get("version") != _BACKUP_RECEIPT_VERSION
                                    or metadata.get("project_id") != project_id or metadata.get("history_id") != history_id
                                    or type(metadata.get("target")) is not str):
                                continue
                            path = _backup_receipt_target(metadata["target"])
                            if authorize_target(path) is None:
                                continue
                            yield ref
                        except (EngineeringUnavailable, *STORAGE_FAILURES, TypeError, ValueError, KeyError):
                            continue

                page = heapq.nlargest(limit + 1, matching())
                rows = []
                for ref in page[:limit]:
                    assert_current()
                    try:
                        _, path, original_sha256, size, saved_at_unix_ms = self.recovery_data(history_id, project_id, ref)
                        visible = authorize_target(path)
                    except EngineeringUnavailable:
                        continue
                    if visible is not None:
                        rows.append({"backup_ref": ref, "original_sha256": original_sha256, "saved_at_unix_ms": saved_at_unix_ms,
                                     "relative_file": visible, "size_bytes": size})
                return {"backups": rows, "next_before": page[limit - 1] if len(page) > limit else None}

    def list_for(self, history_id, project_id, path, *, before=None, limit=20, assert_current):
        comparable = comparison_path(path)
        result = self._list(history_id, project_id, before=before, limit=limit, assert_current=assert_current,
                            authorize_target=lambda target: target.name if comparison_path(target) == comparable else None)
        for item in result["backups"]:
            item.pop("relative_file")
            item.pop("size_bytes")
        return result

    def list_recovery(self, history_id, project_id, *, before, limit, authorize_target, assert_current):
        return self._list(history_id, project_id, before=before, limit=limit,
                          authorize_target=authorize_target, assert_current=assert_current)

    def delete_owned(self, history_id):
        parent = self.root / require_id(history_id)
        with self._guard, pinned_root(self.root):
            if not parent.exists():
                return
            with pinned_root(parent) as (_, descriptor):
                entries = list(parent.iterdir()) if descriptor is None else [parent / name for name in os.listdir(descriptor)]
                for entry in entries:
                    if _BACKUP_NAME.fullmatch(entry.name) is None:
                        raise FrameworkError("engineering_backup_cleanup_unconfirmed")
                    _regular(entry)
                for entry in entries:
                    if descriptor is None:
                        entry.unlink()
                    else:
                        os.unlink(entry.name, dir_fd=descriptor)
            parent.rmdir()
            _fsync_directory(self.root)


def read_text_page(content, *, start_line, max_lines, path, include_revision=True):
    body = _decode(content)
    selected = []
    next_line = None
    used = 0
    for number, line in enumerate(io.StringIO(body, newline=""), 1):
        if number < start_line:
            continue
        size = len(canonical(line))
        if size > MAX_PAGE_BYTES and not selected:
            raise EngineeringUnavailable("engineering_line_limit")
        if len(selected) >= max_lines or used + size > MAX_PAGE_BYTES:
            next_line = number
            break
        selected.append(line)
        used += size
    return {"path": path, "content": "".join(selected), "start_line": start_line,
            "next_start_line": next_line, "size_bytes": len(content),
            **({"sha256": file_digest(content)} if include_revision else {})}


def read_text_range(handle, size, offset, *, path):
    if offset > size:
        raise EngineeringUnavailable("engineering_range_invalid")
    # Accept offsets returned by this method, not half a UTF-8 character.
    handle.seek(offset)
    raw = handle.read(min(18 * 1024, size - offset))
    return decode_text_range(raw, size, offset, path=path)


def decode_text_range(raw, size, offset, *, path):
    result = None
    for tail in range(min(3, len(raw)) + 1):
        data = raw[:len(raw) - tail]
        try:
            text = data.decode("utf-8-sig" if offset == 0 else "utf-8")
        except UnicodeDecodeError as error:
            if error.reason == "unexpected end of data" and offset + len(raw) < size:
                continue
            raise EngineeringUnavailable("engineering_not_text") from error
        if "\0" in text:
            raise EngineeringUnavailable("engineering_not_text")
        result = data, text
        break
    if result is None:
        raise EngineeringUnavailable("engineering_not_text")
    data, text = result
    while len(canonical(text)) > MAX_PAGE_BYTES:
        text = text[:len(text) // 2]
        data = text.encode("utf-8")
        if offset == 0 and raw.startswith(b"\xef\xbb\xbf"):
            data = b"\xef\xbb\xbf" + data
    end = offset + len(data)
    return {"path": path, "content": text, "offset": offset, "next_offset": end if end < size else None,
            "size_bytes": size}


class ProjectFiles:
    def __init__(self, root, *, root_identity, relative, assert_current, protect):
        self.root = root
        self.identity = root_identity
        self.path = root / relative
        self.relative = relative
        self._assert_current = assert_current
        self._protect = protect

    @contextmanager
    def _directory(self, path):
        self._protect(path)
        with pinned_root(self.root, self.identity) as (root, root_fd):
            if path == self.root:
                yield root, root_fd
                return
            with pinned_root(path) as (parent, descriptor):
                root.verify_live_epoch_hold()
                if descriptor is not None and os.fstat(descriptor).st_dev != self.identity[0]:
                    raise EngineeringUnavailable("engineering_unsupported_volume")
                yield parent, descriptor

    def _read(self, path, reader):
        self._protect(path)
        self._assert_current()
        with self._directory(path.parent) as (parent, descriptor):
            with _open_leaf(path, parent, descriptor) as (handle, opened):
                value = reader(handle, opened.st_size)
                if _signature(os.fstat(handle.fileno())) != _signature(opened):
                    raise EngineeringUnavailable("engineering_path_changed")
        return value

    @contextmanager
    def pin_created_original(self, proof):
        self._assert_current()
        with self._directory(self.path.parent) as (parent, descriptor):
            with _open_leaf(self.path, parent, descriptor) as (_, opened):
                if _signature(opened) != proof:
                    raise EngineeringUnavailable("engineering_path_changed")
                # Keep the actual leaf and its ancestors pinned through the
                # native reveal, not only until a path string is computed.
                yield

    def read_text(self, arguments):
        def page(handle, size):
            if "offset" in arguments or size > MAX_TEXT_FILE_BYTES:
                if "offset" not in arguments and arguments.get("start_line", 1) != 1:
                    raise EngineeringUnavailable("engineering_offset_required")
                return read_text_range(handle, size, arguments.get("offset", 0), path=self.relative.as_posix())
            data = handle.read(MAX_TEXT_FILE_BYTES + 1)
            if len(data) != size:
                raise EngineeringUnavailable("engineering_path_changed")
            return read_text_page(data, start_line=int(arguments.get("start_line", 1)),
                                  max_lines=int(arguments.get("max_lines", 500)), path=self.relative.as_posix())
        return self._read(self.path, page)

    def _children(self, path, budget):
        self._assert_current()
        with self._directory(path) as (_, descriptor), os.scandir(path if descriptor is None else descriptor) as stream:
            entries = []
            for entry in stream:
                budget[0] -= 1
                if budget[0] < 0:
                    raise EngineeringUnavailable("engineering_scan_limit")
                child = path / entry.name
                try:
                    safe_parts(entry.name)
                    self._protect(child)
                    # Windows DirEntry cached stats do not contain link counts.
                    info = child.lstat() if descriptor is None else entry.stat(follow_symlinks=False)
                    kind = _stat_kind(info)
                except (EngineeringUnavailable, FileNotFoundError):
                    continue
                if entry.name.casefold() not in _EXCLUDED_NAMES:
                    entries.append((child, kind, info.st_size))
            return sorted(entries, key=lambda item: (item[0].name.casefold(), item[0].name))

    def list_directory(self, arguments):
        offset, limit = int(arguments.get("offset", 0)), int(arguments.get("limit", 60))
        entries = self._children(self.path, [MAX_SCAN_ENTRIES])
        selected = []
        size = 0
        for path, kind, length in entries[offset:offset + limit]:
            row = {"name": path.name, "kind": kind, **({"size_bytes": length} if kind == "file" else {})}
            size += len(canonical(row))
            if size > MAX_PAGE_BYTES:
                break
            selected.append(row)
        next_offset = offset + len(selected)
        return {"path": self.relative.as_posix(), "entries": selected,
                "next_offset": next_offset if next_offset < len(entries) else None}

    @staticmethod
    def _pattern(value):
        value = value.replace("\\", "/")
        if (not value or value.startswith("/") or ":" in value or ".." in value.split("/")
                or any(ord(char) < 32 for char in value)):
            raise EngineeringUnavailable("engineering_arguments_invalid")
        return value

    @staticmethod
    def _matches(patterns, name, relative):
        return any(pattern in {"*", "**", "**/*"} or fnmatchcase(relative, pattern)
                   or PurePosixPath(relative).match(pattern) or fnmatchcase(name, pattern) for pattern in patterns)

    def search(self, arguments, *, text):
        limit = int(arguments.get("limit", 60))
        patterns = [self._pattern(item) for item in (arguments.get("file_globs", ["**/*"]) if text
                                                    else [arguments["pattern"]])]
        query = arguments.get("text", "")
        case_sensitive = arguments.get("case_sensitive", True)
        needle = query if case_sensitive else query.casefold()
        kind = arguments.get("kind", "any")
        stack, matches, budget = [self.path], [], [MAX_SCAN_ENTRIES]
        used, bytes_read, skipped, capped = 0, 0, 0, False
        while stack and not capped:
            try:
                children = self._children(stack.pop(), budget)
            except EngineeringUnavailable as error:
                if error.code != "conversation.framework.engineering_scan_limit":
                    raise
                capped = True
                break
            for child, child_kind, length in children:
                if child_kind == "directory":
                    stack.append(child)
                relative = child.relative_to(self.path).as_posix()
                if not self._matches(patterns, child.name, relative):
                    continue
                if text:
                    if child_kind != "file":
                        continue
                    if length > 1024 * 1024:
                        skipped += 1
                        continue
                    if bytes_read + length > MAX_SCAN_BYTES:
                        capped = True
                        break
                    bytes_read += length

                    def read(handle, size):
                        if size != length:
                            raise EngineeringUnavailable("engineering_path_changed")
                        return _decode(handle.read(length + 1))

                    try:
                        content = self._read(child, read)
                    except EngineeringUnavailable as error:
                        if error.code not in {"conversation.framework.engineering_not_text", "conversation.framework.engineering_path_unavailable"}:
                            raise
                        skipped += 1
                        continue
                    rows = ({"path": child.relative_to(self.root).as_posix(), "line_number": index,
                             "line": line.rstrip("\r\n")[:512], "line_truncated": len(line.rstrip("\r\n")) > 512}
                            for index, line in enumerate(io.StringIO(content, newline=""), 1)
                            if needle in (line if case_sensitive else line.casefold()))
                elif kind in {"any", child_kind}:
                    rows = ({"path": child.relative_to(self.root).as_posix(), "kind": child_kind},)
                else:
                    continue
                for row in rows:
                    used += len(canonical(row))
                    if len(matches) >= limit or used > MAX_PAGE_BYTES:
                        capped = True
                        break
                    matches.append(row)
                if capped:
                    break
        return {"path": self.relative.as_posix(), "matches": matches, "limit_reached": capped,
                **({"skipped_large_or_binary": skipped} if text else {})}

    def zip(self, arguments, *, read_text):
        def archive_page(handle, size):
            if not read_text:
                header = handle.read(8)
                for signature, label in _UNSUPPORTED_ARCHIVE_SIGNATURES:
                    if header.startswith(signature):
                        return {"path": self.relative.as_posix(), "format": label.lower(), "status": "unsupported",
                                "message": f"文件头匹配 {label} 格式；当前工具不支持列出其成员。"}
                handle.seek(0)
            if size > MAX_ZIP_BYTES:
                raise EngineeringUnavailable("engineering_zip_limit")
            try:
                with zipfile.ZipFile(handle) as archive:
                    entries = archive.infolist()
                    if len(entries) > _MAX_ZIP_MEMBERS or sum(item.file_size for item in entries) > _MAX_EXPANDED_BYTES:
                        raise EngineeringUnavailable("engineering_zip_limit")
                    names = set()
                    for item in entries:
                        name = item.orig_filename.replace("\\", "/")
                        relative = safe_parts(name.rstrip("/"))
                        folded = relative.as_posix().casefold()
                        if (relative.is_absolute() or relative == Path(".") or item.flag_bits & 1
                                or (item.external_attr >> 16) & 0o170000 == _ARCHIVE_SYMLINK or folded in names):
                            raise EngineeringUnavailable("engineering_zip_invalid")
                        names.add(folded)
                    if read_text:
                        item = archive.getinfo(arguments["member"])
                        if item.is_dir() or item.file_size > MAX_TEXT_FILE_BYTES or item.file_size > 1000 * max(1, item.compress_size):
                            raise EngineeringUnavailable("engineering_zip_limit")
                        with archive.open(item) as stream:
                            data = stream.read(MAX_TEXT_FILE_BYTES + 1)
                        if len(data) != item.file_size:
                            raise EngineeringUnavailable("engineering_zip_invalid")
                        return read_text_page(data, start_line=int(arguments.get("start_line", 1)),
                            max_lines=int(arguments.get("max_lines", 500)),
                            path=self.relative.as_posix(), include_revision=False) | {"member": item.filename}
                    offset, limit = int(arguments.get("offset", 0)), int(arguments.get("limit", 60))
                    rows, used = [], 0
                    for item in entries[offset:offset + limit]:
                        row = {"name": item.filename, "size_bytes": item.file_size, "directory": item.is_dir()}
                        used += len(canonical(row))
                        if used > MAX_PAGE_BYTES:
                            break
                        rows.append(row)
                    return {"path": self.relative.as_posix(), "entries": rows,
                            "next_offset": offset + len(rows) if offset + len(rows) < len(entries) else None}
            except (KeyError, RuntimeError, OSError, zipfile.BadZipFile) as error:
                if isinstance(error, EngineeringUnavailable):
                    raise
                raise EngineeringUnavailable("engineering_zip_invalid") from error
        return self._read(self.path, archive_page)

    @staticmethod
    def _updated(action, arguments, original, *, restore):
        if action == "restore_backup":
            return restore(arguments["backup_ref"])
        if action == "write_text":
            return _encoded(arguments["content"])
        if action == "append_text":
            data = original + _encoded(arguments["content"])
            if len(data) > MAX_EDIT_BYTES:
                raise EngineeringUnavailable("engineering_edit_limit")
            return data
        text = _decode(original)
        bom = b"\xef\xbb\xbf" if original.startswith(b"\xef\xbb\xbf") else b""
        for replacement in arguments["replacements"]:
            old, new = replacement["old"], replacement["new"]
            count = text.count(old)
            if count != replacement["expected_count"]:
                raise EngineeringUnavailable("engineering_replacement_conflict")
            if len(_encoded(text)) + len(bom) + count * (len(_encoded(new)) - len(_encoded(old))) > MAX_EDIT_BYTES:
                raise EngineeringUnavailable("engineering_edit_limit")
            text = text.replace(old, new)
        return bom + _encoded(text)

    def _create(self, data, commit_guard):
        return self._create_using(lambda handle: _write_bytes(handle, data), commit_guard)

    def _create_using(self, write_and_verify, commit_guard):
        self._protect(self.path)
        with self._directory(self.path.parent) as (parent, descriptor):
            temporary = self.path.with_name(f".yichen-engineering-{uuid4().hex}.tmp")
            published = False
            temp_identity = None
            try:
                flags = os.O_CREAT | os.O_EXCL | os.O_RDWR | getattr(os, "O_NOFOLLOW", 0)
                output_cap = (_create_windows_temporary(temporary) if descriptor is None else
                              os.fdopen(os.open(temporary.name, flags, 0o600, dir_fd=descriptor), "r+b", buffering=0))
                with output_cap as output:
                    temp_identity = _signature(os.fstat(output.fileno()))
                    write_and_verify(output)
                    proof = _signature(os.fstat(output.fileno()))
                with commit_guard():
                    parent.verify_live_epoch_hold()
                    if inspect_target(self.path) is not None or inspect_target(temporary) != ("file", proof):
                        raise EngineeringUnavailable("engineering_revision_conflict")
                    try:
                        if descriptor is None:
                            os.rename(temporary, self.path)  # Windows refuses replacement.
                            published = True
                        else:
                            os.link(temporary.name, self.path.name, src_dir_fd=descriptor, dst_dir_fd=descriptor,
                                    follow_symlinks=False)
                            published = True
                            os.unlink(temporary.name, dir_fd=descriptor)
                            temp_identity = None
                    except FileExistsError as error:
                        raise EngineeringUnavailable("engineering_revision_conflict") from error
                    if inspect_target(self.path) != ("file", proof):
                        raise EngineeringUncertain()
                    _fsync_directory(self.path.parent)
                    return proof
            except (EngineeringUnavailable, OSError) as error:
                if published:
                    raise EngineeringUncertain() from error
                if isinstance(error, EngineeringUnavailable):
                    raise
                raise EngineeringUnavailable("engineering_path_unavailable") from error
            finally:
                if not published and temp_identity is not None and _temporary_is_current(temporary, temp_identity, descriptor):
                    if descriptor is None:
                        temporary.unlink(missing_ok=True)
                    else:
                        try:
                            os.unlink(temporary.name, dir_fd=descriptor)
                        except FileNotFoundError:
                            pass

    def create_note_output(self, staged, *, running, commit_guard):
        from core.shared.note_skill_documents import MAX_NOTE_RESULT_BYTES, NoteToolError, copy_note_bytes

        def write_and_verify(handle):
            size = staged.stat().st_size
            with staged.open("rb") as reader:
                checksum = copy_note_bytes(reader, handle, size, limit=MAX_NOTE_RESULT_BYTES, assert_current=running)
            handle.flush()
            os.fsync(handle.fileno())
            handle.seek(0)
            verify = hashlib.sha256()
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                running()
                verify.update(chunk)
            if verify.hexdigest() != checksum:
                raise NoteToolError("note_output_readback_failed")
            receipt[:] = [checksum, size]

        receipt = []
        proof = self._create_using(write_and_verify, commit_guard)
        return proof, *receipt

    def edit(self, action, arguments, *, target, native_file_id, commit_guard, backup, restore, created=None):
        expected = arguments["expected_sha256"]
        if expected is None:
            if target is not None or action != "write_text":
                raise EngineeringUnavailable("engineering_revision_conflict")
            data = _encoded(arguments["content"])
            proof = self._create(data, commit_guard)
            if created is not None:
                created(proof)
            return {"path": self.relative.as_posix(), "created": True, "sha256": file_digest(data),
                    "size_bytes": len(data)}, True
        if target is None or target[0] != "file":
            raise EngineeringUnavailable("engineering_revision_conflict")
        self._protect(self.path)
        with self._directory(self.path.parent) as (parent, descriptor):
            with _open_leaf(self.path, parent, descriptor, writable=True) as (handle, opened):
                if descriptor is not None:
                    import fcntl
                    try:
                        fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                    except BlockingIOError as error:
                        raise EngineeringUnavailable("engineering_path_busy") from error
                expected_target = inspect_target(self.path) if descriptor is not None else None
                if opened.st_size > MAX_EDIT_BYTES:
                    raise EngineeringUnavailable("engineering_backup_required")
                if descriptor is not None and expected_target != target:
                    raise EngineeringUnavailable("engineering_revision_conflict")
                if descriptor is None:
                    identity = _file_identity_from_descriptor(handle.fileno())
                    if ((identity.volume_or_device, identity.file_id) != native_file_id
                            or (opened.st_size, opened.st_mtime_ns) != target[1][2:]):
                        raise EngineeringUnavailable("engineering_revision_conflict")
                original = handle.read(MAX_EDIT_BYTES + 1)
                if len(original) != opened.st_size or file_digest(original) != expected:
                    raise EngineeringUnavailable("engineering_revision_conflict")
                _decode(original)
                updated = self._updated(action, arguments, original, restore=restore)
                if updated == original:
                    self._assert_current()
                    return {"path": self.relative.as_posix(), "created": False, "unchanged": True,
                            "sha256": expected, "size_bytes": len(original)}, False
                if len(updated) > MAX_EDIT_BYTES:
                    raise EngineeringUnavailable("engineering_edit_limit")
                backup_ref = backup(original)
                with commit_guard():
                    parent.verify_live_epoch_hold()
                    handle.seek(0)
                    if (_signature(os.fstat(handle.fileno())) != _signature(opened)
                            or (descriptor is not None and inspect_target(self.path) != target)
                            or handle.read(len(original) + 1) != original):
                        raise EngineeringUnavailable("engineering_revision_conflict")
                    try:
                        _write_bytes(handle, updated)
                    except OSError as error:
                        try:
                            _write_bytes(handle, original)
                        except OSError as restore_error:
                            raise EngineeringUncertain(backup_ref) from restore_error
                        raise EngineeringRestored(backup_ref) from error
                    try:
                        if _stat_kind(os.fstat(handle.fileno())) != "file":
                            raise ValueError("wrong handle type after writing")
                    except (EngineeringUnavailable, OSError, ValueError) as error:
                        raise EngineeringUncertain(backup_ref) from error
        return {"path": self.relative.as_posix(), "created": False, "sha256": file_digest(updated),
                "size_bytes": len(updated), "backup_ref": backup_ref}, True
