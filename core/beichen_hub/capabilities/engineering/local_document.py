"""Beichen's exact-file authorization adapter for the desktop preview owner."""

from __future__ import annotations

import os
import stat

from ...errors import HubRuntimeError
from core.browser_security.local_document import LocalDocumentError, MAX_DOCUMENT_BYTES, capture_limit, document_parts


def _proof(path):
    if os.name != "nt":
        raise LocalDocumentError("platform_unavailable")
    import ctypes
    from ctypes import wintypes

    # No data read here. Desktop opens the same exact object through its
    # handle-relative file owner and verifies this identity before reading.
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    open_file = api.CreateFileW
    open_file.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID,
                          wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
    open_file.restype = wintypes.HANDLE
    query = api.GetFileInformationByHandleEx
    query.argtypes = (wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, wintypes.DWORD)
    query.restype = wintypes.BOOL
    close = api.CloseHandle
    close.argtypes = (wintypes.HANDLE,)
    close.restype = wintypes.BOOL

    class FileId(ctypes.Structure):
        _fields_ = [("volume", ctypes.c_uint64), ("identifier", ctypes.c_ubyte * 16)]

    class FileBasic(ctypes.Structure):
        _fields_ = [("created", ctypes.c_int64), ("accessed", ctypes.c_int64), ("written", ctypes.c_int64),
                    ("changed", ctypes.c_int64), ("attributes", wintypes.DWORD)]

    observed = path.lstat()
    if not stat.S_ISREG(observed.st_mode) or observed.st_nlink != 1 or observed.st_file_attributes & 0x400:
        raise LocalDocumentError("unsafe_object")
    handle = open_file(str(path), 0x80, 1, None, 3, 0x00200000, None)
    if handle is None or handle == wintypes.HANDLE(-1).value:
        raise LocalDocumentError("object_unavailable")
    try:
        identity = FileId()
        basic = FileBasic()
        if (not query(handle, 18, ctypes.byref(identity), ctypes.sizeof(identity))
                or not query(handle, 0, ctypes.byref(basic), ctypes.sizeof(basic))
                or basic.attributes & (0x10 | 0x400) or identity.volume == 0):
            raise LocalDocumentError("unsafe_object")
        return {"volume": identity.volume, "object_id": bytes(identity.identifier).hex(),
                "last_write_100ns": basic.written, "size_bytes": observed.st_size}
    finally:
        close(handle)


def capture_manifest(resolver, arguments, context):
    try:
        target = resolver.resolve(arguments["path"], context.control_mode)
        parts = document_parts(target.path.name, arguments.get("expected_sha256"), arguments.get("resources", []))
        rows, remaining = [], MAX_DOCUMENT_BYTES
        for index, part in enumerate(parts):
            path = target.path.with_name(part.name)
            # Managed paths may carry an owner-generated Windows verbatim prefix.
            request = (resolver.managed_relative_path(path, target.control_mode)
                       if target.root_kind == "managed" else str(path))
            permitted = resolver.resolve(request, target.control_mode)
            if permitted.path != path or permitted.root != target.root or context.is_cancelled():
                raise LocalDocumentError("object_unavailable")
            proof = _proof(path)
            if proof["size_bytes"] > capture_limit(index, remaining):
                raise LocalDocumentError("document_limit")
            remaining -= proof["size_bytes"]
            rows.append({"path": str(path), "name": part.name, "expected_sha256": part.expected_sha256, **proof})
        return rows
    except (LocalDocumentError, OSError) as error:
        raise HubRuntimeError("HUB-ENGINEERING-DOCUMENT-UNAVAILABLE",
                              "The HTML file or one explicitly listed resource could not be safely captured.") from error
