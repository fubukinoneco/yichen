"""Host-owned directory identities held through a Windows MXC effect."""

from __future__ import annotations

from contextlib import ExitStack, contextmanager
import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import stat
from typing import Callable, Iterator


class _DirectoryInformation(ctypes.Structure):
    _fields_ = [
        ("attributes", wintypes.DWORD),
        ("creation_time", wintypes.FILETIME),
        ("last_access_time", wintypes.FILETIME),
        ("last_write_time", wintypes.FILETIME),
        ("volume_serial", wintypes.DWORD),
        ("file_size_high", wintypes.DWORD),
        ("file_size_low", wintypes.DWORD),
        ("number_of_links", wintypes.DWORD),
        ("file_index_high", wintypes.DWORD),
        ("file_index_low", wintypes.DWORD),
    ]


def comparison_path(path: Path | str) -> Path:
    value = str(path)
    if value.startswith("\\\\?\\UNC\\"):
        value = "\\\\" + value[8:]
    elif value.startswith("\\\\?\\") and len(value) > 5 and value[5] == ":":
        value = value[4:]
    return Path(value)


class _DirectoryHandles:
    def __init__(self) -> None:
        api = ctypes.WinDLL("kernel32", use_last_error=True)
        self._open = api.CreateFileW
        self._open.argtypes = (
            wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p,
            wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE,
        )
        self._open.restype = wintypes.HANDLE
        self._close = api.CloseHandle
        self._close.argtypes = (wintypes.HANDLE,)
        self._close.restype = wintypes.BOOL
        self._information = api.GetFileInformationByHandle
        self._information.argtypes = (wintypes.HANDLE, ctypes.POINTER(_DirectoryInformation))
        self._information.restype = wintypes.BOOL
        self._final_path = api.GetFinalPathNameByHandleW
        self._final_path.argtypes = (wintypes.HANDLE, wintypes.LPWSTR, wintypes.DWORD, wintypes.DWORD)
        self._final_path.restype = wintypes.DWORD

    @contextmanager
    def open(self, path: Path) -> Iterator[int]:
        handle = self._open(
            str(path),
            0x0081,  # READ_ATTRIBUTES | LIST_DIRECTORY participates in share checks.
            0x0003,  # Share read/write, never delete.
            None,
            3,  # OPEN_EXISTING
            0x02200000,  # BACKUP_SEMANTICS | OPEN_REPARSE_POINT
            None,
        )
        if handle == ctypes.c_void_p(-1).value:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            yield handle
        except BaseException as error:
            if not self._close(handle):
                error.add_note("Could not close the Windows command directory handle.")
            raise
        else:
            if not self._close(handle):
                raise ctypes.WinError(ctypes.get_last_error())

    def identity(self, path: Path, handle: int) -> tuple[int, int]:
        info = _DirectoryInformation()
        if not self._information(handle, ctypes.byref(info)):
            raise ctypes.WinError(ctypes.get_last_error())
        if (not info.attributes & stat.FILE_ATTRIBUTE_DIRECTORY
                or info.attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise OSError("The Windows command directory contains a non-directory or reparse point.")
        buffer = ctypes.create_unicode_buffer(32768)
        length = self._final_path(handle, buffer, len(buffer), 0)
        if length == 0:
            raise ctypes.WinError(ctypes.get_last_error())
        if length >= len(buffer):
            raise OSError("The Windows command directory path is too long.")
        if comparison_path(buffer.value) != comparison_path(path):
            raise OSError("The Windows command directory path is redirected.")
        return info.volume_serial, (info.file_index_high << 32) | info.file_index_low


@contextmanager
def pinned_directory(directory: Path, *, create: bool = False) -> Iterator[Callable[[], None]]:
    if os.name != "nt" or not directory.is_absolute() or directory == directory.parent or ".." in directory.parts:
        raise OSError("The Windows command directory is not absolute and below a volume root.")
    api = _DirectoryHandles()
    pinned: list[tuple[Path, int, tuple[int, int]]] = []

    def verify() -> None:
        for path, handle, identity in pinned:
            if api.identity(path, handle) != identity:
                raise OSError("The Windows command directory identity changed.")
            with api.open(path) as current:
                if api.identity(path, current) != identity:
                    raise OSError("The Windows command directory was substituted.")

    with ExitStack() as handles:
        for path in (*reversed(directory.parents), directory):
            try:
                handle = handles.enter_context(api.open(path))
            except FileNotFoundError:
                if not create or not pinned:
                    raise
                verify()
                try:
                    path.mkdir()
                except FileExistsError:
                    pass  # Validate the directory created by a concurrent owner below.
                handle = handles.enter_context(api.open(path))
            identity = api.identity(path, handle)
            if pinned and identity[0] != pinned[0][2][0]:
                raise OSError("The Windows command directory crosses a volume boundary.")
            pinned.append((path, handle, identity))
        verify()
        yield verify
        verify()
