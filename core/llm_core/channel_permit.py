"""OS-owned leases for one local channel catalog, with no runtime broker."""

from __future__ import annotations

import errno
import hashlib
import os
import stat
import time
from contextlib import contextmanager
from pathlib import Path


class ChannelPermitUnavailable(RuntimeError):
    pass


def _ordinary(info):
    return (stat.S_ISREG(info.st_mode) and info.st_nlink == 1
            and not getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)


def _try_lock(path: Path):
    try:
        if not _ordinary(path.lstat()):
            raise ChannelPermitUnavailable("channel permit path is not owned")
    except FileNotFoundError:
        pass
    fd = os.open(path, os.O_CREAT | os.O_RDWR | getattr(os, "O_NOFOLLOW", 0), 0o600)
    try:
        if not _ordinary(os.fstat(fd)):
            raise ChannelPermitUnavailable("channel permit path is not owned")
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as error:
        os.close(fd)
        if error.errno in {errno.EACCES, errno.EAGAIN, errno.EDEADLK}:
            return None
        raise
    except BaseException:
        os.close(fd)
        raise
    return fd


def _await_permit(paths, *, timeout_seconds, cancelled):
    until = time.monotonic() + timeout_seconds
    while True:
        if cancelled is not None and (cancelled() if callable(cancelled) else cancelled.is_set()):
            raise ChannelPermitUnavailable("channel permit cancelled")
        for path in paths:
            fd = _try_lock(path)
            if fd is not None:
                return fd
        remaining = until - time.monotonic()
        if remaining <= 0:
            raise ChannelPermitUnavailable("channel permit timed out")
        delay = min(remaining, 0.05)
        if cancelled is None or callable(cancelled):
            time.sleep(delay)
        else:
            cancelled.wait(delay)


@contextmanager
def catalog_write_permit(config_root: Path, *, filename: str = ".channel-catalog.lock"):
    config_root.mkdir(parents=True, exist_ok=True)
    if config_root.resolve(strict=True) != config_root:
        raise ChannelPermitUnavailable("channel permit root is not owned")
    fd = _await_permit((config_root / filename,), timeout_seconds=10.0, cancelled=None)
    try:
        yield
    finally:
        os.close(fd)


@contextmanager
def physical_channel_permit(config_root: Path | None, channel_id: str, capacity: int, *,
                            timeout_seconds: float, cancelled=None):
    if config_root is None:
        yield
        return
    root = config_root / ".channel-permits"
    root.mkdir(parents=True, exist_ok=True)
    if root.resolve(strict=True) != root or root.is_symlink():
        raise ChannelPermitUnavailable("channel permit directory is not owned")
    identity = hashlib.sha256(channel_id.encode("utf-8")).hexdigest()
    guard = root / f"{identity}.admission.lock"
    until = time.monotonic() + timeout_seconds
    fd = None
    while fd is None:
        remaining = until - time.monotonic()
        admission = _await_permit((guard,), timeout_seconds=max(0.0, remaining), cancelled=cancelled)
        try:
            open_slots = []
            occupied = 0
            try:
                # A lower capacity must also account for slots held under the
                # previous capacity. Closing the admission guard never drops
                # an in-flight worker's independently owned slot.
                for index in range(32):
                    path = root / f"{identity}.{index}.lock"
                    if index >= capacity and not path.exists():
                        continue
                    slot = _try_lock(path)
                    if slot is None:
                        occupied += 1
                    else:
                        open_slots.append(slot)
                if occupied < capacity and open_slots:
                    fd = open_slots.pop(0)
            finally:
                for slot in open_slots:
                    os.close(slot)
        finally:
            os.close(admission)
        if fd is None:
            remaining = until - time.monotonic()
            if remaining <= 0:
                raise ChannelPermitUnavailable("channel permit timed out")
            if cancelled is not None and not callable(cancelled):
                cancelled.wait(min(remaining, 0.05))
            else:
                time.sleep(min(remaining, 0.05))
    try:
        yield
    finally:
        os.close(fd)
