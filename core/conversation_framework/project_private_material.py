"""Exact file retirement for private project plugin copies, never grant roots."""
from __future__ import annotations

from hashlib import sha256
import os

from core.yichen_llm_workbench.v2.conversations.history import _signature
from core.yichen_llm_workbench.v2.store.store import _file_identity_from_descriptor, _open_windows_regular_file

from .contracts import FrameworkError
from .engineering_files import _open_leaf, _stat_kind, pinned_root
from .engineering_tools import EngineeringUnavailable
from .storage import STORAGE_FAILURES


def _present(path):
    try:
        path.lstat()
    except FileNotFoundError:
        return False
    return True


def _identity(identity):
    return [identity.volume_or_device, identity.file_id]


def _stamp(stat):
    return [*_signature(stat), stat.st_ctime_ns]


def capture_file(path, limit, pin):
    """Pin only the owned bytes independently identified by their store's owner."""
    try:
        if not _present(path):
            return {"state": "absent"}
        with pinned_root(path.parent) as (parent, fd):
            with _open_leaf(path, parent, fd) as (handle, opened):
                if not 0 < opened.st_size <= limit:
                    return {"state": "retained"}
                signature = _stamp(opened)
                identity = _identity(_file_identity_from_descriptor(handle.fileno()))
                data = handle.read(opened.st_size+1)
                parent.verify_live_epoch_hold()
                if (signature != _stamp(os.fstat(handle.fileno())) or len(data) != opened.st_size
                        or sha256(data).hexdigest() != pin):
                    return {"state": "retained"}
                return {"state": "pinned", "parent": _identity(parent.identity_for(path.parent)),
                        "file": identity, "signature": signature, "sha256": pin}
    except (EngineeringUnavailable, *STORAGE_FAILURES, ValueError):
        return {"state": "retained"}


def _dispose_win32(handle):
    import ctypes
    from ctypes import wintypes
    import msvcrt

    dispose = ctypes.WinDLL("kernel32", use_last_error=True).SetFileInformationByHandle
    dispose.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
    dispose.restype = wintypes.BOOL
    flag = ctypes.c_ubyte(1)  # FILE_DISPOSITION_INFO.DeleteFile
    if not dispose(msvcrt.get_osfhandle(handle.fileno()), 4, ctypes.byref(flag), ctypes.sizeof(flag)):
        raise ctypes.WinError(ctypes.get_last_error())


def retire_file(path, limit, proof, current, *, pin=None):
    """Resolve a persisted proof without selecting or deleting by pathname alone."""
    try:
        if not _present(path):
            return "absent"
        # POSIX provides no identity-conditional unlink. Keep the unreachable file.
        if (os.name != "nt" or type(proof) is not dict or proof.get("state") != "pinned"
                or (pin is not None and proof.get("sha256") != pin)):
            return "retained"
        with pinned_root(path.parent) as (parent, _):
            if _identity(parent.identity_for(path.parent)) != proof.get("parent"):
                return "retained"
            handle, identity = _open_windows_regular_file(path, desired_access=0x80010000, share_mode=0,
                creation_disposition=3, flags_and_attributes=0x00200080,
                descriptor_flags=os.O_RDONLY | os.O_BINARY, mode="rb")
            with handle:
                observed = os.fstat(handle.fileno())
                if (_stat_kind(observed) != "file" or not 0 < observed.st_size <= limit
                        or _identity(identity) != proof.get("file") or _stamp(observed) != proof.get("signature")):
                    return "retained"
                data = handle.read(observed.st_size+1)
                if len(data) != observed.st_size or sha256(data).hexdigest() != proof.get("sha256"):
                    return "retained"
                current()
                parent.verify_live_epoch_hold()
                final = os.fstat(handle.fileno())
                if _stat_kind(final) != "file" or _stamp(final) != proof["signature"]:
                    return "retained"
                _dispose_win32(handle)
            return "retained" if _present(path) else "removed"
    except FileNotFoundError:
        return "absent"  # The original path is no longer occupied, not proof of erasure.
    except (EngineeringUnavailable, *STORAGE_FAILURES, ValueError):
        return "retained"


def assert_owner_current(host):
    try:
        current = host._native_request("project.archive.current", {}) == {"current": True}
    except (OSError, RuntimeError, ValueError) as error:
        raise FrameworkError("project_plugin_operation_pending") from error
    if not current:
        raise FrameworkError("project_plugin_operation_pending")


def cleanup_receipt(states):
    return {"private_material_cleanup": {key: states.count(key) for key in ("removed", "absent", "retained")}} if states else {}
