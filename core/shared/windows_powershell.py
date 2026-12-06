"""Pinned official PowerShell runtime shared by the two Windows harnesses."""

from __future__ import annotations

import base64
from contextlib import ExitStack, contextmanager
import hashlib
import ntpath
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import stat
import sys
import tempfile
from threading import Lock
from zipfile import BadZipFile, ZipFile

from .windows_command_tools import FileLock, TOOLS_CACHE_DIRECTORY
from .windows_mxc import MxcNotStarted
from .windows_mxc_paths import pinned_directory


VERSION = "7.6.10"
SLOT = "runtime/powershell"
NAME = f"PowerShell-{VERSION}-win-x64.zip"
URL = f"https://github.com/PowerShell/PowerShell/releases/download/v{VERSION}/{NAME}"
ARCHIVE = FileLock(109_626_781, "7d871531806eb1646264e4bbabd9f0c30c23355591bc756bb9909448c29ae166")
IDENTITY = f"powershell7:{ARCHIVE.sha256}"
_REQUIRED = frozenset({"pwsh.exe", "pwsh.dll", "LICENSE.txt", "ThirdPartyNotices.txt"})
_PART = re.compile(r"[A-Za-z0-9_. -]{1,100}\Z")
_RUNTIME_ERROR = "terminal_powershell_7_runtime_unverified"
_LOCK = Lock()
_reserved = getattr(ntpath, "isreserved", lambda part: PureWindowsPath(part).is_reserved())
_SCRIPT_PREFIX = ("[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);"
                  "$OutputEncoding=[Console]::OutputEncoding;"
                  ". ([scriptblock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('")
_SCRIPT_SUFFIX = "'))))"


