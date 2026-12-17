"""Windows CLI owner files. No dependency on either host's task store."""
from __future__ import annotations

import os
from pathlib import Path
import tempfile

from .windows_mxc_installation import _pinned_file
from .windows_mxc_paths import pinned_directory


def read_cli_file(path: Path, *, max_bytes: int) -> bytes:
    with pinned_directory(path.parent), _pinned_file(path) as (stream, info):
        if info.st_size > max_bytes:
            raise ValueError("CLI file too large")
        data = stream.read(max_bytes + 1)
        if len(data) != info.st_size:
            raise OSError("CLI file changed during read")
        return data


def write_cli_file(path: Path, payload: bytes, *, create_only: bool) -> None:
    # The directory pin is Windows-only. On Windows rename never overwrites;
    # replace is reserved for an existing, verified settings or policy file.
    with pinned_directory(path.parent, create=True) as verify:
        if not create_only:
            with _pinned_file(path):
                pass
        fd, name = tempfile.mkstemp(dir=path.parent, prefix=".cli-")
        temporary = Path(name)
        try:
            with os.fdopen(fd, "wb") as stream:
                stream.write(payload)
                stream.flush()
                os.fsync(stream.fileno())
                written = os.fstat(stream.fileno())
            verify()
            if create_only:
                temporary.rename(path)
            else:
                temporary.replace(path)
        except BaseException:
            temporary.unlink(missing_ok=True)
            raise
        with _pinned_file(path) as (stream, info):
            if not os.path.samestat(written, info) or stream.read(len(payload) + 1) != payload:
                raise OSError("CLI file publication could not be verified")
