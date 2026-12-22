"""Read original NTFS objects in an approved, still-isolated Setup rehearsal."""
from __future__ import annotations

from contextlib import contextmanager, ExitStack
import ctypes
from ctypes import wintypes
import hashlib
import os
from pathlib import Path, PureWindowsPath
import re
import sqlite3

from release_provenance import canonical, need
from verify_internal_maintenance import _ntfs_required

UNPROVED = "release.rolling_upgrade_live_installation_unproved"
CHANGED = "release.rolling_upgrade_live_member_changed"
MAX_NODES = 250_000
RESOURCE_SAMPLE = Path("resource-data/qa-setup-rehearsal/upgrade-canary.bin")
RESOURCE_SAMPLE_BYTES = b"YiChen Setup rehearsal resource canary v1\n"
BRIDGE_ENDPOINT = Path("data/system/agent-bridge/endpoint.json")


def ordinary_name(name):
    is_reserved = getattr(os.path, "isreserved", None)
    return (isinstance(name, str) and 0 < len(name) <= 255 and not name.endswith((" ", "."))
            and re.search(r'[\x00-\x1f<>:"/\\|?*]', name) is None
            and not (is_reserved(name) if is_reserved is not None else PureWindowsPath(name).is_reserved()))


def isolated_path(root, value):
    path = Path(value)
    path = path if path.is_absolute() else root / path
    area = root / ".work"
    need(path.is_relative_to(area) and len(path.relative_to(area).parts) == 2
         and re.fullmatch(r"ugproof-[a-f0-9]{12}", path.parent.name)
         and path.name == "i", UNPROVED)
    return path


def directory_id(stamp):
    need(stamp["directory"], UNPROVED)
    return {"volume": stamp["volume"], "file_id": stamp["id"], "created": stamp["created"]}


def same_stamp(expected, actual):
    # Same as the native automatic-backup certificate: directory times are
    # mutable, but only the directory Archive attribute may be disregarded.
    if isinstance(expected, dict) and expected.keys() == actual.keys() and expected["directory"] is True and actual["directory"]:
        return (canonical(directory_id(expected)) == canonical(directory_id(actual))
                and type(expected["attributes"]) is int and not (expected["attributes"] ^ actual["attributes"]) & ~0x20)
    return canonical(expected) == canonical(actual)


class _Identity(ctypes.Structure):
    _fields_ = [("volume", ctypes.c_uint64), ("file_id", ctypes.c_ubyte * 16)]


class _Basic(ctypes.Structure):
    _fields_ = [("created", ctypes.c_int64), ("accessed", ctypes.c_int64), ("written", ctypes.c_int64),
                ("changed", ctypes.c_int64), ("attributes", wintypes.DWORD)]


class _Standard(ctypes.Structure):
    _fields_ = [("allocated", ctypes.c_int64), ("end", ctypes.c_int64), ("links", wintypes.DWORD),
                ("deleting", ctypes.c_ubyte), ("directory", ctypes.c_ubyte)]


