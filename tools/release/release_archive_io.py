"""Read the same archive bytes across hashing and verification without reopening paths."""
from __future__ import annotations

from bisect import bisect_right
import io
import os


def open_asset(path):
    if os.name != "nt":
        return path.open("rb")
    import ctypes
    from ctypes import wintypes
    import msvcrt

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create = kernel.CreateFileW
    create.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID,
                       wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
    create.restype = wintypes.HANDLE
    generic_read, share_read, open_existing = 0x80000000, 1, 3
    sequential_scan, open_reparse_point = 0x08000000, 0x00200000
    handle = create(str(path), generic_read, share_read, None, open_existing, sequential_scan | open_reparse_point, None)
    if handle == wintypes.HANDLE(-1).value:
        raise OSError("release asset cannot be held read-only")
    try:
        fd = msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY)
    except OSError:
        close = kernel.CloseHandle
        close.argtypes = (wintypes.HANDLE,)
        close(handle)
        raise
    return os.fdopen(fd, "rb")


class VolumeReader(io.RawIOBase):
    """Seek across the already-held volumes of a byte-split ZIP. The caller owns the handles."""

    def __init__(self, volumes):
        super().__init__()
        self._streams, self._ends, self._position = [], [], 0
        total = 0
        for stream, length in volumes:
            if length <= 0:
                raise ValueError("release.archive_volume_empty")
            self._streams.append(stream)
            total += length
            self._ends.append(total)
        self._length = total

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self._position

    def seek(self, offset, whence=os.SEEK_SET):
        if whence == os.SEEK_CUR:
            offset += self._position
        elif whence == os.SEEK_END:
            offset += self._length
        elif whence != os.SEEK_SET:
            raise ValueError("invalid seek origin")
        if offset < 0:
            raise OSError("negative archive offset")
        self._position = offset
        return offset

    def readinto(self, target):
        index = bisect_right(self._ends, self._position)
        if index == len(self._streams) or not len(target):
            return 0
        start = self._ends[index - 1] if index else 0
        count = min(len(target), self._ends[index] - self._position)
        stream = self._streams[index]
        stream.seek(self._position - start)
        if stream.readinto(memoryview(target)[:count]) != count:
            raise OSError("release.archive_volume_changed")
        self._position += count
        return count
