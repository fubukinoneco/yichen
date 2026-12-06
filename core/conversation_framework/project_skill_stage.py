"""A new Windows project file, retained exclusively until publish or discard."""
import ctypes
from contextlib import contextmanager
import os
from uuid import uuid4

from core.yichen_llm_workbench.v2.store.store import _open_windows_regular_file
from .contracts import FrameworkError
from .engineering_tools import EngineeringUnavailable


def parent_identity(parent, path):
    # FILE_ID_INFO is also the native file owner's WindowsFileId128 scheme.
    owner, = [row[1] for row in parent._handles if row[0] == path]
    info = ctypes.create_string_buffer(24)
    query = ctypes.WinDLL("kernel32", use_last_error=True).GetFileInformationByHandleEx
    query.argtypes = (ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p, ctypes.c_ulong)
    query.restype = ctypes.c_int
    if not query(owner.value, 18, info, len(info)):
        raise ctypes.WinError(ctypes.get_last_error())
    return info.raw.hex()


@contextmanager
def staged_file(files, data):
    from .engineering_files import _write_bytes
    if os.name != "nt":
        raise EngineeringUnavailable("engineering_unsupported_volume")
    import msvcrt

    files._protect(files.path)
    with files._directory(files.path.parent) as (parent, _):
        temporary = files.path.with_name(".yichen-engineering-" + uuid4().hex + ".tmp")
        handle, _ = _open_windows_regular_file(temporary, desired_access=0xC0010000,
            share_mode=0, creation_disposition=1, flags_and_attributes=0x80 | 0x00200000,
            descriptor_flags=os.O_RDWR | os.O_BINARY, mode="r+b")
        with handle:
            native = ctypes.c_void_p(msvcrt.get_osfhandle(handle.fileno()))
            kernel = ctypes.WinDLL("kernel32", use_last_error=True)
            set_info = kernel.SetFileInformationByHandle
            set_info.argtypes = (ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p, ctypes.c_ulong)
            set_info.restype = ctypes.c_int
            published = False
            try:
                _write_bytes(handle, data)
                class Rename(ctypes.Structure):
                    _fields_ = [("flags", ctypes.c_uint32), ("root", ctypes.c_void_p),
                                ("length", ctypes.c_uint32), ("name", ctypes.c_uint16 * 1)]

                # SetFileInformationByHandle accepts an absolute Win32 destination.
                # Every ancestor is held without SHARE_DELETE by _directory.
                name = str(files.path).encode("utf-16-le")
                buf = ctypes.create_string_buffer(ctypes.sizeof(Rename) + len(name))
                Rename.from_buffer(buf).length = len(name)
                ctypes.memmove(ctypes.addressof(buf) + Rename.name.offset, name, len(name))

                def publish():
                    nonlocal published
                    if published:
                        raise FrameworkError("project_plugin_file_denied")
                    parent.verify_live_epoch_hold()
                    if not set_info(native, 3, buf, len(buf)):
                        code = ctypes.get_last_error()
                        if code in (80, 183):
                            raise EngineeringUnavailable("engineering_revision_conflict")
                        raise ctypes.WinError(code)
                    published = True

                yield publish
            finally:
                # Never remove a path after releasing the original file. On an
                # aborted call set deletion on precisely the newly created object.
                if not published:
                    remove = ctypes.c_ubyte(1)
                    if not set_info(native, 4, ctypes.byref(remove), ctypes.sizeof(remove)):
                        raise FrameworkError("engineering_result_unknown")