class ReadOnlySetup:
    def __init__(self, workspace, installation):
        self.workspace = workspace
        self.installation = isolated_path(workspace, installation)
        _ntfs_required(self.installation)
        self.api = ctypes.WinDLL("kernel32", use_last_error=True)
        self.api.CreateFileW.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                                        wintypes.LPVOID, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
        self.api.CreateFileW.restype = wintypes.HANDLE
        self.api.CloseHandle.argtypes = (wintypes.HANDLE,)
        self.api.CloseHandle.restype = wintypes.BOOL
        self.api.GetFileInformationByHandleEx.argtypes = (wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, wintypes.DWORD)
        self.api.GetFileInformationByHandleEx.restype = wintypes.BOOL
        self.api.GetFinalPathNameByHandleW.argtypes = (wintypes.HANDLE, wintypes.LPWSTR, wintypes.DWORD, wintypes.DWORD)
        self.api.GetFinalPathNameByHandleW.restype = wintypes.DWORD
        self.api.ReadFile.argtypes = (wintypes.HANDLE, wintypes.LPVOID, wintypes.DWORD,
                                     ctypes.POINTER(wintypes.DWORD), wintypes.LPVOID)
        self.api.ReadFile.restype = wintypes.BOOL

    @contextmanager
    def _open(self, path, directory, *, content=False, pin_directory=False):
        # Hold parents while opening children. Use OPEN_REPARSE_POINT + the
        # actual final pathname; no link target or external alias is trusted.
        access = 0x80000000 if content else 0x80  # GENERIC_READ or FILE_READ_ATTRIBUTES
        # Long-running observations allow writes below a directory, not a
        # rename of the directory itself. Request LIST_DIRECTORY, not only attrs.
        if pin_directory:
            need(directory and not content, UNPROVED)
            access |= 1
        handle = self.api.CreateFileW("\\\\?\\" + str(path), access, 3 if pin_directory else 1, None, 3, 0x02200000, None)
        if handle == wintypes.HANDLE(-1).value:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            identity, basic, standard = _Identity(), _Basic(), _Standard()
            for kind, object_info in ((18, identity), (0, basic), (1, standard)):
                if not self.api.GetFileInformationByHandleEx(handle, kind, ctypes.byref(object_info), ctypes.sizeof(object_info)):
                    raise ctypes.WinError(ctypes.get_last_error())
            need(not basic.attributes & 0x400 and bool(standard.directory) is directory
                 and not standard.deleting and (directory or standard.links == 1)
                 and any(identity.file_id) and basic.created > 0, UNPROVED)
            final = ctypes.create_unicode_buffer(32768)
            length = self.api.GetFinalPathNameByHandleW(handle, final, len(final), 0)
            need(0 < length < len(final) and final.value.startswith("\\\\?\\")
                 and PureWindowsPath(final.value[4:]) == PureWindowsPath(path), UNPROVED)
            yield handle, {"volume": identity.volume, "id": list(identity.file_id), "created": basic.created,
                           "directory": directory, "length": standard.end, "written": basic.written,
                           "changed": basic.changed, "attributes": basic.attributes}
        finally:
            self.api.CloseHandle(handle)

    @contextmanager
    def _parents(self, path):
        need(path.is_relative_to(self.installation), UNPROVED)
        with ExitStack() as stack:
            for parent in reversed(path.parents):
                stack.enter_context(self._open(parent, True))
            yield

    def stamp(self, path):
        with self._parents(path), self._open(path, True) as (_, stamp):
            return stamp

    @contextmanager
    def pin_update_roots(self):
        data = self.installation / "data"
        with ExitStack() as stack:
            pins = {}
            for path in [*reversed(data.parents), data]:
                _, stamp = stack.enter_context(self._open(path, True, pin_directory=path.is_relative_to(self.workspace)))
                if path in (self.installation, data):
                    pins["data" if path == data else "installation"] = directory_id(stamp)
            yield pins

    @contextmanager
    def pin_image(self, path, *, setup=False):
        # Keep a non-share-write/non-share-delete read handle from before the
        # digest through process observation. A digest followed by Popen alone
        # leaves the checked image replaceable.
        area = self.workspace / "build" if setup else self.installation
        need(path.is_relative_to(area) and all(ordinary_name(name) for name in path.relative_to(area).parts), UNPROVED)
        with ExitStack() as stack:
            for parent in reversed(path.parents):
                stack.enter_context(self._open(parent, True, pin_directory=parent.is_relative_to(self.workspace)))
            with self._open(path, False, content=True) as (_, stamp):
                need(stamp["length"] > 0, UNPROVED)
                yield stamp

    @contextmanager
    def pin_temporary(self, path):
        need(path.parent == self.installation.parent and re.fullmatch(r"t-[0-9a-f]{8}", path.name), UNPROVED)
        with ExitStack() as stack:
            for directory in (*reversed(path.parents), path):
                stack.enter_context(self._open(directory, True, pin_directory=directory.is_relative_to(self.workspace)))
            yield

    @contextmanager
    def cold_writer(self):
        # The desktop holds this existing file with share mode 0. Do not create it or read its bytes.
        path = self.installation / "data/system/data-root-writer.lock"
        with self._parents(path), self._open(path, False, content=True):
            yield

    @contextmanager
    def pin_bridge_endpoint(self):
        path = self.installation / BRIDGE_ENDPOINT
        with ExitStack() as stack:
            for parent in reversed(path.parents):
                stack.enter_context(self._open(parent, True, pin_directory=parent.is_relative_to(self.workspace)))
            # Deny replacement while the documented client reads it; never read, hash, or export its bytes here.
            with self._open(path, False, content=True) as (_, stamp):
                need(0 < stamp["length"] <= 4096, UNPROVED)
                yield path, stamp

    def absent(self, path):
        with self._parents(path):
            try:
                path.lstat()
            except FileNotFoundError:
                return
            raise ValueError(CHANGED)

    def children(self, path):
        with self._parents(path), self._open(path, True), os.scandir(path) as entries:
            return {entry.name for entry in entries}

    def file(self, path, *, limit, expected_sha=None, size=None, capture=False, pin=False, allow_empty=False):
        with self._parents(path), self._open(path, False, content=True) as (handle, stamp):
            length = stamp["length"]
            need((0 if allow_empty else 1) <= length <= limit and (size is None or length == size), CHANGED)
            digest = hashlib.sha256()
            output = bytearray()
            buffer = ctypes.create_string_buffer(max(1, min(length, 1024**2)))
            while length:
                got = wintypes.DWORD()
                count = min(length, len(buffer))
                if not self.api.ReadFile(handle, buffer, count, ctypes.byref(got), None):
                    raise ctypes.WinError(ctypes.get_last_error())
                need(got.value == count, CHANGED)
                block = buffer[:count]
                digest.update(block)
                if capture:
                    output.extend(block)
                length -= count
            sha = digest.hexdigest()
            need(expected_sha is None or sha == expected_sha, CHANGED)
            if pin:
                return {"stamp": stamp, "sha256": sha}
            return bytes(output) if capture else stamp

    def resource_sample(self):
        sample = self.installation / RESOURCE_SAMPLE
        fixture, root = sample.parent, sample.parent.parent
        with ExitStack() as stack:
            stack.enter_context(self._parents(self.installation))
            stack.enter_context(self._open(self.installation, True, pin_directory=True))
            _, root_stamp = stack.enter_context(self._open(root, True, pin_directory=True))
            _, fixture_stamp = stack.enter_context(self._open(fixture, True, pin_directory=True))
            length = len(RESOURCE_SAMPLE_BYTES)
            pin = self.file(sample, limit=length, size=length, expected_sha=hashlib.sha256(RESOURCE_SAMPLE_BYTES).hexdigest(), pin=True)
            return {"root": directory_id(root_stamp), "fixture": directory_id(fixture_stamp), "file": pin}

    @contextmanager
    def cold_sqlite(self, path, *, limit, expected=None):
        # immutable is safe only with a pinned main file and no transaction sidecars.
        # Reject a WAL even if empty: do not guess whether the intended snapshot
        # requires replay, nor ask SQLite to checkpoint an evidence original.
        sidecars = [path.with_name(path.name + suffix) for suffix in ("-wal", "-shm", "-journal")]
        with self._parents(path), self._open(path, False, content=True) as (_, stamp):
            need(0 < stamp["length"] <= limit, CHANGED)
            for sidecar in sidecars:
                self.absent(sidecar)
            if expected is not None:
                self.file(path, limit=limit, expected_sha=expected["sha256"], size=expected["size_bytes"])
            db = sqlite3.connect(path.as_uri() + "?mode=ro&immutable=1", uri=True, timeout=0)
            try:
                db.execute("PRAGMA query_only=ON")
                db.execute("PRAGMA trusted_schema=OFF")
                db.setlimit(sqlite3.SQLITE_LIMIT_LENGTH, 8 << 20)
                yield db, stamp
                for sidecar in sidecars:
                    self.absent(sidecar)
            finally:
                db.close()

    def verify_tree(self, root, nodes):
        need(isinstance(nodes, dict) and "" in nodes and 0 < len(nodes) <= MAX_NODES, UNPROVED)
        remaining = set(nodes)

        def visit(path, name, directory, depth):
            need(depth <= 64 and name in remaining, CHANGED)
            remaining.remove(name)
            with self._open(path, directory) as (_, stamp):
                need(same_stamp(nodes[name], stamp), CHANGED)
                if directory:
                    with os.scandir(path) as entries:
                        for entry in entries:
                            need(ordinary_name(entry.name), UNPROVED)
                            key = f"{name}/{entry.name}" if name else entry.name
                            need(key in remaining and type(nodes[key].get("directory")) is bool, CHANGED)
                            visit(path / entry.name, key, nodes[key]["directory"], depth + 1)

        with self._parents(root):
            visit(root, "", True, 0)
        need(not remaining, CHANGED)