def powershell_argv(executable: Path, command: str) -> tuple[str, ...]:
    if not command.strip() or any(ord(char) < 32 and char not in "\r\n\t" for char in command):
        raise ValueError("terminal_invalid_command")
    # Parse the caller's script separately so leading using/param statements
    # still work. Only base64 data is interpolated into our initialization.
    data = base64.b64encode(command.encode("utf-8")).decode("ascii")
    wrapped = _SCRIPT_PREFIX + data + _SCRIPT_SUFFIX
    encoded = base64.b64encode(wrapped.encode("utf-16-le")).decode("ascii")
    argv = (str(executable), "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand", encoded)
    if sum(len(arg.encode("utf-16-le")) // 2 + 3 for arg in argv) > 30_000:
        raise ValueError("terminal_command_too_long")
    return argv


def powershell_script(encoded: str) -> str:
    script = base64.b64decode(encoded, validate=True).decode("utf-16-le")
    if script.startswith(_SCRIPT_PREFIX) and script.endswith(_SCRIPT_SUFFIX):
        return base64.b64decode(script[len(_SCRIPT_PREFIX):-len(_SCRIPT_SUFFIX)], validate=True).decode("utf-8")
    return script


def powershell_environment(executable: Path, system: Path) -> dict[str, str]:
    return {"PATH": f"{executable.parent};{system}", "PSModulePath": str(executable.parent / "Modules"),
            "POWERSHELL_TELEMETRY_OPTOUT": "1", "POWERSHELL_UPDATECHECK": "Off"}


def archive_layout(stream, destination: Path | None = None) -> tuple[dict[str, FileLock], frozenset[str]]:
    """Validate and optionally extract the full tree from the already verified ZIP."""
    with ZipFile(stream) as archive:
        members = archive.infolist()
        if not 0 < len(members) <= 1_200 or sum(item.file_size for item in members) > 384 * 1024**2:
            raise ValueError(_RUNTIME_ERROR)
        files: dict[str, FileLock] = {}
        directories: set[str] = set()
        paths: dict[str, tuple[str, bool]] = {}
        entries: set[str] = set()
        for item in members:
            name, directory = item.filename, item.is_dir()
            pieces = name.removesuffix("/").split("/")
            if (item.orig_filename != name or name.casefold() in entries or len(pieces) > 12
                    or item.external_attr & 0x400 or item.flag_bits & 1
                    or stat.S_IFMT(item.external_attr >> 16) not in {0, stat.S_IFDIR if directory else stat.S_IFREG}
                    or (directory and item.file_size != 0) or (not directory and not 0 < item.file_size <= 32 * 1024**2)
                    or any(not _PART.fullmatch(part) or part in {".", ".."} or part.endswith((" ", "."))
                           or _reserved(part) for part in pieces)):
                raise ValueError(_RUNTIME_ERROR)
            entries.add(name.casefold())
            for length in range(1, len(pieces) + 1):
                relative = "/".join(pieces[:length])
                kind = directory or length < len(pieces)
                if paths.setdefault(relative.casefold(), (relative, kind)) != (relative, kind):
                    raise ValueError(_RUNTIME_ERROR)
                if kind:
                    directories.add(relative)
        for item in members:
            path = PurePosixPath(item.filename)
            if item.is_dir():
                if destination is not None:
                    (destination / path).mkdir(parents=True, exist_ok=True)
                continue
            if destination is not None:
                (destination / path.parent).mkdir(parents=True, exist_ok=True)
            with ExitStack() as stack:
                source = stack.enter_context(archive.open(item))
                output = stack.enter_context((destination / path).open("xb")) if destination is not None else None
                digest = hashlib.sha256()
                total = 0
                while chunk := source.read(1024 * 1024):
                    total += len(chunk)
                    digest.update(chunk)
                    if output is not None:
                        output.write(chunk)
                if total != item.file_size:
                    raise ValueError(_RUNTIME_ERROR)
            files[item.filename] = FileLock(total, digest.hexdigest())
        if not _REQUIRED.issubset(files) or "Modules" not in directories:
            raise ValueError(_RUNTIME_ERROR)
        return files, frozenset(directories)


class PowerShellRuntime:
    def __init__(self, source: Path, cache: Path):
        self.source, self.cache = source, cache
        self.executable = cache / "pwsh.exe"
        self._layout = None

    @classmethod
    def discover(cls, resource_root: Path | None) -> PowerShellRuntime | None:
        from .windows_mxc_installation import windows_local_appdata

        if (os.name != "nt" or not getattr(sys, "frozen", False) or resource_root is None
                or not resource_root.is_absolute() or resource_root.name != "_internal"
                or resource_root.parent.name not in {"beichen-sidecar", "llm-workbench-sidecar"}
                or resource_root.parent.parent.name != "runtime"):
            return None
        archive = resource_root.parents[2] / SLOT / NAME
        if not archive.is_file():
            return None
        cache = windows_local_appdata() / TOOLS_CACHE_DIRECTORY / ("ps-" + ARCHIVE.sha256[:24])
        return cls(archive, cache)

    def prepare(self) -> Path:
        if self._layout is None or not self.executable.is_file():
            with self.verified():
                pass
        return self.executable

    @contextmanager
    def verified(self):
        from .windows_mxc_installation import _pinned_file, _tool_members, _tool_slot_present

        with ExitStack() as held:
            try:
                held.enter_context(pinned_directory(self.source.parent))
                stream, source_info = held.enter_context(_pinned_file(self.source))
                held.enter_context(pinned_directory(self.cache.parent, create=True))
                if source_info.st_size != ARCHIVE.size or hashlib.file_digest(stream, "sha256").hexdigest() != ARCHIVE.sha256:
                    raise MxcNotStarted(_RUNTIME_ERROR)
                with _LOCK:
                    if not _tool_slot_present(self.cache):
                        with tempfile.TemporaryDirectory(prefix="ps7-", dir=self.cache.parent) as pending:
                            ready = Path(pending) / "runtime"
                            ready.mkdir()
                            self._layout = archive_layout(stream, ready)
                            try:
                                ready.rename(self.cache)
                            except FileExistsError:
                                pass
                    elif self._layout is None:
                        self._layout = archive_layout(stream)
                    files, directories = self._layout
                    members: dict[str, set[str]] = {item: set() for item in directories | {"."}}
                    for entry in (*directories, *files):
                        path = PurePosixPath(entry)
                        members[str(path.parent)].add(path.name)
                    for directory in sorted(members, key=lambda name: (name.count("/"), name)):
                        path = self.cache / directory
                        held.enter_context(pinned_directory(path))
                        _tool_members(path, members[directory])
                    for name, expected in files.items():
                        payload, info = held.enter_context(_pinned_file(self.cache / name))
                        if (info.st_size != expected.size
                                or hashlib.file_digest(payload, "sha256").hexdigest() != expected.sha256):
                            raise MxcNotStarted(_RUNTIME_ERROR)
            except (OSError, ValueError, BadZipFile) as error:
                raise MxcNotStarted(_RUNTIME_ERROR) from error
            yield self.executable
