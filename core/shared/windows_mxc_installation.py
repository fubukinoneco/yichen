"""Packaged MXC catalog and local project directory location, owned by the host."""

from __future__ import annotations

import asyncio
from contextlib import ExitStack, contextmanager, nullcontext
import ctypes
from dataclasses import replace
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import platform
import shutil
import stat
import sys
import tempfile
from threading import Lock
from uuid import UUID
from zipfile import BadZipFile

from . import windows_command_tools as tools
from .windows_mxc import MxcNotStarted, MxcResultUnknown, MxcScope, WindowsMxc, _overlap
from .windows_mxc_paths import pinned_directory
from .windows_powershell import powershell_argv, powershell_environment


MXC_PROTOCOL = "yichen.windows-command-sandbox.codex-mxc.v1"
MXC_SOURCE = "4ca5e9756092085ab0e250a8e69598d226446a94"
MXC_EXECUTABLE = "codex-app-server.exe"
_SLOT = "windows-command-sandbox"
_SLOT_FILES = frozenset({MXC_EXECUTABLE, "manifest.json", "source.json"})
_SIDECARS = frozenset({"beichen-sidecar", "llm-workbench-sidecar"})
_RUNTIME_ROLES = {"beichen": "b", "llm-workbench": "w"}
# Exact standalone asset qualified for local validation, not redistribution.
# A neighboring manifest grants nothing.
_REVIEWED_MXC_EXECUTABLES: frozenset[str] = frozenset({
    "673affa9804325a72721f76db9f2427d6549f30f3ad0da621f30eceed81df0bf",
})
_VERIFIED: dict[Path, tuple[tuple[int, ...], str]] = {}
_VERIFY_LOCK = Lock()
_PYTHON_LAYOUTS: dict[tools.FileLock, dict[str, tools.FileLock]] = {}
_JAVA_LAYOUTS: dict[tools.FileLock, tuple[dict[str, tools.FileLock], frozenset[str]]] = {}


def packaged_slot(resource_root: Path | None) -> Path | None:
    if (resource_root is None or not getattr(sys, "frozen", False)
            or not resource_root.is_absolute() or resource_root.name.casefold() != "_internal"
            or resource_root.parent.name.casefold() not in _SIDECARS
            or resource_root.parent.parent.name.casefold() != "runtime"):
        return None
    return resource_root.parent.parent / _SLOT


def platform_eligible() -> bool:
    # The official native capability probe is still required on an eligible OS.
    return (os.name == "nt" and platform.machine().casefold() in {"amd64", "x86_64"}
            and sys.getwindowsversion().build >= 26100)


def _existing_plain(path: Path):
    for item in (path, *path.parents):
        info = item.lstat()
        if getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            raise MxcNotStarted("sandbox_path_unverified")
    return path.lstat()


@contextmanager
def _pinned_file(path: Path):
    import msvcrt
    from ctypes import wintypes

    info = _existing_plain(path)
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise MxcNotStarted("sandbox_path_unverified")
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    open_file = api.CreateFileW
    open_file.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p,
                          wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
    open_file.restype = wintypes.HANDLE
    handle = open_file(str(path), 0x80000000, 1, None, 3, 0x00200000, None)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        fd = msvcrt.open_osfhandle(handle, os.O_RDONLY | os.O_BINARY)
    except OSError:
        close = api.CloseHandle
        close.argtypes = (wintypes.HANDLE,)
        close(handle)
        raise
    with os.fdopen(fd, "rb") as stream:
        current = os.fstat(stream.fileno())
        if (current.st_dev, current.st_ino) != (info.st_dev, info.st_ino) or current.st_nlink != 1:
            raise MxcNotStarted("sandbox_path_unverified")
        yield stream, current


@contextmanager
def _verified_tool_file(path: Path, expected: tools.FileLock, *, verify_content: bool = True):
    with _pinned_file(path) as (stream, info):
        if (info.st_size != expected.size or verify_content
                and hashlib.file_digest(stream, "sha256").hexdigest() != expected.sha256):
            raise MxcNotStarted("sandbox_base_tools_unverified")
        stream.seek(0)
        yield stream


def _tool_members(directory: Path, expected) -> None:
    if {entry.name for entry in directory.iterdir()} != set(expected):
        raise MxcNotStarted("sandbox_base_tools_unverified")


def _tool_slot_present(path: Path) -> bool:
    try:
        info = path.lstat()
    except FileNotFoundError:
        return False
    if not stat.S_ISDIR(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise MxcNotStarted("sandbox_base_tools_unverified")
    return True


def _pin_java_tree(held: ExitStack, root: Path, layout) -> None:
    files, directories = layout
    members = {name: set() for name in directories | {"."}}
    for name in (*directories, *files):
        path = PurePosixPath(name)
        members[str(path.parent)].add(path.name)
    for name, children in sorted(members.items()):
        directory = root / name
        held.enter_context(pinned_directory(directory))
        _tool_members(directory, children)
    for name, lock in files.items():
        held.enter_context(_verified_tool_file(root / name, lock))


@contextmanager
def _verified_tool_cache(program: Path, mirror: Path, *, include_java: bool):
    archive_dir, node_dir = program / tools.TOOLS_SLOT, program / tools.NODE_SLOT
    with ExitStack() as held:
        try:
            held.enter_context(pinned_directory(mirror.parent, create=True))
            missing = not _tool_slot_present(mirror)
            layout = _PYTHON_LAYOUTS.get(tools.PYTHON_LOCK)
            java_layout = _JAVA_LAYOUTS.get(tools.JAVA_LOCK) if include_java else None
            with ExitStack() as source:
                source.enter_context(pinned_directory(archive_dir))
                source.enter_context(pinned_directory(node_dir))
                _tool_members(archive_dir, (tools.PYTHON_NAME,))
                _tool_members(node_dir, tools.NODE_LOCKS)
                archive = source.enter_context(_verified_tool_file(archive_dir / tools.PYTHON_NAME, tools.PYTHON_LOCK,
                                                                  verify_content=missing or layout is None))
                node = {name: source.enter_context(_verified_tool_file(node_dir / name, entry, verify_content=missing))
                        for name, entry in tools.NODE_LOCKS.items()}
                java = None
                if include_java:
                    java_dir = program / tools.JAVA_SLOT
                    source.enter_context(pinned_directory(java_dir))
                    _tool_members(java_dir, (tools.JAVA_NAME,))
                    java = source.enter_context(_verified_tool_file(java_dir / tools.JAVA_NAME, tools.JAVA_LOCK,
                                                                    verify_content=missing or java_layout is None))
                if missing:
                    # Publish only a complete, verified closure. Two sidecars
                    # may prepare concurrently; neither replaces the other's.
                    with tempfile.TemporaryDirectory(prefix="mxt-", dir=mirror.parent) as pending:
                        ready = Path(pending) / "t"
                        (ready / "p").mkdir(parents=True)
                        (ready / "n").mkdir()
                        layout = tools.python_archive_files(archive, ready / "p")
                        if java is not None:
                            (ready / "j").mkdir()
                            java_layout = tools.java_archive_files(java, ready / "j")
                        for name, stream in node.items():
                            with (ready / "n" / name).open("xb") as destination:
                                shutil.copyfileobj(stream, destination, length=1024 * 1024)
                        try:
                            ready.rename(mirror)
                        except FileExistsError:
                            pass  # Verify the winning tree below before trusting it.
                else:
                    if layout is None:
                        layout = tools.python_archive_files(archive)
                    if java is not None and java_layout is None:
                        java_layout = tools.java_archive_files(java)
                _PYTHON_LAYOUTS[tools.PYTHON_LOCK] = layout
                if java_layout is not None:
                    _JAVA_LAYOUTS[tools.JAVA_LOCK] = java_layout
            held.enter_context(pinned_directory(mirror))
            _tool_members(mirror, ("p", "n", "j") if include_java else ("p", "n"))
            for name, locks in (("p", layout), ("n", tools.NODE_LOCKS)):
                directory = mirror / name
                held.enter_context(pinned_directory(directory))
                _tool_members(directory, locks)
                # The cache is outside the installation and can be modified by
                # the host owner. Pin and hash what the command will really read.
                for file, entry in locks.items():
                    held.enter_context(_verified_tool_file(directory / file, entry))
            if java_layout is not None:
                _pin_java_tree(held, mirror / "j", java_layout)
        except (OSError, ValueError, BadZipFile) as error:
            raise MxcNotStarted("sandbox_base_tools_unverified") from error
        yield mirror


class PackagedMxc:
    def __init__(self, slot: Path, digest: str):
        self.slot = slot
        self.executable = slot / MXC_EXECUTABLE
        self.digest = digest

    @contextmanager
    def verified_executable(self):
        for child in self.slot.iterdir():
            info = child.lstat()
            if getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
                raise MxcNotStarted("sandbox_artifact_unverified")
            if child.name == "notices" and stat.S_ISDIR(info.st_mode):
                continue
            if child.name not in _SLOT_FILES or not stat.S_ISREG(info.st_mode):
                raise MxcNotStarted("sandbox_artifact_unverified")
        with _pinned_file(self.executable) as (stream, info):
            identity = (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns)
            with _VERIFY_LOCK:
                if _VERIFIED.get(self.executable) != (identity, self.digest):
                    if info.st_size > 400 * 1024 * 1024 or hashlib.file_digest(stream, "sha256").hexdigest() != self.digest:
                        raise MxcNotStarted("sandbox_artifact_unverified")
                    _VERIFIED[self.executable] = (identity, self.digest)
            yield self.executable


def load_packaged_mxc(resource_root: Path | None) -> PackagedMxc | None:
    slot = packaged_slot(resource_root)
    if slot is None or not slot.exists():
        return None
    if not platform_eligible():
        raise MxcNotStarted("sandbox_platform_unsupported")
    with _pinned_file(slot / "manifest.json") as (stream, _):
        raw = stream.read(8193)
    if len(raw) > 8192:
        raise MxcNotStarted("sandbox_artifact_unverified")
    value = json.loads(raw)
    if (type(value) is not dict or value.keys() != {"protocol", "codex_commit", "executable", "sha256"}
            or value["protocol"] != MXC_PROTOCOL or value["codex_commit"] != MXC_SOURCE
            or value["executable"] != MXC_EXECUTABLE or type(value["sha256"]) is not str
            or value["sha256"] not in _REVIEWED_MXC_EXECUTABLES):
        raise MxcNotStarted("sandbox_artifact_unverified")
    return PackagedMxc(slot, value["sha256"])


def windows_known_folder(folder: str) -> Path:
    from ctypes import wintypes

    pointer = ctypes.c_void_p()
    guid = (ctypes.c_ubyte * 16).from_buffer_copy(UUID(folder).bytes_le)
    find = ctypes.WinDLL("shell32").SHGetKnownFolderPath
    find.argtypes = (ctypes.c_void_p, wintypes.DWORD, wintypes.HANDLE, ctypes.POINTER(ctypes.c_void_p))
    find.restype = ctypes.c_long
    free = ctypes.WinDLL("ole32").CoTaskMemFree
    free.argtypes = (ctypes.c_void_p,)
    free.restype = None
    try:
        if find(guid, 0, None, ctypes.byref(pointer)) != 0 or not pointer.value:
            raise MxcNotStarted("sandbox_windows_folder_unavailable")
        return Path(ctypes.wstring_at(pointer))
    finally:
        free(pointer)


def windows_local_appdata() -> Path:
    return windows_known_folder("F1B32785-6FBA-4FCF-9D55-7B8E7F157091")


def windows_system_directory() -> Path:
    from ctypes import wintypes

    query = ctypes.WinDLL("kernel32", use_last_error=True).GetSystemDirectoryW
    query.argtypes = (wintypes.LPWSTR, wintypes.UINT)
    query.restype = wintypes.UINT
    buffer = ctypes.create_unicode_buffer(32768)
    if not 0 < query(buffer, len(buffer)) < len(buffer):
        raise MxcNotStarted("sandbox_windows_folder_unavailable")
    return Path(buffer.value)


def application_data_root(sidecar_data_root: Path, owner: str) -> Path:
    if (sidecar_data_root.parent.name.casefold() == owner
            and sidecar_data_root.parent.parent.name.casefold() == "sidecars"):
        return sidecar_data_root.parent.parent.parent
    return sidecar_data_root


def default_command_workspace_root(*, local_appdata: Path, data_root: Path, protected: tuple[Path, ...]) -> Path:
    """Compute but never materialize the external root for this installation."""
    scope = hashlib.sha256(os.path.normcase(str(data_root.resolve(strict=True))).encode("utf-8")).hexdigest()[:24]
    result = local_appdata / "YichenCommandWorkspaces" / scope
    if result.resolve() != result or any(result.is_relative_to(path) or path.is_relative_to(result) for path in protected):
        raise MxcNotStarted("sandbox_workspace_conflicts_with_protected_path")
    return result


def compact_protected_roots(paths: tuple[Path, ...]) -> tuple[Path, ...]:
    roots: list[Path] = []
    for path in sorted(dict.fromkeys(paths), key=lambda item: len(item.parts)):
        if not any(path.is_relative_to(root) for root in roots):
            roots.append(path)
    return tuple(roots)


class MxcHost:
    def __init__(self, installation: PackagedMxc, data_root: Path, owner: str):
        if owner not in _RUNTIME_ROLES:
            raise MxcNotStarted("sandbox_owner_unverified")
        self.installation = installation
        self.app_data = application_data_root(data_root, owner)
        self.runtime_parent = self.app_data / "mx" / _RUNTIME_ROLES[owner]
        self.system = windows_system_directory()
        self.local_appdata = windows_local_appdata()
        self.program = installation.slot.parent.parent
        self._include_java = _tool_slot_present(self.program / tools.JAVA_SLOT)
        self.tool_cache = self.local_appdata / tools.TOOLS_CACHE_DIRECTORY / (
            tools.TOOLSET_ID if self._include_java else tools.LEGACY_TOOLSET_ID)
        self.workspace_root = default_command_workspace_root(local_appdata=self.local_appdata,
            data_root=self.app_data, protected=(self.app_data, self.program))

    @classmethod
    def discover(cls, resource_root: Path | None, data_root: Path, owner: str) -> MxcHost | None:
        installation = load_packaged_mxc(resource_root)
        return None if installation is None else cls(installation, data_root, owner)

    def bundled_python(self) -> Path | None:
        if _tool_slot_present(self.program / tools.TOOLS_SLOT):
            return self.tool_cache / "p" / "python.exe"
        if self._include_java:
            raise MxcNotStarted("sandbox_base_tools_unverified")
        return None

    @property
    def base_tools_identity(self) -> str | None:
        return self.tool_cache.name if self.bundled_python() is not None else None

    def run_powershell(self, runtime, scope: MxcScope, command: str, *, use_base_tools=False,
                       environment=None, **arguments):
        executable = runtime.executable
        shell_env = powershell_environment(executable, self.system)
        environment = dict(environment or {})
        extra_path = environment.pop("PATH", None)
        environment.update(shell_env)
        if extra_path:
            environment["PATH"] += ";" + extra_path
        return self.run(scope, powershell_argv(executable, command), use_base_tools=use_base_tools,
                        environment=environment, _powershell=runtime, **arguments)

    def run(self, scope: MxcScope, argv, *, use_base_tools=False, environment=None, _powershell=None, **arguments):
        # Both callers must deny the same application Data, including the other
        # owner's runtime parent even when it has not been created yet.
        scope = replace(scope, protected_roots=compact_protected_roots((*scope.protected_roots, self.app_data)))
        if (scope.read_only_tools is not None or scope.powershell_tools is not None
                or _overlap(self.tool_cache.parent, scope.workspace)):
            raise MxcNotStarted("sandbox_base_tools_path_conflict")
        if _powershell is not None:
            shell_root = _powershell.cache
            if (shell_root.parent != self.tool_cache.parent or not argv or Path(argv[0]) != _powershell.executable
                    or any(char in str(shell_root) for char in ';"')
                    or any(_overlap(shell_root, path) for path in (self.tool_cache, self.program, self.workspace_root,
                                                                   self.system, *scope.protected_roots, *scope.denied_paths))):
                raise MxcNotStarted("sandbox_base_tools_path_conflict")
            if arguments["is_cancelled"]():
                raise MxcNotStarted("cancelled_before_dispatch")
            scope = replace(scope, powershell_tools=shell_root)
        bundled = use_base_tools and self.bundled_python() is not None
        if bundled:
            if (any(char in str(self.tool_cache) for char in ';"')
                    or any(_overlap(self.tool_cache.parent, path) for path in
                           (self.program, self.workspace_root, self.system, *scope.protected_roots, *scope.denied_paths))):
                raise MxcNotStarted("sandbox_base_tools_path_conflict")
            if arguments["is_cancelled"]():
                raise MxcNotStarted("cancelled_before_dispatch")
            scope = replace(scope, read_only_tools=self.tool_cache)
            environment = dict(environment or {})
            paths = [environment.get("PATH", str(self.system)), str(self.tool_cache / "p"), str(self.tool_cache / "n")]
            if self._include_java:
                java_home = self.tool_cache / "j"
                paths.insert(0, str(java_home / "bin"))
                environment["JAVA_HOME"] = str(java_home)
            environment["PATH"] = ";".join(paths)
            environment.update(PYTHONNOUSERSITE="1", NODE_OPTIONS="--no-global-search-paths", PIP_NO_INDEX="1",
                               PIP_DISABLE_PIP_VERSION_CHECK="1", NPM_CONFIG_OFFLINE="true")
        if (_powershell is None and argv and _overlap(Path(argv[0]), self.tool_cache.parent)
                and (not bundled or not Path(argv[0]).is_relative_to(self.tool_cache))):
            raise MxcNotStarted("sandbox_base_tools_unverified")
        cache = _verified_tool_cache(self.program, self.tool_cache, include_java=self._include_java) if bundled else nullcontext()
        shell = _powershell.verified() if _powershell is not None else nullcontext()
        result = None
        try:
            with (self.installation.verified_executable() as executable,
                  pinned_directory(self.runtime_parent, create=True), cache, shell):
                worker = WindowsMxc(executable, system_directory=self.system, state_parent=self.runtime_parent)
                result = asyncio.run(worker.execute(scope, argv, environment=environment, **arguments))
        except (OSError, MxcNotStarted) as error:
            if result is not None:
                raise MxcResultUnknown("engineering_command_result_unknown") from error
            raise
        return result

    def probe(self, protected: tuple[Path, ...]):
        # Check native launch, not just a static Ready response. The probe can
        # write only disposable host state; it never runs a caller's payload.
        with tempfile.TemporaryDirectory(prefix="mxp-") as fixture:
            workspace = Path(fixture)
            result = self.run(
                MxcScope(workspace, workspace, "read", protected),
                (str(self.system / "cmd.exe"), "/d", "/c", "echo", "MXC_READY"),
                timeout_ms=1500, output_limit=256, assert_current=lambda: None, is_cancelled=lambda: False,
            )
            if result.exit_code != 0 or result.stdout.strip() != "MXC_READY":
                raise MxcNotStarted("sandbox_mxc_not_ready")
