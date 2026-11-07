from __future__ import annotations

import base64
import errno
import hashlib
import json
import os
import re
import shutil
import stat
import threading
import time
from collections.abc import Callable, Iterable, Mapping
from contextlib import AbstractContextManager, ExitStack, contextmanager, nullcontext
from dataclasses import dataclass, field, fields, is_dataclass
from enum import Enum
from pathlib import Path
from types import FunctionType
from uuid import uuid4
from weakref import WeakKeyDictionary, WeakSet, ref

from pydantic import BaseModel, JsonValue, ValidationError

from ..contracts import (
    AgentIdentity,
    AgentSessionState,
    ArtifactRef,
    ChildAssignment,
    FinalLedgerRecord,
    MainAgent,
    TaskExecution,
    TaskLifecycleState,
    canonical_json_bytes,
    canonical_sha256,
)
from ..timing_diagnostics import (
    counted,
    probe_operation,
    probed,
    profile_writer_lock_acquire_finish,
    profile_writer_lock_acquire_start,
    profile_writer_lock_released,
    record_probe_metric,
    record_timing_operation,
    timing_operation,
)
from ..identity_contracts import AgentKind, NameLease
from .events import LedgerEvent
from .records import (
    CheckpointRecord,
    ChildAssignmentPublicationEvidence,
    ChildResultLedgerEvidence,
    DEFAULT_MAX_ARTIFACT_BYTES,
    DEFAULT_MAX_CHECKPOINT_BYTES,
    DEFAULT_MAX_TRANSACTION_BYTES,
    IdentityPublicationEvidence,
    LedgerHead,
    LedgerTransaction,
    _prepare_ledger_events,
    _prepare_ledger_transaction,
    QuarantineRecord,
    RecoveryDisposition,
    RecoveryReport,
    RetainedTaskHistoryManifest,
    STORE_SCHEMA_VERSION,
    TaskIdentityPublicationEvidence,
    TaskLedgerSeal,
    UnpublishedChildCompensationEvidence,
    UnpublishedChildCompensationFact,
)


FaultInjector = Callable[[str, Path], None]
_TRANSACTION_FILE_RE = re.compile(r"^(\d{20})-([0-9a-f]{64})\.json$")
_CANONICAL_TASK_DIRECTORY_RE = re.compile(r"^[0-9a-f]{64}$")
_DELETING_TASK_DIRECTORY_RE = re.compile(r"^\.deleting-([0-9a-f]{64})$")
_TASK_ROOT_CONTROL_DIRECTORIES = frozenset({".artifact_locks", ".locks", ".seals"})
_TASK_LOCAL_REGULAR_FILES = frozenset(
    {"checkpoint.json", "head.json", "inbox_projection.json", "projection.json"}
)
_TASK_LOCAL_DIRECTORIES = frozenset(
    {
        ".sealed_secrets",
        ".tool_materializations",
        "artifacts",
        "ledger",
        "quarantine_tail",
    }
)
_TOOL_MATERIALIZATION_SUFFIXES = {
    "application/json": ".json",
    "application/pdf": ".pdf",
    "image/bmp": ".bmp",
    "image/jpeg": ".jpg",
    "image/png": ".png",
    "image/tiff": ".tiff",
    "image/webp": ".webp",
    "text/plain": ".txt",
}
_CORRUPT_CHECKPOINT_RE = re.compile(r"^checkpoint\.json\.corrupt\.\d+$")
_LIVE_CACHE_MISS = object()


def _checkpoint_matches_ledger_prefix(
    checkpoint: CheckpointRecord,
    *,
    execution_id: str,
    transactions: tuple[LedgerTransaction, ...],
) -> bool:
    if checkpoint.ledger_id != execution_id:
        return False
    if checkpoint.sequence == 0:
        return checkpoint.transaction_sha256 is None and checkpoint.generation == 0
    if checkpoint.sequence > len(transactions):
        return False
    transaction = transactions[checkpoint.sequence - 1]
    return (
        transaction.sequence == checkpoint.sequence
        and transaction.ledger_id == execution_id
        and transaction.transaction_sha256 == checkpoint.transaction_sha256
        and transaction.generation == checkpoint.generation
    )


class StoreError(RuntimeError):
    code = "llm.workbench.v2.store_error"

    def __init__(self, message: str | None = None) -> None:
        super().__init__(message or self.code)


class StoreUnavailableError(StoreError):
    code = "llm.workbench.v2.store_unavailable"


class LedgerConflictError(StoreError):
    code = "llm.workbench.v2.ledger_conflict"


class LedgerSealedError(LedgerConflictError):
    code = "llm.workbench.v2.ledger_sealed"


class IdempotencyConflictError(LedgerConflictError):
    code = "llm.workbench.v2.idempotency_conflict"


class LedgerCorruptionError(StoreError):
    code = "llm.workbench.v2.ledger_corrupt"


class LedgerQuarantinedError(LedgerCorruptionError):
    code = "llm.workbench.v2.ledger_quarantined"


class StartupAuthorityError(StoreError):
    code = "llm.workbench.v2.startup_authority_failed"


class _LiveRuntimeEpochCloseOutcome(str, Enum):
    CLOSED = "closed"
    RETRYABLE_PRECHECK_FAILURE = "retryable_precheck_failure"
    POISONED_RELEASE_UNCERTAIN = "poisoned_release_uncertain"


class _LiveRuntimeEpochCloseError(StartupAuthorityError):
    code = "llm.workbench.v2.live_epoch_close_failed"

    def __init__(
        self,
        outcome: _LiveRuntimeEpochCloseOutcome,
        message: str,
    ) -> None:
        self.outcome = outcome
        super().__init__(message)


class SealedSecretAuthorityError(StoreError):
    code = "llm.workbench.v2.sealed_secret_authority_failed"


class CheckpointTooLargeError(StoreError):
    code = "llm.workbench.v2.checkpoint_too_large"


class ArtifactTooLargeError(StoreError):
    code = "llm.workbench.v2.artifact_too_large"


def _now_ms() -> int:
    import time

    return time.time_ns() // 1_000_000


def _canonical_data_root(path: Path | str) -> Path:
    candidate = Path(path).expanduser().resolve()
    if candidate.exists() and not candidate.is_dir():
        raise StoreUnavailableError("durable data root is not a directory")
    return candidate


def _retained_history_data_root(
    data_root: Path | str,
    execution_id: str,
) -> Path:
    root = Path(data_root).expanduser().absolute()
    digest = hashlib.sha256(execution_id.encode("utf-8")).hexdigest()
    return root / "retained_task_history_v2" / digest


@dataclass(frozen=True, slots=True)
class _DirectoryIdentity:
    volume_or_device: int
    file_id: int


@dataclass(frozen=True, slots=True)
class _FileIdentity:
    volume_or_device: int
    file_id: int
    size_bytes: int


@dataclass(frozen=True, slots=True)
class _WindowsFileApi:
    kernel32: object
    information_type: type
    create_file: object
    get_information: object
    get_final_path: object
    close_handle: object


_WINDOWS_FILE_API_LOCK = threading.Lock()
_WINDOWS_FILE_API: _WindowsFileApi | None = None


def _windows_file_api() -> _WindowsFileApi:
    """Return one process-stable set of typed Windows file APIs."""

    global _WINDOWS_FILE_API

    if os.name != "nt":
        raise StoreUnavailableError("Windows file APIs are unavailable")
    current = _WINDOWS_FILE_API
    if current is not None:
        return current

    with _WINDOWS_FILE_API_LOCK:
        current = _WINDOWS_FILE_API
        if current is not None:
            return current

        import ctypes
        from ctypes import wintypes

        class _ByHandleFileInformation(ctypes.Structure):
            _fields_ = (
                ("dwFileAttributes", wintypes.DWORD),
                ("ftCreationTime", wintypes.FILETIME),
                ("ftLastAccessTime", wintypes.FILETIME),
                ("ftLastWriteTime", wintypes.FILETIME),
                ("dwVolumeSerialNumber", wintypes.DWORD),
                ("nFileSizeHigh", wintypes.DWORD),
                ("nFileSizeLow", wintypes.DWORD),
                ("nNumberOfLinks", wintypes.DWORD),
                ("nFileIndexHigh", wintypes.DWORD),
                ("nFileIndexLow", wintypes.DWORD),
            )

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        create_file = kernel32.CreateFileW
        create_file.argtypes = (
            wintypes.LPCWSTR,
            wintypes.DWORD,
            wintypes.DWORD,
            wintypes.LPVOID,
            wintypes.DWORD,
            wintypes.DWORD,
            wintypes.HANDLE,
        )
        create_file.restype = wintypes.HANDLE
        get_information = kernel32.GetFileInformationByHandle
        get_information.argtypes = (
            wintypes.HANDLE,
            ctypes.POINTER(_ByHandleFileInformation),
        )
        get_information.restype = wintypes.BOOL
        get_final_path = kernel32.GetFinalPathNameByHandleW
        get_final_path.argtypes = (
            wintypes.HANDLE,
            wintypes.LPWSTR,
            wintypes.DWORD,
            wintypes.DWORD,
        )
        get_final_path.restype = wintypes.DWORD
        close_handle = kernel32.CloseHandle
        close_handle.argtypes = (wintypes.HANDLE,)
        close_handle.restype = wintypes.BOOL

        current = _WindowsFileApi(
            kernel32=kernel32,
            information_type=_ByHandleFileInformation,
            create_file=create_file,
            get_information=get_information,
            get_final_path=get_final_path,
            close_handle=close_handle,
        )
        _WINDOWS_FILE_API = current
        return current


class _OwnedWindowsHandle:
    """Own one raw HANDLE until it is closed or adopted by the CRT."""

    def __init__(self, value: object, api: _WindowsFileApi) -> None:
        self._value = value
        self._api = api

    @property
    def value(self) -> object:
        if self._value is None:
            raise StoreUnavailableError("Windows handle ownership was released")
        return self._value

    def adopt_as_file(self, *, descriptor_flags: int, mode: str):
        import msvcrt

        native_handle = self.value
        self._value = None
        try:
            descriptor = msvcrt.open_osfhandle(int(native_handle), descriptor_flags)
        except BaseException:
            self._value = native_handle
            raise
        try:
            return os.fdopen(descriptor, mode, buffering=0)
        except BaseException as exc:
            try:
                os.close(descriptor)
            except BaseException as cleanup_exc:
                exc.add_note(f"CRT descriptor cleanup failed: {cleanup_exc}")
            raise

    def close(self) -> None:
        import ctypes

        native_handle = self._value
        if native_handle is None:
            return
        self._value = None
        if not self._api.close_handle(native_handle):
            raise ctypes.WinError(ctypes.get_last_error())

def _open_owned_windows_handle(
    path: Path,
    *,
    desired_access: int,
    share_mode: int,
    creation_disposition: int,
    flags_and_attributes: int,
) -> _OwnedWindowsHandle:
    import ctypes

    api = _windows_file_api()
    native_handle = api.create_file(
        str(path),
        desired_access,
        share_mode,
        None,
        creation_disposition,
        flags_and_attributes,
        None,
    )
    invalid = ctypes.c_void_p(-1).value
    if native_handle in (None, invalid):
        raise ctypes.WinError(ctypes.get_last_error())
    return _OwnedWindowsHandle(native_handle, api)


def _windows_handle_information(native_handle: object):
    import ctypes

    api = _windows_file_api()
    information = api.information_type()
    if not api.get_information(native_handle, ctypes.byref(information)):
        raise ctypes.WinError(ctypes.get_last_error())
    return information


def _file_identity_from_windows_information(information: object) -> _FileIdentity:
    return _FileIdentity(
        volume_or_device=int(information.dwVolumeSerialNumber),
        file_id=(int(information.nFileIndexHigh) << 32)
        | int(information.nFileIndexLow),
        size_bytes=(int(information.nFileSizeHigh) << 32)
        | int(information.nFileSizeLow),
    )


def _open_windows_regular_file(
    path: Path,
    *,
    desired_access: int,
    share_mode: int,
    creation_disposition: int,
    flags_and_attributes: int,
    descriptor_flags: int,
    mode: str,
):
    owner = _open_owned_windows_handle(
        path,
        desired_access=desired_access,
        share_mode=share_mode,
        creation_disposition=creation_disposition,
        flags_and_attributes=flags_and_attributes,
    )
    try:
        information = _windows_handle_information(owner.value)
        if information.dwFileAttributes & (0x00000400 | 0x00000010):
            raise LedgerCorruptionError(
                "pinned file is a reparse point or directory"
            )
        identity = _file_identity_from_windows_information(information)
        handle = owner.adopt_as_file(
            descriptor_flags=descriptor_flags,
            mode=mode,
        )
        return handle, identity
    except BaseException as exc:
        try:
            owner.close()
        except BaseException as cleanup_exc:
            exc.add_note(f"Windows handle cleanup failed: {cleanup_exc}")
        raise


def _file_identity_from_descriptor(descriptor: int) -> _FileIdentity:
    if os.name != "nt":
        file_stat = os.fstat(descriptor)
        return _FileIdentity(file_stat.st_dev, file_stat.st_ino, file_stat.st_size)

    import msvcrt
    native_handle = msvcrt.get_osfhandle(descriptor)
    return _file_identity_from_windows_information(
        _windows_handle_information(native_handle)
    )


class _PinnedDirectoryAuthority(AbstractContextManager["_PinnedDirectoryAuthority"]):
    """Pin direct directory identities while path-based store I/O is in flight.

    Windows handles omit FILE_SHARE_DELETE where the filesystem honors it, but
    identity verification does not rely on that sharing mode.  The original
    handle identity/final path and a fresh handle opened through the expected
    path must continue to name the same directory.  POSIX uses O_NOFOLLOW
    descriptors plus path identity verification.
    """

    def __init__(
        self,
        paths: Iterable[Path],
        *,
        create: bool = False,
        borrow_live_epoch: bool = True,
    ) -> None:
        self._paths = tuple(Path(path).expanduser().absolute() for path in paths)
        self._create = create
        self._borrow_live_epoch = borrow_live_epoch
        self._handles: list[
            tuple[Path, object, _DirectoryIdentity, str | None]
        ] = []
        self._identities_by_path: dict[str, _DirectoryIdentity] = {}
        self._borrowed_authorities: tuple["_PinnedDirectoryAuthority", ...] = ()

    @staticmethod
    def _ancestors(path: Path) -> tuple[Path, ...]:
        parts = path.parts
        if not parts:
            return ()
        current = Path(parts[0])
        collected = [current]
        for part in parts[1:]:
            current = current / part
            collected.append(current)
        return tuple(collected)

    @staticmethod
    def _open_windows_directory(path: Path) -> tuple[object, _DirectoryIdentity]:
        owner = _open_owned_windows_handle(
            path,
            desired_access=0x0080,  # FILE_READ_ATTRIBUTES
            share_mode=0x00000001 | 0x00000002,  # share read/write, never delete
            creation_disposition=3,  # OPEN_EXISTING
            flags_and_attributes=(
                0x02000000 | 0x00200000  # BACKUP_SEMANTICS | OPEN_REPARSE_POINT
            ),
        )
        try:
            information = _windows_handle_information(owner.value)
            if information.dwFileAttributes & 0x00000400:
                raise LedgerCorruptionError(
                    "directory authority contains a reparse point"
                )
            identity = _DirectoryIdentity(
                volume_or_device=int(information.dwVolumeSerialNumber),
                file_id=(int(information.nFileIndexHigh) << 32)
                | int(information.nFileIndexLow),
            )
            return owner, identity
        except BaseException as exc:
            try:
                owner.close()
            except BaseException as cleanup_exc:
                exc.add_note(f"Windows handle cleanup failed: {cleanup_exc}")
            raise

    @staticmethod
    def _windows_handle_identity(handle: object) -> _DirectoryIdentity:
        if not isinstance(handle, _OwnedWindowsHandle):
            raise StoreUnavailableError("directory handle owner is unavailable")
        information = _windows_handle_information(handle.value)
        if information.dwFileAttributes & 0x00000400:
            raise LedgerCorruptionError(
                "directory authority handle became a reparse point"
            )
        return _DirectoryIdentity(
            volume_or_device=int(information.dwVolumeSerialNumber),
            file_id=(int(information.nFileIndexHigh) << 32)
            | int(information.nFileIndexLow),
        )

    @staticmethod
    def _normalize_windows_handle_path(value: str) -> str:
        normalized = value
        if normalized.startswith("\\\\?\\UNC\\"):
            normalized = "\\\\" + normalized[8:]
        elif normalized.startswith("\\\\?\\"):
            normalized = normalized[4:]
        return os.path.normcase(os.path.normpath(normalized))

    @staticmethod
    def _windows_handle_path(handle: object) -> str:
        import ctypes

        if not isinstance(handle, _OwnedWindowsHandle):
            raise StoreUnavailableError("directory handle owner is unavailable")
        api = _windows_file_api()
        buffer = ctypes.create_unicode_buffer(32_768)
        length = api.get_final_path(handle.value, buffer, len(buffer), 0)
        if length == 0 or length >= len(buffer):
            raise ctypes.WinError(ctypes.get_last_error())
        return _PinnedDirectoryAuthority._normalize_windows_handle_path(
            buffer.value
        )

    @staticmethod
    def _close_windows_handle(handle: object) -> None:
        if not isinstance(handle, _OwnedWindowsHandle):
            raise StoreUnavailableError("directory handle owner is unavailable")
        handle.close()

    @staticmethod
    def _open_directory(path: Path) -> tuple[object, _DirectoryIdentity]:
        if TaskExecutionStore._is_redirected_path(path):
            raise LedgerCorruptionError(
                "directory authority root contains a redirected path"
            )
        path_stat = path.lstat()
        if not stat.S_ISDIR(path_stat.st_mode):
            raise LedgerCorruptionError("directory authority contains a non-directory")
        if os.name == "nt":
            return _PinnedDirectoryAuthority._open_windows_directory(path)
        flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0)
        descriptor = os.open(path, flags)
        descriptor_stat = os.fstat(descriptor)
        return descriptor, _DirectoryIdentity(
            volume_or_device=descriptor_stat.st_dev,
            file_id=descriptor_stat.st_ino,
        )

    @staticmethod
    def _current_identity(path: Path) -> _DirectoryIdentity:
        path_stat = path.lstat()
        if TaskExecutionStore._is_redirected_path(path) or not stat.S_ISDIR(
            path_stat.st_mode
        ):
            raise LedgerCorruptionError("directory authority changed or redirected")
        return _DirectoryIdentity(path_stat.st_dev, path_stat.st_ino)

    def __enter__(self) -> "_PinnedDirectoryAuthority":
        borrowed = (
            _borrow_live_epoch_directory_authorities(self._paths)
            if self._borrow_live_epoch
            else None
        )
        if borrowed is not None:
            self._borrowed_authorities = borrowed
        borrowed_keys: set[str] = set()
        for owner in self._borrowed_authorities:
            borrowed_keys.update(owner._held_identity_keys())
        unique: dict[str, Path] = {}
        for target in self._paths:
            for candidate in self._ancestors(target):
                key = os.path.normcase(str(candidate))
                if key in borrowed_keys:
                    continue
                unique.setdefault(key, candidate)
        try:
            for key, path in unique.items():
                try:
                    path.lstat()
                except FileNotFoundError:
                    if not self._create:
                        raise StoreUnavailableError(
                            "required directory authority is missing"
                        )
                    try:
                        path.mkdir(exist_ok=False)
                    except FileExistsError:
                        # Another constructor may have created the same direct
                        # child while its parent was pinned.  Open and validate
                        # the winner rather than treating safe convergence as
                        # corruption.
                        pass
                handle, identity = self._open_directory(path)
                handle_path = (
                    self._windows_handle_path(handle)
                    if os.name == "nt"
                    else None
                )
                self._handles.append((path, handle, identity, handle_path))
                self._identities_by_path[key] = identity
            self.verify()
            return self
        except Exception:
            self.__exit__(None, None, None)
            raise

    def identity_for(self, path: Path) -> _DirectoryIdentity:
        key = os.path.normcase(str(Path(path).expanduser().absolute()))
        identity = self._identity_for_key(key)
        if identity is not None:
            return identity
        raise StartupAuthorityError("directory identity was not pinned")

    def _identity_for_key(self, key: str) -> _DirectoryIdentity | None:
        identity = self._identities_by_path.get(key)
        if identity is not None:
            return identity
        for authority in self._borrowed_authorities:
            identity = authority._identity_for_key(key)
            if identity is not None:
                return identity
        return None

    def _held_identity_keys(self) -> set[str]:
        keys = set(self._identities_by_path)
        for authority in self._borrowed_authorities:
            keys.update(authority._held_identity_keys())
        return keys

    def verify(self) -> None:
        if self._borrowed_authorities:
            self.verify_live_epoch_hold()
            return
        for path, handle, identity, handle_path in self._handles:
            current = self._current_identity(path)
            if os.name != "nt":
                if current != identity:
                    raise LedgerCorruptionError(
                        "directory authority identity changed"
                    )
                continue
            with probe_operation("store.windows-directory-retained-verify"):
                if (
                    handle_path is None
                    or self._windows_handle_identity(handle) != identity
                    or self._windows_handle_path(handle) != handle_path
                ):
                    raise LedgerCorruptionError(
                        "directory authority identity changed"
                    )

            reopened = None
            try:
                with probe_operation("store.windows-directory-reopen"):
                    reopened, reopened_identity = self._open_windows_directory(path)
                    reopened_path = self._windows_handle_path(reopened)
                    if (
                        reopened_identity != identity
                        or reopened_path != handle_path
                    ):
                        raise LedgerCorruptionError(
                            "directory authority path was substituted"
                        )
            finally:
                if reopened is not None:
                    self._close_windows_handle(reopened)

    def verify_live_epoch_hold(self) -> None:
        """Verify identities without reopening paths held no-delete on Windows."""

        if self._borrowed_authorities:
            # Windows epoch handles deny deletion; borrowing does not reopen
            # or revalidate the same static ancestors for each file access.
            if os.name != "nt":
                for authority in self._borrowed_authorities:
                    authority.verify_live_epoch_hold()

        for path, handle, identity, handle_path in self._handles:
            if os.name != "nt":
                if self._current_identity(path) != identity:
                    raise LedgerCorruptionError(
                        "directory authority identity changed"
                    )
                continue
            # The epoch retains the original handle without FILE_SHARE_DELETE.
            # A Windows path cannot be renamed or substituted while that handle
            # is live, so checking the retained identity/final path preserves
            # the same direct-path authority without a fresh CreateFile cycle.
            if (
                handle_path is None
                or self._windows_handle_identity(handle) != identity
                or self._windows_handle_path(handle) != handle_path
            ):
                raise LedgerCorruptionError(
                    "directory authority identity changed"
                )

    def holds_identity_for(self, path: Path) -> bool:
        key = os.path.normcase(str(Path(path).expanduser().absolute()))
        return self._identity_for_key(key) is not None

    def _release_live_epoch_hold(self) -> None:
        """Release every retained handle and surface any uncertain close."""

        self._borrowed_authorities = ()
        self._identities_by_path.clear()

        errors: list[BaseException] = []
        while self._handles:
            _path, handle, _identity, _handle_path = self._handles.pop()
            try:
                if os.name == "nt":
                    self._close_windows_handle(handle)
                else:
                    os.close(int(handle))
            except BaseException as exc:
                errors.append(exc)
        if errors:
            release_error = errors[0]
            for error in errors[1:]:
                release_error.add_note(
                    f"additional live epoch directory release failure: {error}"
                )
            raise release_error

    def __exit__(self, exc_type, exc_value, traceback) -> None:
        verification_error: Exception | None = None
        if self._handles or self._borrowed_authorities:
            try:
                self.verify()
            except Exception as exc:  # pragma: no cover - returned after cleanup
                verification_error = exc
        self._identities_by_path.clear()
        self._borrowed_authorities = ()
        while self._handles:
            _path, handle, _identity, _handle_path = self._handles.pop()
            try:
                if os.name == "nt":
                    self._close_windows_handle(handle)
                else:
                    os.close(int(handle))
            except OSError:
                pass
        if verification_error is not None and exc_type is None:
            raise verification_error


class _PinnedRegularFileAuthority(
    AbstractContextManager["_PinnedRegularFileAuthority"]
):
    """Read one regular file through a stable, non-reparse identity."""

    def __init__(
        self,
        path: Path,
        *,
        max_bytes: int | None = None,
        create_parent: bool = False,
        parent_authority: _PinnedDirectoryAuthority | None = None,
    ) -> None:
        if create_parent and parent_authority is not None:
            raise ValueError("borrowed parent authority cannot create directories")
        self.path = Path(path).expanduser().absolute()
        self.max_bytes = max_bytes
        self._create_parent = create_parent
        self._provided_parent_authority = parent_authority
        self._owns_parent_authority = False
        self.identity: _FileIdentity | None = None
        self._file = None
        self._parent_authority: _PinnedDirectoryAuthority | None = None

    def __enter__(self) -> "_PinnedRegularFileAuthority":
        try:
            if self._provided_parent_authority is None:
                self._parent_authority = _PinnedDirectoryAuthority(
                    (self.path.parent,), create=self._create_parent
                )
                self._parent_authority.__enter__()
                self._owns_parent_authority = True
            else:
                self._provided_parent_authority.identity_for(self.path.parent)
                self._parent_authority = self._provided_parent_authority
            if TaskExecutionStore._is_redirected_path(self.path):
                raise LedgerCorruptionError("pinned file is redirected")
            if os.name == "nt":
                self._file, self.identity = _open_windows_regular_file(
                    self.path,
                    desired_access=0x80000000,  # GENERIC_READ
                    share_mode=(
                        0x00000001 | 0x00000002  # share read/write, never delete
                    ),
                    creation_disposition=3,  # OPEN_EXISTING
                    flags_and_attributes=(
                        0x00000080 | 0x00200000  # NORMAL | OPEN_REPARSE_POINT
                    ),
                    descriptor_flags=os.O_RDONLY | getattr(os, "O_BINARY", 0),
                    mode="rb",
                )
            else:
                descriptor = os.open(
                    self.path,
                    os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0),
                )
                file_stat = os.fstat(descriptor)
                if not stat.S_ISREG(file_stat.st_mode):
                    os.close(descriptor)
                    raise LedgerCorruptionError("pinned file is not regular")
                self.identity = _FileIdentity(
                    volume_or_device=file_stat.st_dev,
                    file_id=file_stat.st_ino,
                    size_bytes=file_stat.st_size,
                )
                self._file = os.fdopen(descriptor, "rb", buffering=0)
            if (
                self.max_bytes is not None
                and self.identity.size_bytes > self.max_bytes
            ):
                raise LedgerCorruptionError("pinned file exceeds its size bound")
            self.verify()
            return self
        except Exception:
            self.__exit__(None, None, None)
            raise

    def read_bytes(self) -> bytes:
        if self._file is None or self.identity is None:
            raise StoreUnavailableError("pinned file authority is not held")
        self._file.seek(0)
        payload = self._file.read()
        if len(payload) != self.identity.size_bytes:
            raise LedgerCorruptionError("pinned file changed while being read")
        self.verify()
        return payload

    def verify(self) -> None:
        if self.identity is None:
            raise StoreUnavailableError("pinned file identity is unavailable")
        path_stat = self.path.lstat()
        if TaskExecutionStore._is_redirected_path(self.path) or not stat.S_ISREG(
            path_stat.st_mode
        ):
            raise LedgerCorruptionError("pinned file identity changed or redirected")
        if os.name != "nt" and (
            path_stat.st_dev != self.identity.volume_or_device
            or path_stat.st_ino != self.identity.file_id
            or path_stat.st_size != self.identity.size_bytes
        ):
            raise LedgerCorruptionError("pinned file identity changed")
        # A borrowed Windows authority holds no-share-delete handles for the
        # whole recovery batch; its outer scope performs the fresh reopen check.
        if self._parent_authority is not None and (
            self._owns_parent_authority or os.name != "nt"
        ):
            self._parent_authority.verify()

    def __exit__(self, exc_type, exc_value, traceback) -> None:
        verification_error: Exception | None = None
        if self.identity is not None:
            try:
                self.verify()
            except Exception as exc:  # pragma: no cover - returned after cleanup
                verification_error = exc
        if self._file is not None:
            self._file.close()
            self._file = None
        self.identity = None
        if self._parent_authority is not None:
            if self._owns_parent_authority:
                self._parent_authority.__exit__(None, None, None)
            self._parent_authority = None
            self._owns_parent_authority = False
        if verification_error is not None and exc_type is None:
            raise verification_error


def _read_pinned_regular_file(
    path: Path,
    *,
    max_bytes: int | None = None,
) -> bytes:
    with _PinnedRegularFileAuthority(path, max_bytes=max_bytes) as authority:
        return authority.read_bytes()


@counted("store.pinned-write")
def _write_pinned_regular_file_with_identity(
    path: Path,
    payload: bytes,
    *,
    create_only: bool = False,
    must_exist: bool = False,
) -> tuple[bytes, _FileIdentity]:
    """Write and verify one identity without a replace/read path gap."""

    if create_only and must_exist:
        raise ValueError("pinned file write mode is contradictory")
    destination = Path(path).expanduser().absolute()
    with _PinnedDirectoryAuthority((destination.parent,), create=True) as parent:
        if TaskExecutionStore._is_redirected_path(destination):
            raise LedgerCorruptionError("pinned write destination is redirected")
        if os.name == "nt":
            disposition = 1 if create_only else (3 if must_exist else 4)
            handle, _opened_identity = _open_windows_regular_file(
                destination,
                desired_access=0x80000000 | 0x40000000,  # read/write
                share_mode=0x00000001 | 0x00000002,
                creation_disposition=disposition,
                flags_and_attributes=0x00000080 | 0x00200000,
                descriptor_flags=os.O_RDWR | getattr(os, "O_BINARY", 0),
                mode="r+b",
            )
        else:
            flags = os.O_RDWR | getattr(os, "O_NOFOLLOW", 0)
            if create_only:
                flags |= os.O_CREAT | os.O_EXCL
            elif must_exist:
                pass
            else:
                flags |= os.O_CREAT
            descriptor = os.open(destination, flags, 0o600)
            handle = os.fdopen(descriptor, "r+b", buffering=0)
        try:
            opened = os.fstat(handle.fileno())
            if not stat.S_ISREG(opened.st_mode):
                raise LedgerCorruptionError("pinned write destination is not regular")
            handle.seek(0)
            handle.truncate(0)
            with timing_operation("store.write-flush"):
                handle.write(payload)
                handle.flush()
            with timing_operation("store.fsync"):
                os.fsync(handle.fileno())
            identity = _file_identity_from_descriptor(handle.fileno())
            handle.seek(0)
            recovered = handle.read()
            current = destination.lstat()
            if (
                TaskExecutionStore._is_redirected_path(destination)
                or not stat.S_ISREG(current.st_mode)
                or (
                    os.name != "nt"
                    and (current.st_dev != opened.st_dev or current.st_ino != opened.st_ino)
                )
                or recovered != payload
            ):
                raise LedgerCorruptionError(
                    "pinned file changed during write verification"
                )
            parent.verify()
            _fsync_directory(destination.parent)
            return recovered, identity
        finally:
            handle.close()


def _write_pinned_regular_file(
    path: Path,
    payload: bytes,
    *,
    create_only: bool = False,
    must_exist: bool = False,
) -> bytes:
    return _write_pinned_regular_file_with_identity(
        path,
        payload,
        create_only=create_only,
        must_exist=must_exist,
    )[0]


_STARTUP_GATE_LOCKS_GUARD = threading.Lock()
_STARTUP_GATE_LOCKS: dict[str, threading.RLock] = {}
_STARTUP_GATE_LOCAL = threading.local()
_STARTUP_GATE_CAPABILITY = object()
_STARTUP_COORDINATOR_BINDING_CAPABILITY = object()
_STARTUP_RECOVERY_CAPABILITY = object()
_STARTUP_PHASE_RECEIPT_CAPABILITY = object()
_STARTUP_HANDOFF_ATTESTATION_CAPABILITY = object()
_STARTUP_PROCESS_INSTANCE_ID = uuid4().hex
_STARTUP_READY_TOKENS_GUARD = threading.Lock()
_STARTUP_READY_TOKENS: dict[str, "_StartupHandoffToken"] = {}
_LIVE_RUNTIME_EPOCHS_GUARD = threading.Lock()
_LIVE_RUNTIME_EPOCH_REQUESTS: dict[str, "_LiveRuntimeEpochRequest"] = {}
_LIVE_RUNTIME_EPOCHS: dict[str, "_LiveRuntimeEpoch"] = {}
_LIVE_RUNTIME_EPOCH_LOCAL = threading.local()
_STARTUP_JOURNAL_RECORD_RE = re.compile(r"^(\d{20})-([0-9a-f]{64})\.json$")
_STARTUP_STATE_MAX_BYTES = 64 * 1024
_STARTUP_HANDOFF_REQUIRED_PHASES = (
    "retention",
    "finalizations",
    "live_inventory",
    "mutable_tasks",
    "admission",
    "open_effect_authorizations",
    "provider_attempts",
    "b09_attempts",
    "b08_sagas_and_outbox",
    "finalization_sweep",
    "canonical_revalidation",
    "scheduler",
    "leases",
)


def _startup_receipt_json(value: object) -> JsonValue:
    """Freeze a recovery outcome into finite canonical receipt evidence."""

    if isinstance(value, BaseModel):
        return _startup_receipt_json(value.model_dump(mode="json"))
    if is_dataclass(value) and not isinstance(value, type):
        return {
            field.name: _startup_receipt_json(getattr(value, field.name))
            for field in fields(value)
            if not field.name.startswith("_")
        }
    if isinstance(value, Enum):
        return _startup_receipt_json(value.value)
    if isinstance(value, Path):
        return str(value)
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if isinstance(value, Mapping):
        if any(not isinstance(key, str) for key in value):
            raise StartupAuthorityError(
                "startup recovery result evidence has a non-string key"
            )
        return {
            str(key): _startup_receipt_json(nested)
            for key, nested in value.items()
        }
    if isinstance(value, (tuple, list)):
        return [_startup_receipt_json(item) for item in value]
    raise StartupAuthorityError(
        "startup recovery result cannot be represented as canonical evidence"
    )


def _startup_gate_key(data_root: Path) -> str:
    return os.path.normcase(str(Path(data_root).absolute()))


def _startup_gate_thread_lock(data_root: Path) -> threading.RLock:
    key = _startup_gate_key(data_root)
    with _STARTUP_GATE_LOCKS_GUARD:
        lock = _STARTUP_GATE_LOCKS.get(key)
        if lock is None:
            lock = threading.RLock()
            _STARTUP_GATE_LOCKS[key] = lock
        return lock


def _active_startup_leases() -> dict[str, "_StartupAuthorityLease"]:
    active = getattr(_STARTUP_GATE_LOCAL, "active", None)
    if active is None:
        active = {}
        _STARTUP_GATE_LOCAL.active = active
    return active


def _runtime_startup_gate_depths() -> dict[str, int]:
    depths = getattr(_STARTUP_GATE_LOCAL, "runtime_depths", None)
    if depths is None:
        depths = {}
        _STARTUP_GATE_LOCAL.runtime_depths = depths
    return depths


def _runtime_startup_gate_owners() -> dict[str, "_StartupAuthorityGate"]:
    owners = getattr(_STARTUP_GATE_LOCAL, "runtime_owners", None)
    if owners is None:
        owners = {}
        _STARTUP_GATE_LOCAL.runtime_owners = owners
    return owners


def _active_startup_recovery_capabilities() -> dict[
    str, "_StartupRecoveryCapability"
]:
    active = getattr(_STARTUP_GATE_LOCAL, "recovery_capabilities", None)
    if active is None:
        active = {}
        _STARTUP_GATE_LOCAL.recovery_capabilities = active
    return active


def _b08_startup_root_scopes() -> dict[str, tuple[object, ...]]:
    scopes = getattr(_STARTUP_GATE_LOCAL, "b08_root_scopes", None)
    if scopes is None:
        scopes = {}
        _STARTUP_GATE_LOCAL.b08_root_scopes = scopes
    return scopes


def _enter_b08_startup_root_scope(
    data_root: Path,
    binding: tuple[object, ...],
) -> bool:
    key = _startup_gate_key(data_root)
    scopes = _b08_startup_root_scopes()
    if key in scopes:
        return False
    scopes[key] = binding
    return True


def _exit_b08_startup_root_scope(
    data_root: Path,
    binding: tuple[object, ...],
) -> None:
    key = _startup_gate_key(data_root)
    scopes = _b08_startup_root_scopes()
    if scopes.get(key) is not binding:
        raise StartupAuthorityError("B08 startup root scope changed")
    scopes.pop(key)


def _b08_startup_root_scope_is_active(data_root: Path) -> bool:
    binding = _b08_startup_root_scopes().get(_startup_gate_key(data_root))
    return bool(
        isinstance(binding, tuple)
        and len(binding) == 4
        and binding[3] == threading.get_ident()
    )


def _reject_capability_copy(*_args, **_kwargs):
    raise TypeError("startup authority capabilities cannot be copied or serialized")


@dataclass(frozen=True, slots=True)
class _StartupHandoffToken:
    data_root: Path
    process_id: int
    process_instance_id: str
    epoch: int
    nonce: str
    ready_record_sha256: str
    state_file_identity: _FileIdentity
    startup_lock_identity: _FileIdentity
    authority_directory_identities: tuple[tuple[str, _DirectoryIdentity], ...]


class _LiveRuntimeEpochRequest:
    """One kernel owner's request to retain the completed startup authority."""

    __slots__ = ("data_root", "owner_ref", "request_nonce")

    def __init__(self, data_root: Path, owner: object) -> None:
        self.data_root = Path(data_root).absolute()
        self.owner_ref = ref(owner)
        self.request_nonce = object()

    def owns(self, owner: object) -> bool:
        return self.owner_ref() is owner

    __copy__ = _reject_capability_copy
    __deepcopy__ = _reject_capability_copy
    __reduce__ = _reject_capability_copy
    __reduce_ex__ = _reject_capability_copy


def _live_runtime_epoch(data_root: Path) -> "_LiveRuntimeEpoch | None":
    key = _startup_gate_key(data_root)
    with _LIVE_RUNTIME_EPOCHS_GUARD:
        return _LIVE_RUNTIME_EPOCHS.get(key)


def _current_handoff_token(data_root: Path) -> _StartupHandoffToken | None:
    key = _startup_gate_key(data_root)
    with _STARTUP_READY_TOKENS_GUARD:
        token = _STARTUP_READY_TOKENS.get(key)
    if (
        token is None
        or token.process_id != os.getpid()
        or token.process_instance_id != _STARTUP_PROCESS_INSTANCE_ID
    ):
        return None
    return token


def _install_handoff_token(token: _StartupHandoffToken) -> None:
    with _STARTUP_READY_TOKENS_GUARD:
        _STARTUP_READY_TOKENS[_startup_gate_key(token.data_root)] = token


def _invalidate_handoff_token(data_root: Path) -> None:
    with _STARTUP_READY_TOKENS_GUARD:
        _STARTUP_READY_TOKENS.pop(_startup_gate_key(data_root), None)


class _StartupAuthorityLease:
    __slots__ = (
        "_active",
        "_completed",
        "_data_root",
        "_epoch",
        "_in_progress_record_sha256",
        "_lock",
        "_mutations_frozen",
        "_nonce",
        "_owner_thread",
        "_path_authority",
        "_path_authority_transferred",
        "_phase_receipts",
        "_receipt_issuer",
        "_writer_lock",
        "_binding",
    )

    def __init__(
        self,
        *,
        data_root: Path,
        epoch: int,
        in_progress_record_sha256: str,
        nonce: str,
        lock: threading.RLock,
        path_authority: _PinnedDirectoryAuthority,
        writer_lock: "_WriterFileLock",
        binding: "_StartupCoordinatorBinding",
        _capability: object,
    ) -> None:
        if _capability is not _STARTUP_GATE_CAPABILITY:
            raise StartupAuthorityError("startup authority issuer is not trusted")
        self._active = True
        self._completed = False
        self._data_root = data_root
        self._epoch = epoch
        self._in_progress_record_sha256 = in_progress_record_sha256
        self._nonce = nonce
        self._lock = lock
        self._mutations_frozen = False
        self._path_authority = path_authority
        self._phase_receipts: list[_StartupPhaseReceipt] = []
        self._receipt_issuer = object()
        self._writer_lock = writer_lock
        self._binding = binding
        self._owner_thread = threading.get_ident()
        self._path_authority_transferred = False

    def is_current_for(self, data_root: Path) -> bool:
        return bool(
            self._active
            and self._owner_thread == threading.get_ident()
            and self._data_root == Path(data_root).absolute()
            and self._writer_lock._handle is not None
            and _active_startup_leases().get(_startup_gate_key(data_root)) is self
        )

    __copy__ = _reject_capability_copy
    __deepcopy__ = _reject_capability_copy
    __reduce__ = _reject_capability_copy
    __reduce_ex__ = _reject_capability_copy


@dataclass(frozen=True, slots=True)
class _StartupMutationGrant:
    operation: str
    target_ref: str
    source_head_sha256: str

    def __post_init__(self) -> None:
        if (
            not self.operation
            or not self.target_ref
            or re.fullmatch(r"[0-9a-f]{64}", self.source_head_sha256) is None
        ):
            raise StartupAuthorityError(
                "startup mutation grant is not exactly bound"
            )


class _StartupRecoveryCapability:
    """One-shot authority for one coordinator-owned startup recovery phase."""

    __slots__ = (
        "_active",
        "_binding",
        "_binding_sha256",
        "_consumed",
        "_lease",
        "_mutation_grants",
        "_owner_thread",
        "_phase",
        "_receipt_recorded",
        "_runner",
        "_runner_ref",
        "_binding_facts_json",
        "_source_head_facts_json",
        "_source_head_sha256",
    )

    def __init__(
        self,
        *,
        binding: "_StartupCoordinatorBinding",
        lease: _StartupAuthorityLease,
        phase: str,
        binding_sha256: str,
        binding_facts_json: bytes,
        source_head_sha256: str,
        source_head_facts_json: bytes,
        mutation_grants: tuple[_StartupMutationGrant, ...],
        runner: object,
        runner_ref: str,
        _capability: object,
    ) -> None:
        if _capability is not _STARTUP_RECOVERY_CAPABILITY:
            raise StartupAuthorityError("startup recovery issuer is not trusted")
        self._active = False
        self._binding = binding
        self._binding_sha256 = binding_sha256
        self._binding_facts_json = binding_facts_json
        self._consumed = False
        self._lease = lease
        self._mutation_grants = mutation_grants
        self._owner_thread = threading.get_ident()
        self._phase = phase
        self._receipt_recorded = False
        self._runner = runner
        self._runner_ref = runner_ref
        self._source_head_facts_json = source_head_facts_json
        self._source_head_sha256 = source_head_sha256

    def is_active_for(self, data_root: Path) -> bool:
        return bool(
            self._active
            and self._consumed
            and self._owner_thread == threading.get_ident()
            and self._lease.is_current_for(data_root)
            and self._binding._data_root == Path(data_root).absolute()
            and _active_startup_recovery_capabilities().get(
                _startup_gate_key(data_root)
            )
            is self
        )

    __copy__ = _reject_capability_copy
    __deepcopy__ = _reject_capability_copy
    __reduce__ = _reject_capability_copy
    __reduce_ex__ = _reject_capability_copy


class _StartupPhaseReceipt:
    """Opaque evidence emitted only after one exact recovery runner returns."""

    __slots__ = (
        "_binding_facts_json",
        "_binding_sha256",
        "_issuer",
        "_lease",
        "_mutation_grants",
        "_ordinal",
        "_phase",
        "_previous_receipt_sha256",
        "_receipt_sha256",
        "_result_json",
        "_result_sha256",
        "_runner_ref",
        "_source_head_facts_json",
        "_source_head_sha256",
    )

    def __init__(
        self,
        *,
        lease: _StartupAuthorityLease,
        ordinal: int,
        phase: str,
        binding_sha256: str,
        binding_facts_json: bytes,
        source_head_sha256: str,
        source_head_facts_json: bytes,
        mutation_grants: tuple[_StartupMutationGrant, ...],
        runner_ref: str,
        result_json: bytes,
        result_sha256: str,
        previous_receipt_sha256: str | None,
        receipt_sha256: str,
        issuer: object,
        _capability: object,
    ) -> None:
        if _capability is not _STARTUP_PHASE_RECEIPT_CAPABILITY:
            raise StartupAuthorityError("startup phase receipt issuer is invalid")
        self._lease = lease
        self._ordinal = ordinal
        self._phase = phase
        self._binding_sha256 = binding_sha256
        self._binding_facts_json = binding_facts_json
        self._source_head_sha256 = source_head_sha256
        self._source_head_facts_json = source_head_facts_json
        self._mutation_grants = mutation_grants
        self._runner_ref = runner_ref
        self._result_json = result_json
        self._result_sha256 = result_sha256
        self._previous_receipt_sha256 = previous_receipt_sha256
        self._receipt_sha256 = receipt_sha256
        self._issuer = issuer

    __copy__ = _reject_capability_copy
    __deepcopy__ = _reject_capability_copy
    __reduce__ = _reject_capability_copy
    __reduce_ex__ = _reject_capability_copy


class _StartupHandoffAttestation:
    """Single-use coordinator proof that every startup phase was completed."""

    __slots__ = (
        "_binding",
        "_consumed",
        "_downstream_receipts_json",
        "_final_inventory_json",
        "_issued_thread",
        "_lease",
        "_phase_receipts",
        "_receipt_chain_sha256",
    )

    def __init__(
        self,
        *,
        binding: "_StartupCoordinatorBinding",
        lease: _StartupAuthorityLease,
        phase_receipts: tuple[_StartupPhaseReceipt, ...],
        final_inventory_json: bytes,
        downstream_receipts_json: bytes,
        receipt_chain_sha256: str,
        _capability: object,
    ) -> None:
        if _capability is not _STARTUP_HANDOFF_ATTESTATION_CAPABILITY:
            raise StartupAuthorityError("startup handoff attestation issuer is invalid")
        self._binding = binding
        self._consumed = False
        self._downstream_receipts_json = downstream_receipts_json
        self._final_inventory_json = final_inventory_json
        self._issued_thread = threading.get_ident()
        self._lease = lease
        self._phase_receipts = phase_receipts
        self._receipt_chain_sha256 = receipt_chain_sha256

    __copy__ = _reject_capability_copy
    __deepcopy__ = _reject_capability_copy
    __reduce__ = _reject_capability_copy
    __reduce_ex__ = _reject_capability_copy


class _StartupPipelineScope:
    """Opaque held-startup marker with no phase or handoff operations."""

    __slots__ = (
        "_active",
        "_consumed",
        "_owner_thread",
        "__weakref__",
    )

    def __init__(
        self,
        *,
        _capability: object,
    ) -> None:
        if _capability is not _STARTUP_GATE_CAPABILITY:
            raise StartupAuthorityError("startup pipeline scope issuer is invalid")
        self._active = True
        self._consumed = False
        self._owner_thread = threading.get_ident()

    def is_current(self) -> bool:
        return bool(
            self._active
            and self._owner_thread == threading.get_ident()
        )

    __copy__ = _reject_capability_copy
    __deepcopy__ = _reject_capability_copy
    __reduce__ = _reject_capability_copy
    __reduce_ex__ = _reject_capability_copy


class _StartupCoordinatorBinding:
    """Private store port held by one exact B04 coordinator instance."""

    __slots__ = (
        "_components",
        "_coordinator",
        "_data_root",
        "_gate",
        "_pipeline_runner",
    )

    def __init__(
        self,
        *,
        gate: "_StartupAuthorityGate",
        coordinator: object,
        components: tuple[object, ...],
        pipeline_runner: object,
        _capability: object,
    ) -> None:
        if _capability is not _STARTUP_COORDINATOR_BINDING_CAPABILITY:
            raise StartupAuthorityError("startup coordinator binding is not trusted")
        if type(components) is not tuple or type(pipeline_runner) is not FunctionType:
            raise StartupAuthorityError(
                "startup coordinator registration facts are invalid"
            )
        self._components = components
        self._coordinator = coordinator
        self._data_root = gate.data_root
        self._gate = gate
        self._pipeline_runner = pipeline_runner

    def _require_coordinator(
        self,
        coordinator: object,
        *,
        components: tuple[object, ...] | None = None,
        pipeline_runner: object | None = None,
    ) -> None:
        if (
            coordinator is not self._coordinator
            or (
                components is not None
                and (
                    len(components) != len(self._components)
                    or any(
                        current is not registered
                        for current, registered in zip(
                            components,
                            self._components,
                            strict=True,
                        )
                    )
                )
            )
            or (
                pipeline_runner is not None
                and pipeline_runner is not self._pipeline_runner
            )
        ):
            raise StartupAuthorityError("startup coordinator binding is foreign")

    def require(self, coordinator: object, authority: object | None) -> _StartupAuthorityLease:
        self._require_coordinator(coordinator)
        lease = self._gate.require(authority)
        if lease._binding is not self:
            raise StartupAuthorityError("startup authority belongs to another coordinator")
        return lease

    __copy__ = _reject_capability_copy
    __deepcopy__ = _reject_capability_copy
    __reduce__ = _reject_capability_copy
    __reduce_ex__ = _reject_capability_copy


class _StartupAuthorityGate:
    def __init__(
        self,
        data_root: Path,
        task_lock_root: Path,
        *,
        authority_paths: Iterable[Path] = (),
    ) -> None:
        self.data_root = Path(data_root).absolute()
        self.task_lock_root = Path(task_lock_root).absolute()
        self._extra_authority_paths = tuple(
            Path(path).absolute() for path in authority_paths
        )
        self.lock_path = self.task_lock_root / "startup-authority.lock"
        self.state_path = self.task_lock_root / "startup-authority-state.json"
        self.journal_root = self.task_lock_root / "startup-authority-journal"

    def arm_live_epoch(self, owner: object) -> _LiveRuntimeEpochRequest:
        key = _startup_gate_key(self.data_root)
        with _LIVE_RUNTIME_EPOCHS_GUARD:
            current_epoch = _LIVE_RUNTIME_EPOCHS.get(key)
            current_request = _LIVE_RUNTIME_EPOCH_REQUESTS.get(key)
            if current_epoch is not None:
                raise StartupAuthorityError(
                    "kernel live epoch is already active for this root"
                )
            if current_request is not None:
                if current_request.owns(owner):
                    return current_request
                raise StartupAuthorityError(
                    "kernel live epoch root is armed by another owner"
                )
            request = _LiveRuntimeEpochRequest(self.data_root, owner)
            _LIVE_RUNTIME_EPOCH_REQUESTS[key] = request
            return request

    def disarm_live_epoch(
        self,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> None:
        key = _startup_gate_key(self.data_root)
        with _LIVE_RUNTIME_EPOCHS_GUARD:
            if _LIVE_RUNTIME_EPOCHS.get(key) is not None:
                raise StartupAuthorityError(
                    "active kernel live epoch must be closed, not disarmed"
                )
            if (
                _LIVE_RUNTIME_EPOCH_REQUESTS.get(key) is not request
                or not request.owns(owner)
            ):
                raise StartupAuthorityError(
                    "kernel live epoch disarm owner is foreign"
                )
            _LIVE_RUNTIME_EPOCH_REQUESTS.pop(key)

    def live_epoch_is_owned(
        self,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> bool:
        epoch = _live_runtime_epoch(self.data_root)
        return bool(epoch is not None and epoch.owned_by(owner, request))

    def live_epoch_is_armed(
        self,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> bool:
        key = _startup_gate_key(self.data_root)
        with _LIVE_RUNTIME_EPOCHS_GUARD:
            return bool(
                _LIVE_RUNTIME_EPOCH_REQUESTS.get(key) is request
                and request.owns(owner)
            )

    def close_live_epoch(
        self,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> _LiveRuntimeEpochCloseOutcome:
        epoch = _live_runtime_epoch(self.data_root)
        if epoch is None:
            raise StartupAuthorityError("kernel live epoch is not active")
        return epoch.close(owner=owner, request=request)

    def _authority_paths(self) -> tuple[Path, ...]:
        paths = [self.data_root, self.task_lock_root, self.journal_root]
        for path in self._extra_authority_paths:
            if path.exists() or TaskExecutionStore._is_redirected_path(path):
                paths.append(path)
        return tuple(paths)

    def _handoff_authority_paths(self) -> tuple[Path, ...]:
        # A handoff token is shared by every same-root subsystem.  Bind the
        # common startup roots here; each subsystem still pins and verifies its
        # own extra paths for the full operation through ``_authority_paths``.
        return (self.data_root, self.task_lock_root, self.journal_root)

    @staticmethod
    def _directory_identity_snapshot(
        authority: _PinnedDirectoryAuthority,
        paths: Iterable[Path],
    ) -> tuple[tuple[str, _DirectoryIdentity], ...]:
        return tuple(
            (
                os.path.normcase(str(Path(path).absolute())),
                authority.identity_for(path),
            )
            for path in paths
        )

    @staticmethod
    def _validate_record(payload: object) -> dict[str, object]:
        if not isinstance(payload, dict):
            raise StartupAuthorityError("startup authority record is invalid")
        base_keys = {
            "schema_version",
            "transition_sequence",
            "state",
            "epoch",
            "nonce",
            "process_id",
            "process_instance_id",
            "previous_record_sha256",
        }
        if set(payload) not in {frozenset(base_keys), frozenset((*base_keys, "record_sha256"))}:
            raise StartupAuthorityError("startup authority record shape is invalid")
        state = payload.get("state")
        sequence = payload.get("transition_sequence")
        epoch = payload.get("epoch")
        nonce = payload.get("nonce")
        process_id = payload.get("process_id")
        process_instance_id = payload.get("process_instance_id")
        previous = payload.get("previous_record_sha256")
        if (
            payload.get("schema_version") != STORE_SCHEMA_VERSION
            or state not in {"uninitialized", "in_progress", "ready"}
            or type(sequence) is not int
            or int(sequence) < 1
            or type(epoch) is not int
            or int(epoch) < 0
            or not isinstance(nonce, str)
            or not nonce
            or type(process_id) is not int
            or int(process_id) < 1
            or not isinstance(process_instance_id, str)
            or not process_instance_id
            or (previous is not None and (
                not isinstance(previous, str)
                or re.fullmatch(r"[0-9a-f]{64}", previous) is None
            ))
            or (state == "uninitialized" and int(epoch) != 0)
            or (state != "uninitialized" and int(epoch) < 1)
            or (
                "record_sha256" in payload
                and (
                    not isinstance(payload["record_sha256"], str)
                    or re.fullmatch(r"[0-9a-f]{64}", payload["record_sha256"])
                    is None
                )
            )
        ):
            raise StartupAuthorityError("startup authority record is invalid")
        return payload

    def _read_state(
        self,
        *,
        required: bool = False,
        parent_authority: _PinnedDirectoryAuthority | None = None,
    ) -> dict[str, object] | None:
        try:
            present = self.state_path.exists()
        except OSError as exc:
            raise StartupAuthorityError(
                "startup authority state cannot be inspected"
            ) from exc
        if not present:
            if required:
                raise StartupAuthorityError("startup authority state is missing")
            return None
        try:
            with _PinnedRegularFileAuthority(
                self.state_path,
                max_bytes=_STARTUP_STATE_MAX_BYTES,
                parent_authority=parent_authority,
            ) as state_authority:
                encoded = state_authority.read_bytes()
            payload = json.loads(
                encoded.decode("utf-8")
            )
        except (OSError, UnicodeError, json.JSONDecodeError) as exc:
            raise StartupAuthorityError("startup authority state is corrupt") from exc
        return self._validate_record(payload)

    def _read_journal(
        self,
        *,
        parent_authority: _PinnedDirectoryAuthority | None = None,
    ) -> tuple[tuple[dict[str, object], str], ...]:
        try:
            entries = tuple(sorted(self.journal_root.iterdir(), key=lambda item: item.name))
        except OSError as exc:
            raise StartupAuthorityError(
                "startup authority journal cannot be inspected"
            ) from exc
        records: list[tuple[dict[str, object], str]] = []
        previous_sha256: str | None = None
        with ExitStack() as pinned:
            for expected_sequence, path in enumerate(entries, start=1):
                match = _STARTUP_JOURNAL_RECORD_RE.fullmatch(path.name)
                if (
                    match is None
                    or TaskExecutionStore._is_redirected_path(path)
                    or int(match.group(1)) != expected_sequence
                ):
                    raise StartupAuthorityError(
                        "startup authority journal contains a non-canonical entry"
                    )
                try:
                    authority = pinned.enter_context(
                        _PinnedRegularFileAuthority(
                            path,
                            max_bytes=_STARTUP_STATE_MAX_BYTES,
                            parent_authority=parent_authority,
                        )
                    )
                    encoded = authority.read_bytes()
                    payload = self._validate_record(
                        json.loads(encoded.decode("utf-8"))
                    )
                except (OSError, UnicodeError, json.JSONDecodeError) as exc:
                    raise StartupAuthorityError(
                        "startup authority journal record is corrupt"
                    ) from exc
                record_sha256 = hashlib.sha256(encoded).hexdigest()
                if (
                    record_sha256 != match.group(2)
                    or payload["transition_sequence"] != expected_sequence
                    or payload["previous_record_sha256"] != previous_sha256
                ):
                    raise StartupAuthorityError(
                        "startup authority journal chain is invalid"
                    )
                if records:
                    prior = records[-1][0]
                    if payload["state"] == "ready":
                        valid_transition = (
                            prior["state"] == "in_progress"
                            and payload["epoch"] == prior["epoch"]
                            and payload["nonce"] == prior["nonce"]
                            and payload["process_id"] == prior["process_id"]
                            and payload["process_instance_id"]
                            == prior["process_instance_id"]
                        )
                    else:
                        valid_transition = (
                            payload["state"] == "in_progress"
                            and payload["epoch"] == int(prior["epoch"]) + 1
                        )
                    if not valid_transition:
                        raise StartupAuthorityError(
                            "startup authority journal transition is invalid"
                        )
                elif payload["state"] != "uninitialized":
                    raise StartupAuthorityError(
                        "startup authority journal is missing its genesis record"
                    )
                records.append((payload, record_sha256))
                previous_sha256 = record_sha256
            try:
                current_names = tuple(
                    item.name
                    for item in sorted(
                        self.journal_root.iterdir(), key=lambda item: item.name
                    )
                )
            except OSError as exc:
                raise StartupAuthorityError(
                    "startup authority journal cannot be revalidated"
                ) from exc
            if current_names != tuple(item.name for item in entries):
                raise StartupAuthorityError(
                    "startup authority journal changed during inspection"
                )
        return tuple(records)

    @staticmethod
    def _state_matches_latest(
        state: dict[str, object],
        latest: tuple[dict[str, object], str],
    ) -> bool:
        record, record_sha256 = latest
        return state == {**record, "record_sha256": record_sha256}

    def _require_consistent_state(
        self,
        *,
        path_authority: _PinnedDirectoryAuthority | None = None,
    ) -> tuple[dict[str, object], str]:
        journal = self._read_journal(parent_authority=path_authority)
        if not journal:
            raise StartupAuthorityError("startup authority journal is missing")
        state = self._read_state(
            required=True,
            parent_authority=path_authority,
        )
        assert state is not None
        if not self._state_matches_latest(state, journal[-1]):
            raise StartupAuthorityError(
                "startup authority state does not match the journal head"
            )
        return journal[-1]

    def _append_record(
        self,
        *,
        prior: tuple[dict[str, object], str] | None,
        state: str,
        epoch: int,
        nonce: str,
    ) -> tuple[dict[str, object], str]:
        sequence = int(prior[0]["transition_sequence"]) + 1 if prior else 1
        payload: dict[str, object] = {
            "schema_version": STORE_SCHEMA_VERSION,
            "transition_sequence": sequence,
            "state": state,
            "epoch": epoch,
            "nonce": nonce,
            "process_id": os.getpid(),
            "process_instance_id": _STARTUP_PROCESS_INSTANCE_ID,
            "previous_record_sha256": prior[1] if prior else None,
        }
        encoded = canonical_json_bytes(payload)
        record_sha256 = hashlib.sha256(encoded).hexdigest()
        path = self.journal_root / f"{sequence:020d}-{record_sha256}.json"
        try:
            recovered = _write_pinned_regular_file(
                path,
                encoded,
                create_only=True,
            )
        except Exception as exc:
            raise StartupAuthorityError(
                "startup authority journal commit failed"
            ) from exc
        if recovered != encoded:
            raise StartupAuthorityError(
                "startup authority journal read-after-write disagrees"
            )
        return payload, record_sha256

    def _write_state(
        self,
        payload: dict[str, object],
        *,
        create_only: bool = False,
    ) -> tuple[dict[str, object], _FileIdentity]:
        try:
            recovered, identity = _write_pinned_regular_file_with_identity(
                self.state_path,
                canonical_json_bytes(payload),
                create_only=create_only,
                must_exist=not create_only,
            )
            return (
                self._validate_record(json.loads(recovered.decode("utf-8"))),
                identity,
            )
        except Exception as exc:
            raise StartupAuthorityError("startup authority state commit failed") from exc

    def _publish_state(
        self,
        record: tuple[dict[str, object], str],
        *,
        create_only: bool = False,
    ) -> _FileIdentity:
        expected = {**record[0], "record_sha256": record[1]}
        recovered, identity = self._write_state(
            expected,
            create_only=create_only,
        )
        if recovered != expected:
            raise StartupAuthorityError(
                "startup authority state read-after-write disagrees"
            )
        return identity

    def initialize_empty_root(self) -> None:
        """Create the genesis fence only before any non-gate durable file exists."""

        epoch = _live_runtime_epoch(self.data_root)
        if epoch is not None:
            with epoch.scope(self):
                return

        key = _startup_gate_key(self.data_root)
        active = _active_startup_leases().get(key)
        if active is not None:
            if not active.is_current_for(self.data_root):
                raise StartupAuthorityError(
                    "startup authority genesis cannot reuse a foreign lease"
                )
            self._require_consistent_state(
                path_authority=active._path_authority,
            )
            return
        depths = _runtime_startup_gate_depths()
        if depths.get(key, 0) > 0 or depths.get(f"fresh:{key}", 0) > 0:
            self._require_consistent_state()
            return
        crossed_handoff_epoch: _LiveRuntimeEpoch | None = None
        with _startup_gate_thread_lock(self.data_root):
            crossed_handoff_epoch = _live_runtime_epoch(self.data_root)
            if crossed_handoff_epoch is None:
                with _PinnedDirectoryAuthority(
                    (self.data_root, self.task_lock_root, self.journal_root),
                    create=True,
                ) as path_authority:
                    with _WriterFileLock(self.lock_path):
                        journal = self._read_journal(
                            parent_authority=path_authority,
                        )
                        state = self._read_state(
                            parent_authority=path_authority,
                        )
                        if journal or state is not None:
                            if (
                                not journal
                                or state is None
                                or not self._state_matches_latest(state, journal[-1])
                            ):
                                raise StartupAuthorityError(
                                    "startup authority genesis is inconsistent"
                                )
                            return
                        ignored = {
                            os.path.normcase(str(self.lock_path)),
                            os.path.normcase(str(self.state_path)),
                        }
                        for root, directory_names, file_names in os.walk(
                            self.data_root, followlinks=False
                        ):
                            root_path = Path(root)
                            for name in tuple(directory_names):
                                child = root_path / name
                                if TaskExecutionStore._is_redirected_path(child):
                                    raise StartupAuthorityError(
                                        "durable root contains a redirected directory"
                                    )
                            for name in file_names:
                                child = root_path / name
                                if os.path.normcase(str(child)) not in ignored:
                                    # An older root must be recovered explicitly;
                                    # minting a new genesis would bless rollback.
                                    return
                        genesis = self._append_record(
                            prior=None,
                            state="uninitialized",
                            epoch=0,
                            nonce=uuid4().hex,
                        )
                        self._publish_state(genesis, create_only=True)
                return
        assert crossed_handoff_epoch is not None
        with crossed_handoff_epoch.scope(self):
            return

    @contextmanager
    def startup_lease(self, binding: _StartupCoordinatorBinding):
        if (
            type(binding) is not _StartupCoordinatorBinding
            or binding._gate is not self
        ):
            raise StartupAuthorityError(
                "startup authority requires an exact B04 coordinator binding"
            )
        key = _startup_gate_key(self.data_root)
        if key in _active_startup_leases():
            raise StartupAuthorityError("startup authority cannot be nested")
        if _live_runtime_epoch(self.data_root) is not None:
            raise StartupAuthorityError(
                "startup authority cannot replace an active kernel live epoch"
            )
        lock = _startup_gate_thread_lock(self.data_root)
        path_authority = _PinnedDirectoryAuthority(
            self._authority_paths(), create=False
        )
        writer_lock = _WriterFileLock(self.lock_path)
        lease: _StartupAuthorityLease | None = None
        lock_acquired = False
        path_authority_entered = False
        writer_lock_entered = False
        primary_error: BaseException | None = None
        try:
            lock.acquire()
            lock_acquired = True
            if _live_runtime_epoch(self.data_root) is not None:
                raise StartupAuthorityError(
                    "startup authority cannot replace an active kernel live epoch"
                )
            path_authority.__enter__()
            path_authority_entered = True
            writer_lock.__enter__()
            writer_lock_entered = True
            latest = self._require_consistent_state(
                path_authority=path_authority,
            )
            epoch = int(latest[0]["epoch"]) + 1
            nonce = uuid4().hex
            _invalidate_handoff_token(self.data_root)
            in_progress = self._append_record(
                prior=latest,
                state="in_progress",
                epoch=epoch,
                nonce=nonce,
            )
            self._publish_state(in_progress)
            lease = _StartupAuthorityLease(
                data_root=self.data_root,
                epoch=epoch,
                in_progress_record_sha256=in_progress[1],
                nonce=nonce,
                lock=lock,
                path_authority=path_authority,
                writer_lock=writer_lock,
                binding=binding,
                _capability=_STARTUP_GATE_CAPABILITY,
            )
            _active_startup_leases()[key] = lease
            yield lease
        except BaseException as exc:
            primary_error = exc
            raise
        finally:
            if lease is not None:
                lease._active = False
                _active_startup_leases().pop(key, None)
            cleanup_errors: list[BaseException] = []
            if writer_lock_entered:
                try:
                    writer_lock.__exit__(None, None, None)
                except BaseException as exc:
                    cleanup_errors.append(exc)
            if path_authority_entered and not (
                lease is not None and lease._path_authority_transferred
            ):
                try:
                    path_authority.__exit__(None, None, None)
                except BaseException as exc:
                    cleanup_errors.append(exc)
            if lock_acquired:
                try:
                    lock.release()
                except BaseException as exc:
                    cleanup_errors.append(exc)
            if primary_error is not None:
                for cleanup_error in cleanup_errors:
                    primary_error.add_note(
                        f"startup authority cleanup failed: {cleanup_error}"
                    )
            elif cleanup_errors:
                cleanup_error = cleanup_errors[0]
                for later_error in cleanup_errors[1:]:
                    cleanup_error.add_note(
                        f"later startup authority cleanup failed: {later_error}"
                    )
                raise cleanup_error

    def require(self, authority: object | None) -> _StartupAuthorityLease:
        if not isinstance(authority, _StartupAuthorityLease) or not authority.is_current_for(
            self.data_root
        ):
            raise StartupAuthorityError(
                "startup recovery requires the currently held same-root authority"
            )
        return authority

    def issue_recovery_capability(
        self,
        binding: _StartupCoordinatorBinding,
        authority: object,
        *,
        phase: str,
        binding_sha256: str,
        binding_facts_json: bytes,
        source_head_sha256: str,
        source_head_facts_json: bytes,
        mutation_grants: tuple[_StartupMutationGrant, ...],
        runner: object,
        runner_ref: str,
    ) -> _StartupRecoveryCapability:
        lease = self.require(authority)
        if lease._binding is not binding or binding._gate is not self:
            raise StartupAuthorityError(
                "startup recovery authority belongs to another coordinator"
            )
        if lease._completed or lease._mutations_frozen:
            raise StartupAuthorityError(
                "startup recovery mutation authority is frozen or consumed"
            )
        if (
            not phase
            or not runner_ref
            or not callable(runner)
            or type(binding_facts_json) is not bytes
            or hashlib.sha256(binding_facts_json).hexdigest()
            != binding_sha256
            or type(source_head_facts_json) is not bytes
            or hashlib.sha256(source_head_facts_json).hexdigest()
            != source_head_sha256
            or re.fullmatch(r"[0-9a-f]{64}", binding_sha256) is None
            or re.fullmatch(r"[0-9a-f]{64}", source_head_sha256) is None
            or type(mutation_grants) is not tuple
            or len(set(mutation_grants)) != len(mutation_grants)
            or any(
                type(grant) is not _StartupMutationGrant
                for grant in mutation_grants
            )
        ):
            raise StartupAuthorityError(
                "startup recovery capability lacks its exact phase binding"
            )
        return _StartupRecoveryCapability(
            binding=binding,
            lease=lease,
            phase=phase,
            binding_sha256=binding_sha256,
            binding_facts_json=binding_facts_json,
            source_head_sha256=source_head_sha256,
            source_head_facts_json=source_head_facts_json,
            mutation_grants=mutation_grants,
            runner=runner,
            runner_ref=runner_ref,
            _capability=_STARTUP_RECOVERY_CAPABILITY,
        )

    @staticmethod
    def _validate_phase_receipts(
        lease: _StartupAuthorityLease,
    ) -> str:
        receipts = tuple(lease._phase_receipts)
        if len(receipts) != len(_STARTUP_HANDOFF_REQUIRED_PHASES):
            raise StartupAuthorityError(
                "startup handoff is missing an executed recovery phase receipt"
            )
        previous_receipt_sha256: str | None = None
        for ordinal, (expected_phase, receipt) in enumerate(
            zip(_STARTUP_HANDOFF_REQUIRED_PHASES, receipts, strict=True)
        ):
            grants = receipt._mutation_grants
            body = {
                "startup_epoch": lease._epoch,
                "startup_nonce": lease._nonce,
                "ordinal": ordinal,
                "phase": expected_phase,
                "binding_sha256": receipt._binding_sha256,
                "source_head_sha256": receipt._source_head_sha256,
                "mutation_grants": [
                    {
                        "operation": grant.operation,
                        "target_ref": grant.target_ref,
                        "source_head_sha256": grant.source_head_sha256,
                    }
                    for grant in grants
                ],
                "runner_ref": receipt._runner_ref,
                "result_sha256": receipt._result_sha256,
                "previous_receipt_sha256": previous_receipt_sha256,
            }
            if (
                type(receipt) is not _StartupPhaseReceipt
                or receipt._lease is not lease
                or receipt._issuer is not lease._receipt_issuer
                or receipt._ordinal != ordinal
                or receipt._phase != expected_phase
                or receipt._previous_receipt_sha256
                != previous_receipt_sha256
                or hashlib.sha256(receipt._binding_facts_json).hexdigest()
                != receipt._binding_sha256
                or hashlib.sha256(receipt._source_head_facts_json).hexdigest()
                != receipt._source_head_sha256
                or hashlib.sha256(receipt._result_json).hexdigest()
                != receipt._result_sha256
                or len(set(grants)) != len(grants)
                or any(type(grant) is not _StartupMutationGrant for grant in grants)
                or receipt._receipt_sha256 != canonical_sha256(body)
            ):
                raise StartupAuthorityError(
                    "startup recovery phase receipt is forged, stale, or reordered"
                )
            previous_receipt_sha256 = receipt._receipt_sha256
        return canonical_sha256(
            [receipt._receipt_sha256 for receipt in receipts]
        )

    def issue_handoff_attestation(
        self,
        binding: _StartupCoordinatorBinding,
        authority: object,
        *,
        final_inventory_json: bytes,
        downstream_receipts_json: bytes,
    ) -> _StartupHandoffAttestation:
        lease = self.require(authority)
        if lease._binding is not binding or binding._gate is not self:
            raise StartupAuthorityError(
                "startup handoff authority belongs to another coordinator"
            )
        if lease._mutations_frozen or lease._completed:
            raise StartupAuthorityError(
                "startup handoff attestation was already issued or consumed"
            )
        receipt_chain_sha256 = self._validate_phase_receipts(lease)
        try:
            inventory = json.loads(final_inventory_json.decode("utf-8"))
            downstream = json.loads(downstream_receipts_json.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise StartupAuthorityError(
                "startup handoff attestation facts are not canonical JSON"
            ) from exc
        if (
            canonical_json_bytes(inventory) != final_inventory_json
            or canonical_json_bytes(downstream) != downstream_receipts_json
            or not isinstance(inventory, list)
            or not isinstance(downstream, list)
            or tuple(
                item.get("phase") if isinstance(item, dict) else None
                for item in downstream
            )
            != (
                "open_effect_authorizations",
                "provider_attempts",
                "b09_attempts",
                "b08_sagas_and_outbox",
            )
        ):
            raise StartupAuthorityError("startup handoff attestation facts are incomplete")
        execution_ids = [
            item.get("task_execution_id")
            for item in inventory
            if isinstance(item, dict)
        ]
        previous_downstream_receipt_sha256: str | None = None
        for expected_phase, item in zip(
            (
                "open_effect_authorizations",
                "provider_attempts",
                "b09_attempts",
                "b08_sagas_and_outbox",
            ),
            downstream,
            strict=True,
        ):
            assert isinstance(item, dict)
            matching_phase_receipts = tuple(
                receipt
                for receipt in lease._phase_receipts
                if receipt._phase == expected_phase
            )
            if len(matching_phase_receipts) != 1:
                raise StartupAuthorityError(
                    "startup downstream closure receipt lacks its exact phase receipt"
                )
            try:
                source_facts = json.loads(
                    matching_phase_receipts[0]
                    ._source_head_facts_json.decode("utf-8")
                )
                phase_binding = json.loads(matching_phase_receipts[0]._binding_facts_json.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                raise StartupAuthorityError(
                    "startup downstream source authority is corrupt"
                ) from exc
            receipt_sha256 = item.get("receipt_sha256")
            body = {
                key: value
                for key, value in item.items()
                if key != "receipt_sha256"
            }
            quarantine = item.get("quarantined_obligations")
            retirement_digest = item.get("retirement_bindings_sha256")
            retiring = isinstance(phase_binding, dict) and phase_binding.get("close_previous_tasks") is True
            retired_ids = {entry.get("task_execution_id") for entry in inventory
                           if isinstance(entry, dict) and entry.get("lifecycle_state") in {
                               "cancelling", "finalizing", "terminal",
                           }}
            closed_refs = item.get("closed_obligation_refs")
            quarantine_valid = (isinstance(quarantine, list) and isinstance(closed_refs, list)
                                and isinstance(retirement_digest, str)
                                and re.fullmatch(r"[0-9a-f]{64}", retirement_digest) is not None)
            seen_quarantine = set()
            if quarantine_valid:
                for obligation in quarantine:
                    if (not isinstance(obligation, dict) or set(obligation) != {
                        "phase", "task_execution_id", "obligation_ref",
                        "source_head_transaction_sha256", "authority_sha256",
                    } or obligation.get("phase") != expected_phase
                            or obligation.get("task_execution_id") not in retired_ids
                            or not isinstance(obligation.get("obligation_ref"), str)
                            or not obligation["obligation_ref"]
                            or any(not isinstance(obligation.get(key), str)
                                   or re.fullmatch(r"[0-9a-f]{64}", obligation[key]) is None
                                   for key in ("source_head_transaction_sha256", "authority_sha256"))):
                        quarantine_valid = False
                        break
                    ref = canonical_sha256([obligation["task_execution_id"], obligation["obligation_ref"]])
                    if ref in seen_quarantine or ref in closed_refs:
                        quarantine_valid = False
                        break
                    seen_quarantine.add(ref)
            if (
                set(item)
                != {
                    "phase",
                    "data_root_sha256",
                    "execution_ids_sha256",
                    "startup_epoch",
                    "startup_nonce",
                    "task_authority_sha256",
                    "source_obligations_sha256",
                    "closed_obligation_refs",
                    "quarantined_obligations",
                    "retirement_bindings_sha256",
                    "remaining_obligations_sha256",
                    "previous_receipt_sha256",
                    "receipt_sha256",
                }
                or not quarantine_valid
                or (not retiring and (quarantine or retirement_digest != canonical_sha256([])))
                or item.get("phase") != expected_phase
                or item.get("data_root_sha256")
                != canonical_sha256(str(self.data_root))
                or item.get("execution_ids_sha256")
                != canonical_sha256(execution_ids)
                or item.get("startup_epoch") != lease._epoch
                or item.get("startup_nonce") != lease._nonce
                or item.get("task_authority_sha256")
                != (
                    source_facts.get("task_authority_sha256")
                    if isinstance(source_facts, dict)
                    else None
                )
                or item.get("previous_receipt_sha256")
                != previous_downstream_receipt_sha256
                or receipt_sha256 != canonical_sha256(body)
            ):
                raise StartupAuthorityError(
                    "startup downstream closure receipt is forged or stale"
                )
            previous_downstream_receipt_sha256 = str(receipt_sha256)
        lease._mutations_frozen = True
        return _StartupHandoffAttestation(
            binding=binding,
            lease=lease,
            phase_receipts=tuple(lease._phase_receipts),
            final_inventory_json=final_inventory_json,
            downstream_receipts_json=downstream_receipts_json,
            receipt_chain_sha256=receipt_chain_sha256,
            _capability=_STARTUP_HANDOFF_ATTESTATION_CAPABILITY,
        )

    def complete_attested_handoff(
        self,
        binding: _StartupCoordinatorBinding,
        attestation: _StartupHandoffAttestation,
    ) -> None:
        if (
            type(attestation) is not _StartupHandoffAttestation
            or attestation._binding is not binding
            or binding._gate is not self
            or attestation._consumed
            or attestation._issued_thread != threading.get_ident()
        ):
            raise StartupAuthorityError(
                "startup handoff requires a current one-shot B04 attestation"
            )
        lease = self.require(attestation._lease)
        if lease._binding is not binding or not lease._mutations_frozen:
            raise StartupAuthorityError(
                "startup handoff attestation is foreign or not frozen"
            )
        if lease._completed:
            raise StartupAuthorityError("startup authority was already consumed")
        if (
            attestation._phase_receipts != tuple(lease._phase_receipts)
            or attestation._receipt_chain_sha256
            != self._validate_phase_receipts(lease)
        ):
            raise StartupAuthorityError(
                "startup handoff attestation no longer matches its phase receipts"
            )
        latest = self._require_consistent_state(
            path_authority=lease._path_authority,
        )
        state, state_sha256 = latest
        if (
            state["state"] != "in_progress"
            or state["epoch"] != lease._epoch
            or state["nonce"] != lease._nonce
            or state_sha256 != lease._in_progress_record_sha256
        ):
            raise StartupAuthorityError("startup authority changed before handoff")
        ready = self._append_record(
            prior=latest,
            state="ready",
            epoch=lease._epoch,
            nonce=lease._nonce,
        )
        ready_state_identity = self._publish_state(ready)
        if lease._writer_lock._identity is None:
            raise StartupAuthorityError("startup lock identity is unavailable")
        token = _StartupHandoffToken(
            data_root=self.data_root,
            process_id=os.getpid(),
            process_instance_id=_STARTUP_PROCESS_INSTANCE_ID,
            epoch=lease._epoch,
            nonce=lease._nonce,
            ready_record_sha256=ready[1],
            state_file_identity=ready_state_identity,
            startup_lock_identity=lease._writer_lock._identity,
            authority_directory_identities=self._directory_identity_snapshot(
                lease._path_authority,
                self._handoff_authority_paths(),
            ),
        )
        _install_handoff_token(token)
        try:
            _activate_live_runtime_epoch(lease=lease, token=token)
        except BaseException:
            _invalidate_handoff_token(self.data_root)
            raise
        attestation._consumed = True
        lease._completed = True

    @contextmanager
    def runtime_fence(
        self,
        _b08_active=_b08_startup_root_scope_is_active,
    ):
        if _b08_active(self.data_root):
            yield
            return
        epoch = _live_runtime_epoch(self.data_root)
        if epoch is not None:
            with epoch.scope(self):
                yield
            return
        key = _startup_gate_key(self.data_root)
        active = _active_startup_leases().get(key)
        if active is not None:
            self.require(active)
            raise StartupAuthorityError(
                "ordinary canonical mutation is blocked during startup recovery"
            )
        depths = _runtime_startup_gate_depths()
        owners = _runtime_startup_gate_owners()
        fresh_key = f"fresh:{key}"
        if depths.get(fresh_key, 0) > 0:
            if owners.get(fresh_key) is self:
                yield
                return
            with _PinnedDirectoryAuthority(
                self._authority_paths(), create=False
            ):
                yield
            return
        if depths.get(key, 0) > 0:
            depths[key] += 1
            try:
                if owners.get(key) is self:
                    yield
                else:
                    with _PinnedDirectoryAuthority(
                        self._authority_paths(), create=False
                    ):
                        yield
            finally:
                if depths[key] == 1:
                    depths.pop(key, None)
                else:
                    depths[key] -= 1
            return
        lock = _startup_gate_thread_lock(self.data_root)
        crossed_handoff_epoch: _LiveRuntimeEpoch | None = None
        with lock:
            crossed_handoff_epoch = _live_runtime_epoch(self.data_root)
            if crossed_handoff_epoch is None:
                with _PinnedDirectoryAuthority(
                    self._authority_paths(), create=False
                ) as path_authority:
                    with _WriterFileLock(self.lock_path):
                        state = self._require_consistent_state(
                            path_authority=path_authority,
                        )[0]
                        if state["state"] not in {
                            "uninitialized",
                            "ready",
                        }:
                            raise StartupAuthorityError(
                                "startup recovery has not completed its durable handoff"
                            )
                        depths[key] = 1
                        owners[key] = self
                        try:
                            yield
                        finally:
                            owners.pop(key, None)
                            depths.pop(key, None)
                return
        assert crossed_handoff_epoch is not None
        with crossed_handoff_epoch.scope(self):
            yield

    @contextmanager
    def recovery_mutation_fence(
        self,
        *,
        operation: str,
        target_ref: str,
        source_head_sha256: str,
    ):
        key = _startup_gate_key(self.data_root)
        lease = _active_startup_leases().get(key)
        capability = _active_startup_recovery_capabilities().get(key)
        grant = _StartupMutationGrant(
            operation=operation,
            target_ref=target_ref,
            source_head_sha256=source_head_sha256,
        )
        if (
            lease is None
            or capability is None
            or not capability.is_active_for(self.data_root)
            or grant not in capability._mutation_grants
        ):
            raise StartupAuthorityError(
                "startup mutation is not authorized for this operation, target, and source head"
            )
        self.require(lease)
        if lease._completed or lease._mutations_frozen:
            raise StartupAuthorityError(
                "startup recovery mutation authority is frozen or consumed"
            )
        with _PinnedDirectoryAuthority(
            self._authority_paths(), create=False
        ):
            yield

    def execute_recovery(
        self,
        capability: object,
        *,
        phase: str,
        binding_sha256: str,
        binding_facts_json: bytes,
        source_head_sha256: str,
        source_head_facts_json: bytes,
        mutation_grants: tuple[_StartupMutationGrant, ...],
        runner: object,
        runner_ref: str,
    ) -> object:
        if (
            type(capability) is not _StartupRecoveryCapability
            or capability._binding._gate is not self
            or capability._phase != phase
            or capability._binding_sha256 != binding_sha256
            or capability._binding_facts_json != binding_facts_json
            or capability._source_head_sha256 != source_head_sha256
            or capability._source_head_facts_json != source_head_facts_json
            or capability._mutation_grants != mutation_grants
            or capability._runner is not runner
            or capability._runner_ref != runner_ref
            or capability._owner_thread != threading.get_ident()
            or capability._consumed
            or capability._receipt_recorded
        ):
            raise StartupAuthorityError(
                "startup recovery capability is forged, stale, or misbound"
            )
        lease = self.require(capability._lease)
        if lease._completed or lease._mutations_frozen:
            raise StartupAuthorityError(
                "startup recovery mutation authority is frozen or consumed"
            )
        ordinal = len(lease._phase_receipts)
        if (
            ordinal >= len(_STARTUP_HANDOFF_REQUIRED_PHASES)
            or phase != _STARTUP_HANDOFF_REQUIRED_PHASES[ordinal]
        ):
            raise StartupAuthorityError(
                "startup recovery phase is missing, repeated, or out of order"
            )
        key = _startup_gate_key(self.data_root)
        active = _active_startup_recovery_capabilities()
        if key in active:
            raise StartupAuthorityError(
                "startup recovery capabilities cannot be nested"
            )
        capability._consumed = True
        capability._active = True
        active[key] = capability
        try:
            result = capability._runner()
        finally:
            capability._active = False
            active.pop(key, None)
        result_json = canonical_json_bytes(_startup_receipt_json(result))
        result_sha256 = hashlib.sha256(result_json).hexdigest()
        previous_receipt_sha256 = (
            lease._phase_receipts[-1]._receipt_sha256
            if lease._phase_receipts
            else None
        )
        body = {
            "startup_epoch": lease._epoch,
            "startup_nonce": lease._nonce,
            "ordinal": ordinal,
            "phase": phase,
            "binding_sha256": binding_sha256,
            "source_head_sha256": source_head_sha256,
            "mutation_grants": [
                {
                    "operation": grant.operation,
                    "target_ref": grant.target_ref,
                    "source_head_sha256": grant.source_head_sha256,
                }
                for grant in mutation_grants
            ],
            "runner_ref": runner_ref,
            "result_sha256": result_sha256,
            "previous_receipt_sha256": previous_receipt_sha256,
        }
        receipt = _StartupPhaseReceipt(
            lease=lease,
            ordinal=ordinal,
            phase=phase,
            binding_sha256=binding_sha256,
            binding_facts_json=binding_facts_json,
            source_head_sha256=source_head_sha256,
            source_head_facts_json=source_head_facts_json,
            mutation_grants=mutation_grants,
            runner_ref=runner_ref,
            result_json=result_json,
            result_sha256=result_sha256,
            previous_receipt_sha256=previous_receipt_sha256,
            receipt_sha256=canonical_sha256(body),
            issuer=lease._receipt_issuer,
            _capability=_STARTUP_PHASE_RECEIPT_CAPABILITY,
        )
        capability._receipt_recorded = True
        lease._phase_receipts.append(receipt)
        return result

    def _verify_ready_token(
        self,
        *,
        startup_lock_identity: _FileIdentity,
        path_authority: _PinnedDirectoryAuthority,
    ) -> None:
        latest = self._require_consistent_state(
            path_authority=path_authority,
        )
        state, record_sha256 = latest
        token = _current_handoff_token(self.data_root)
        with _PinnedRegularFileAuthority(
            self.state_path,
            max_bytes=_STARTUP_STATE_MAX_BYTES,
            parent_authority=path_authority,
        ) as state_authority:
            observed_state = self._validate_record(
                json.loads(state_authority.read_bytes().decode("utf-8"))
            )
            state_identity = state_authority.identity
        if (
            state["state"] != "ready"
            or observed_state != {**state, "record_sha256": record_sha256}
            or token is None
            or token.epoch != state["epoch"]
            or token.nonce != state["nonce"]
            or token.ready_record_sha256 != record_sha256
            or token.process_id != state["process_id"]
            or token.process_instance_id != state["process_instance_id"]
            or state_identity != token.state_file_identity
            or startup_lock_identity != token.startup_lock_identity
            or self._directory_identity_snapshot(
                path_authority,
                self._handoff_authority_paths(),
            )
            != token.authority_directory_identities
        ):
            raise StartupAuthorityError(
                "fresh runtime work is blocked because this process has not completed the exact handoff"
            )

    @contextmanager
    def fresh_runtime_fence(
        self,
        _b08_active=_b08_startup_root_scope_is_active,
    ):
        if _b08_active(self.data_root):
            yield
            return
        epoch = _live_runtime_epoch(self.data_root)
        if epoch is not None:
            with epoch.scope(self):
                yield
            return
        key = _startup_gate_key(self.data_root)
        active = _active_startup_leases().get(key)
        if active is not None:
            self.require(active)
            raise StartupAuthorityError(
                "fresh runtime work is blocked until startup authority is released"
            )
        depths = _runtime_startup_gate_depths()
        owners = _runtime_startup_gate_owners()
        fresh_key = f"fresh:{key}"
        if depths.get(fresh_key, 0) > 0:
            depths[fresh_key] += 1
            try:
                if owners.get(fresh_key) is self:
                    yield
                else:
                    with _PinnedDirectoryAuthority(
                        self._authority_paths(), create=False
                    ):
                        yield
            finally:
                depths[fresh_key] -= 1
            return
        lock = _startup_gate_thread_lock(self.data_root)
        crossed_handoff_epoch: _LiveRuntimeEpoch | None = None
        with lock:
            crossed_handoff_epoch = _live_runtime_epoch(self.data_root)
            if crossed_handoff_epoch is None:
                with _PinnedDirectoryAuthority(
                    self._authority_paths(), create=False
                ) as path_authority:
                    with _WriterFileLock(self.lock_path) as writer_lock:
                        if writer_lock._identity is None:
                            raise StartupAuthorityError(
                                "startup lock identity is unavailable"
                            )
                        self._verify_ready_token(
                            startup_lock_identity=writer_lock._identity,
                            path_authority=path_authority,
                        )
                        depths[fresh_key] = 1
                        owners[fresh_key] = self
                        try:
                            yield
                        finally:
                            owners.pop(fresh_key, None)
                            depths.pop(fresh_key, None)
                return
        assert crossed_handoff_epoch is not None
        with crossed_handoff_epoch.scope(self):
            yield


def _fsync_directory(path: Path) -> None:
    if os.name == "nt":
        return
    descriptor = os.open(path, os.O_RDONLY)
    try:
        with timing_operation("store.fsync"):
            os.fsync(descriptor)
    finally:
        os.close(descriptor)


@counted("store.atomic-write")
def _atomic_write_bytes(
    path: Path,
    payload: bytes,
    *,
    fault_injector: FaultInjector | None = None,
    stage: str,
) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(
        f".{path.name}.{os.getpid()}.{threading.get_ident()}.{uuid4().hex}.tmp"
    )
    try:
        with temporary.open("xb") as handle:
            with timing_operation("store.write-flush"):
                handle.write(payload)
                handle.flush()
            with timing_operation("store.fsync"):
                os.fsync(handle.fileno())
        if fault_injector is not None:
            fault_injector(f"{stage}.before_replace", path)
        with timing_operation("store.atomic-replace"):
            os.replace(temporary, path)
        _fsync_directory(path.parent)
        if fault_injector is not None:
            fault_injector(f"{stage}.after_replace", path)
    except Exception:
        try:
            temporary.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def _atomic_write_bytes_if_changed(
    path: Path,
    payload: bytes,
    *,
    fault_injector: FaultInjector | None = None,
    stage: str,
) -> None:
    """Skip publication only when the pinned derived file exactly matches."""

    try:
        if _read_pinned_regular_file(path, max_bytes=len(payload)) == payload:
            return
    except (FileNotFoundError, LedgerCorruptionError):
        pass
    _atomic_write_bytes(
        path, payload, fault_injector=fault_injector, stage=stage
    )


_WRITER_FILE_LOCKS_GUARD = threading.Lock()
_WRITER_FILE_LOCKS: dict[str, tuple[threading.RLock, int]] = {}
_WRITER_FILE_LOCK_STATE = threading.local()


def _writer_file_lock_key(path: Path) -> str:
    return os.path.normcase(str(path.expanduser().absolute()))


def _active_writer_file_locks() -> dict[str, tuple[object, int]]:
    active = getattr(_WRITER_FILE_LOCK_STATE, "active", None)
    if active is None:
        active = {}
        _WRITER_FILE_LOCK_STATE.active = active
    return active


def _retain_writer_file_thread_lock(path: Path) -> tuple[str, threading.RLock]:
    key = _writer_file_lock_key(path)
    with _WRITER_FILE_LOCKS_GUARD:
        current = _WRITER_FILE_LOCKS.get(key)
        if current is None:
            lock = threading.RLock()
            _WRITER_FILE_LOCKS[key] = (lock, 1)
        else:
            lock = current[0]
            _WRITER_FILE_LOCKS[key] = (lock, current[1] + 1)
    return key, lock


def _release_writer_file_thread_lock_ref(
    key: str,
    lock: threading.RLock,
) -> None:
    with _WRITER_FILE_LOCKS_GUARD:
        current = _WRITER_FILE_LOCKS.get(key)
        if current is None or current[0] is not lock or current[1] < 1:
            raise StoreUnavailableError("writer thread lock registry changed")
        if current[1] == 1:
            _WRITER_FILE_LOCKS.pop(key)
        else:
            _WRITER_FILE_LOCKS[key] = (lock, current[1] - 1)


class _WriterFileLock(AbstractContextManager["_WriterFileLock"]):
    def __init__(self, path: Path, *, blocking: bool = True) -> None:
        if type(blocking) is not bool:
            raise TypeError("writer file lock blocking mode must be a bool")
        self._path = path
        self._blocking = blocking
        self._handle = None
        self._identity: _FileIdentity | None = None
        self._path_authority: _PinnedDirectoryAuthority | None = None
        self._thread_lock_key: str | None = None
        self._thread_lock: threading.RLock | None = None
        self._owns_thread_lock = False
        self._physical_owner: _WriterFileLock | None = None
        self._owns_physical_lock = False

    @counted("store.writer-lock-acquire")
    def __enter__(self) -> "_WriterFileLock":
        key, thread_lock = _retain_writer_file_thread_lock(self._path)
        self._thread_lock_key = key
        self._thread_lock = thread_lock
        active_before = getattr(_WRITER_FILE_LOCK_STATE, "active", None)
        lock_probe = profile_writer_lock_acquire_start(
            thread_lock,
            reentrant=active_before is not None and key in active_before,
        )
        try:
            # Measure only the in-process RLock wait; later buckets cover the
            # separate physical file-lock setup path.
            with timing_operation("store.writer-lock.thread-wait"):
                thread_lock.acquire()
        except BaseException as exc:
            profile_writer_lock_acquire_finish(lock_probe, acquired=False)
            self._thread_lock_key = None
            self._thread_lock = None
            try:
                _release_writer_file_thread_lock_ref(key, thread_lock)
            except BaseException as cleanup_exc:
                exc.add_note(f"writer lock registry cleanup failed: {cleanup_exc}")
            raise
        profile_writer_lock_acquire_finish(lock_probe, acquired=True)
        self._owns_thread_lock = True
        active = _active_writer_file_locks()
        existing = active.get(key)
        if existing is not None:
            owner, depth = existing
            if (
                type(owner) is not _WriterFileLock
                or owner._handle is None
                or owner._identity is None
            ):
                self._release_thread_lock()
                raise StoreUnavailableError("writer lock owner is unavailable")
            self._physical_owner = owner
            self._handle = owner._handle
            self._identity = owner._identity
            active[key] = (owner, depth + 1)
            record_timing_operation("store.writer-lock.reentrant", 0)
            return self
        self._path_authority = _PinnedDirectoryAuthority(
            (self._path.parent,), create=True
        )
        try:
            with timing_operation("store.writer-lock.physical-open-pin"):
                self._path_authority.__enter__()
                if TaskExecutionStore._is_redirected_path(self._path):
                    raise LedgerCorruptionError("writer lock is redirected")
                if os.name == "nt":
                    self._handle, _opened_identity = _open_windows_regular_file(
                        self._path,
                        desired_access=0x80000000 | 0x40000000,  # read/write
                        share_mode=(
                            0x00000001 | 0x00000002  # share read/write, never delete
                        ),
                        creation_disposition=4,  # OPEN_ALWAYS
                        flags_and_attributes=(
                            0x00000080 | 0x00200000  # NORMAL | OPEN_REPARSE_POINT
                        ),
                        descriptor_flags=os.O_RDWR | getattr(os, "O_BINARY", 0),
                        mode="r+b",
                    )
                else:
                    flags = os.O_RDWR | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0)
                    descriptor = os.open(self._path, flags, 0o600)
                    if not stat.S_ISREG(os.fstat(descriptor).st_mode):
                        os.close(descriptor)
                        raise LedgerCorruptionError("writer lock is not a regular file")
                    self._handle = os.fdopen(descriptor, "r+b", buffering=0)
                self._handle.seek(0, os.SEEK_END)
                if self._handle.tell() == 0:
                    self._handle.write(b"\0")
                    self._handle.flush()
                self._handle.seek(0)
                self._identity = _file_identity_from_descriptor(
                    self._handle.fileno()
                )
            with timing_operation("store.writer-lock.os-lock"):
                if os.name == "nt":
                    import msvcrt

                    try:
                        msvcrt.locking(
                            self._handle.fileno(),
                            msvcrt.LK_LOCK if self._blocking else msvcrt.LK_NBLCK,
                            1,
                        )
                    except OSError as exc:
                        if not self._blocking and (
                            exc.errno
                            in {
                                errno.EACCES,
                                errno.EAGAIN,
                                getattr(errno, "EDEADLK", -1),
                            }
                            or getattr(exc, "winerror", None) == 33
                        ):
                            raise StoreUnavailableError(
                                "writer file lock is already held"
                            ) from exc
                        raise
                else:
                    import fcntl

                    try:
                        fcntl.flock(
                            self._handle.fileno(),
                            fcntl.LOCK_EX
                            | (0 if self._blocking else fcntl.LOCK_NB),
                        )
                    except OSError as exc:
                        if not self._blocking and exc.errno in {
                            errno.EACCES,
                            errno.EAGAIN,
                            getattr(errno, "EDEADLK", -1),
                        }:
                            raise StoreUnavailableError(
                                "writer file lock is already held"
                            ) from exc
                        raise
            with timing_operation("store.writer-lock.identity-verify"):
                self._path_authority.verify()
                self._verify_identity()
            self._physical_owner = self
            self._owns_physical_lock = True
            active[key] = (self, 1)
            return self
        except BaseException as exc:
            cleanup_errors: list[BaseException] = []
            handle = self._handle
            self._handle = None
            self._identity = None
            if handle is not None:
                try:
                    handle.close()
                except BaseException as cleanup_exc:
                    cleanup_errors.append(cleanup_exc)
            authority = self._path_authority
            self._path_authority = None
            if authority is not None:
                try:
                    authority.__exit__(None, None, None)
                except BaseException as cleanup_exc:
                    cleanup_errors.append(cleanup_exc)
            try:
                self._release_thread_lock()
            except BaseException as cleanup_exc:
                cleanup_errors.append(cleanup_exc)
            for cleanup_exc in cleanup_errors:
                exc.add_note(f"writer lock cleanup failed: {cleanup_exc}")
            raise

    def _release_thread_lock(self) -> None:
        key = self._thread_lock_key
        lock = self._thread_lock
        owns_lock = self._owns_thread_lock
        self._thread_lock_key = None
        self._thread_lock = None
        self._owns_thread_lock = False
        if key is None or lock is None:
            return
        if owns_lock:
            profile_writer_lock_released(lock)
            lock.release()
        _release_writer_file_thread_lock_ref(key, lock)

    def _release_active_binding(self) -> None:
        key = self._thread_lock_key
        owner = self._physical_owner
        self._physical_owner = None
        self._owns_physical_lock = False
        if key is None or owner is None:
            return
        active = _active_writer_file_locks()
        current = active.get(key)
        if current is None or current[0] is not owner or current[1] < 1:
            raise StoreUnavailableError("writer lock active binding changed")
        if current[1] == 1:
            active.pop(key)
        else:
            active[key] = (owner, current[1] - 1)

    def _verify_identity(self) -> None:
        if self._handle is None or self._identity is None:
            raise StoreUnavailableError("writer lock identity is unavailable")
        path_stat = self._path.lstat()
        if TaskExecutionStore._is_redirected_path(self._path) or not stat.S_ISREG(
            path_stat.st_mode
        ):
            raise LedgerCorruptionError("writer lock identity changed or redirected")
        current = _file_identity_from_descriptor(self._handle.fileno())
        if (
            current.volume_or_device != self._identity.volume_or_device
            or current.file_id != self._identity.file_id
            or (
                os.name != "nt"
                and (
                    path_stat.st_dev != current.volume_or_device
                    or path_stat.st_ino != current.file_id
                )
            )
        ):
            raise LedgerCorruptionError("writer lock identity changed")

    def _detach_for_live_epoch(self) -> "_DetachedWriterFileLock":
        """Transfer the held OS lock without retaining a thread-owned RLock."""

        key = self._thread_lock_key
        owner = self._physical_owner
        handle = self._handle
        identity = self._identity
        authority = self._path_authority
        active = _active_writer_file_locks()
        current = active.get(key) if key is not None else None
        if (
            not self._owns_physical_lock
            or owner is not self
            or handle is None
            or identity is None
            or authority is None
            or current != (self, 1)
        ):
            raise StartupAuthorityError(
                "startup writer lock cannot transfer a nested or foreign owner"
            )
        self._verify_identity()
        active.pop(key)
        self._handle = None
        self._identity = None
        self._path_authority = None
        self._physical_owner = None
        self._owns_physical_lock = False
        try:
            self._release_thread_lock()
        except BaseException:
            # The OS lock remains owned by the detached handle. Returning no
            # capability is safer than pretending the transfer completed.
            try:
                handle.close()
            finally:
                authority.__exit__(None, None, None)
            raise
        return _DetachedWriterFileLock(
            path=self._path,
            handle=handle,
            identity=identity,
            path_authority=authority,
        )

    def __exit__(self, exc_type, exc_value, traceback) -> None:
        if self._physical_owner is None:
            self._release_thread_lock()
            return
        if not self._owns_physical_lock:
            verification_error: Exception | None = None
            release_errors: list[BaseException] = []
            try:
                self._verify_identity()
            except Exception as exc:
                verification_error = exc
            self._handle = None
            self._identity = None
            try:
                self._release_active_binding()
            except BaseException as exc:
                release_errors.append(exc)
            try:
                self._release_thread_lock()
            except BaseException as exc:
                release_errors.append(exc)
            if release_errors:
                raise release_errors[0]
            if verification_error is not None and exc_type is None:
                raise verification_error
            return
        verification_error: Exception | None = None
        cleanup_errors: list[BaseException] = []
        handle = self._handle
        if handle is not None:
            try:
                self._verify_identity()
            except Exception as exc:
                verification_error = exc
            positioned = False
            try:
                handle.seek(0)
                positioned = True
            except BaseException as exc:
                cleanup_errors.append(exc)
            if positioned:
                try:
                    if os.name == "nt":
                        import msvcrt

                        msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
                    else:
                        import fcntl

                        fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
                except BaseException as exc:
                    cleanup_errors.append(exc)
            try:
                handle.close()
            except BaseException as exc:
                cleanup_errors.append(exc)
        self._handle = None
        self._identity = None
        authority = self._path_authority
        self._path_authority = None
        if authority is not None:
            try:
                authority.__exit__(None, None, None)
            except BaseException as exc:
                cleanup_errors.append(exc)
        try:
            self._release_active_binding()
        except BaseException as exc:
            cleanup_errors.append(exc)
        try:
            self._release_thread_lock()
        except BaseException as exc:
            cleanup_errors.append(exc)
        if cleanup_errors:
            raise cleanup_errors[0]
        if verification_error is not None and exc_type is None:
            raise verification_error


class _DetachedWriterFileLock:
    """Thread-neutral owner of the startup byte lock for one live epoch."""

    __slots__ = ("_handle", "_identity", "_path", "_path_authority")

    def __init__(
        self,
        *,
        path: Path,
        handle: object,
        identity: _FileIdentity,
        path_authority: _PinnedDirectoryAuthority,
    ) -> None:
        self._path = path
        self._handle = handle
        self._identity = identity
        self._path_authority = path_authority

    @property
    def is_held(self) -> bool:
        return self._handle is not None and self._identity is not None

    def _verify_identity(self) -> None:
        handle = self._handle
        identity = self._identity
        if handle is None or identity is None:
            raise StoreUnavailableError("live epoch writer lock is unavailable")
        path_stat = self._path.lstat()
        current = _file_identity_from_descriptor(handle.fileno())
        if (
            TaskExecutionStore._is_redirected_path(self._path)
            or not stat.S_ISREG(path_stat.st_mode)
            or current.volume_or_device != identity.volume_or_device
            or current.file_id != identity.file_id
            or (
                os.name != "nt"
                and (
                    path_stat.st_dev != current.volume_or_device
                    or path_stat.st_ino != current.file_id
                )
            )
        ):
            raise LedgerCorruptionError("live epoch writer lock identity changed")

    def verify_live_epoch_hold(self) -> None:
        authority = self._path_authority
        if authority is None:
            raise StoreUnavailableError(
                "live epoch writer path authority is unavailable"
            )
        self._verify_identity()
        authority.verify_live_epoch_hold()

    def close(self) -> None:
        handle = self._handle
        authority = self._path_authority
        if handle is None:
            return
        errors: list[BaseException] = []
        try:
            self._verify_identity()
        except BaseException as exc:
            errors.append(exc)
        try:
            handle.seek(0)
            if os.name == "nt":
                import msvcrt

                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
            else:
                import fcntl

                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
        except BaseException as exc:
            errors.append(exc)
        try:
            handle.close()
        except BaseException as exc:
            errors.append(exc)
        self._handle = None
        self._identity = None
        self._path_authority = None
        if authority is not None:
            try:
                authority._release_live_epoch_hold()
            except BaseException as exc:
                errors.append(exc)
        if errors:
            raise errors[0]


@dataclass(frozen=True, slots=True)
class _LiveLedgerKey:
    """One immutable ledger identity inside a live kernel epoch."""

    root: str
    ledger_id: str
    ledger_kind: str


@dataclass(slots=True)
class _LiveLedgerState:
    """Verified immutable prefix reused only while its epoch owns the root."""

    lock: threading.RLock = field(default_factory=threading.RLock)
    transactions: tuple[LedgerTransaction, ...] | None = None
    head: LedgerHead | None = None
    valid: bool = False
    idempotency_transactions: dict[str, LedgerTransaction] = field(default_factory=dict)
    event_ids: set[str] = field(default_factory=set)
    projections: dict[tuple[str, object], object] = field(default_factory=dict)

    def snapshot(self) -> tuple[tuple[LedgerTransaction, ...], LedgerHead] | None:
        with self.lock:
            if not self.valid or self.transactions is None or self.head is None:
                return None
            return self.transactions, self.head

    def invalidate(self) -> None:
        with self.lock:
            self.valid = False
            self.transactions = None
            self.head = None
            # Active writers may still own references to the accepted prefix.
            self.idempotency_transactions = {}
            self.event_ids = set()
            self.projections = {}

    def suspend(self) -> None:
        """Hide the old head during publication without discarding its accepted prefix."""
        with self.lock:
            self.valid = False

    def remember(
        self,
        transactions: tuple[LedgerTransaction, ...],
        head: LedgerHead,
    ) -> bool:
        """Install a verified prefix without allowing a late reader to rewind it."""

        with self.lock:
            current = self.head
            if current is not None:
                if head.sequence < current.sequence:
                    return False
                if head.sequence == current.sequence:
                    if (
                        head.transaction_sha256 != current.transaction_sha256
                        or head.generation != current.generation
                    ):
                        # Two claimed heads at one sequence are not safely
                        # interchangeable.  Force the next access through its
                        # cold recovery path rather than selecting one here.
                        self.invalidate()
                        return False
                    self.valid = True
                    return True
            prefix_length = len(self.transactions) if self.transactions is not None else 0
            extends_prefix = bool(
                self.transactions is not None
                and prefix_length <= len(transactions)
                and (not prefix_length or transactions[prefix_length - 1] is self.transactions[-1])
            )
            if not extends_prefix:
                self.idempotency_transactions = {}
                self.event_ids = set()
                self.projections.clear()
                prefix_length = 0
                record_probe_metric("store.ledger-index-build", units=len(transactions))
            for transaction in transactions[prefix_length:]:
                self.idempotency_transactions[transaction.idempotency_key] = transaction
                self.event_ids.update(event.event_id for event in transaction.events)
            self.transactions = transactions
            self.head = head
            self.valid = True
            return True


@dataclass(slots=True)
class _LiveTaskValue:
    value: object
    immutable: bool


class _LiveProjectionValue:
    """One monotonic projection, not a cache of every historical task head."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._sequence = 0
        self._head: str | None = None
        self._value: object | None = None

    def project(
        self, *, sequence: int, head: str,
        builder: Callable[[object | None], object],
    ) -> object:
        with self._lock:
            if sequence == self._sequence and head == self._head:
                return self._value
            previous = self._value if sequence > self._sequence else None
        # A builder may read another projection or artifact. Never hold a
        # projection lock while entering the task writer/read authority.
        value = builder(previous)
        with self._lock:
            if sequence == self._sequence and head == self._head:
                return self._value
            if sequence > self._sequence:
                self._sequence, self._head, self._value = sequence, head, value
        return value


class _LiveRuntimeEpoch:
    """One kernel-owned runtime authority retained from the startup handoff."""

    __slots__ = (
        "_active_operations",
        "_artifact_bytes",
        "_artifact_retained_bytes",
        "_task_artifact_retained_bytes",
        "_closing",
        "_condition",
        "_data_root",
        "_ledger_states",
        "_root_values",
        "_owner_request",
        "_path_authority",
        "_poisoned",
        "_runtime_authorities",
        "_runtime_authority_lock",
        "_state_lock",
        "_startup_lock",
        "_task_values",
        "_task_revisions",
        "_retired_tasks",
        "_token",
    )

    def __init__(
        self,
        *,
        request: _LiveRuntimeEpochRequest,
        token: _StartupHandoffToken,
        path_authority: _PinnedDirectoryAuthority,
        startup_lock: _DetachedWriterFileLock,
    ) -> None:
        if (
            request.data_root != token.data_root
            or request.owner_ref() is None
            or not startup_lock.is_held
        ):
            raise StartupAuthorityError("kernel live epoch authority is incomplete")
        self._data_root = token.data_root
        self._owner_request = request
        self._token = token
        self._path_authority = path_authority
        self._startup_lock = startup_lock
        self._condition = threading.Condition(threading.Lock())
        self._state_lock = threading.RLock()
        self._ledger_states: dict[_LiveLedgerKey, _LiveLedgerState] = {}
        self._root_values: dict[tuple[str, object], object] = {}
        self._artifact_bytes: dict[tuple[str, str, str, str, int], bytes] = {}
        self._artifact_retained_bytes = 0
        self._task_artifact_retained_bytes: dict[str, int] = {}
        self._task_values: dict[tuple[str, str, object], _LiveTaskValue] = {}
        self._task_revisions: dict[str, int] = {}
        self._retired_tasks: set[str] = set()
        self._runtime_authority_lock = threading.RLock()
        self._runtime_authorities: dict[str, _PinnedDirectoryAuthority] = {}
        self._active_operations = 0
        self._closing = False
        self._poisoned = False

    @property
    def is_available(self) -> bool:
        with self._condition:
            return bool(
                not self._closing
                and not self._poisoned
                and self._owner_request.owner_ref() is not None
                and self._startup_lock.is_held
            )

    def _matches_owner(
        self,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> bool:
        return bool(
            request is self._owner_request
            and request.owns(owner)
            and self._token.process_id == os.getpid()
            and self._token.process_instance_id == _STARTUP_PROCESS_INSTANCE_ID
        )

    def owned_by(
        self,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> bool:
        return bool(self.is_available and self._matches_owner(owner, request))

    @staticmethod
    def _thread_depths() -> dict[str, int]:
        depths = getattr(_LIVE_RUNTIME_EPOCH_LOCAL, "depths", None)
        if depths is None:
            depths = {}
            _LIVE_RUNTIME_EPOCH_LOCAL.depths = depths
        return depths

    @staticmethod
    def _ledger_key(
        *,
        ledger_root: Path,
        ledger_id: str,
        ledger_kind: str,
    ) -> _LiveLedgerKey:
        return _LiveLedgerKey(
            root=os.path.normcase(str(Path(ledger_root).expanduser().absolute())),
            ledger_id=ledger_id,
            ledger_kind=ledger_kind,
        )

    def ledger_state(
        self,
        *,
        ledger_root: Path,
        ledger_id: str,
        ledger_kind: str,
    ) -> _LiveLedgerState | None:
        if not self.is_available:
            return None
        key = self._ledger_key(
            ledger_root=ledger_root,
            ledger_id=ledger_id,
            ledger_kind=ledger_kind,
        )
        with self._state_lock:
            if not self.is_available or (
                ledger_kind == "task" and ledger_id in self._retired_tasks
            ):
                return None
            state = self._ledger_states.get(key)
            if state is None:
                state = _LiveLedgerState()
                self._ledger_states[key] = state
            return state

    def root_value(self, namespace: str, key: object, builder: Callable[[], object]) -> object:
        if not self.is_available:
            return builder()
        with self._state_lock:
            value = self._root_values.get((namespace, key), _LIVE_CACHE_MISS)
        if value is not _LIVE_CACHE_MISS:
            return value
        value = builder()
        with self._state_lock:
            if self.is_available:
                return self._root_values.setdefault((namespace, key), value)
        return value

    def invalidate_ledger(
        self,
        *,
        ledger_root: Path,
        ledger_id: str,
        ledger_kind: str,
    ) -> None:
        key = self._ledger_key(
            ledger_root=ledger_root,
            ledger_id=ledger_id,
            ledger_kind=ledger_kind,
        )
        with self._state_lock:
            state = self._ledger_states.pop(key, None)
        if state is not None:
            state.invalidate()

    @staticmethod
    def _artifact_key(
        execution_id: str,
        artifact: ArtifactRef,
    ) -> tuple[str, str, str, str, int]:
        return (
            execution_id,
            artifact.artifact_ref,
            artifact.sha256,
            artifact.media_type,
            artifact.size_bytes,
        )

    def cached_artifact(
        self,
        execution_id: str,
        artifact: ArtifactRef,
    ) -> bytes | None:
        if not self.is_available:
            return None
        with self._state_lock:
            if execution_id in self._retired_tasks:
                return None
            return self._artifact_bytes.get(self._artifact_key(execution_id, artifact))

    def remember_artifact(
        self,
        execution_id: str,
        artifact: ArtifactRef,
        content: bytes,
        *,
        revision: int,
    ) -> None:
        if not self.is_available:
            return
        with self._state_lock:
            if self.is_available and execution_id not in self._retired_tasks and self._task_revisions.get(execution_id, 0) == revision:
                key = self._artifact_key(execution_id, artifact)
                previous = self._artifact_bytes.get(key)
                delta = len(content) - (0 if previous is None else len(previous))
                self._artifact_bytes[key] = content
                self._artifact_retained_bytes += delta
                self._task_artifact_retained_bytes[execution_id] = self._task_artifact_retained_bytes.get(execution_id, 0) + delta

    def _drop_artifact(self, key: tuple[str, str, str, str, int]) -> None:
        content = self._artifact_bytes.pop(key, None)
        if content is not None:
            self._artifact_retained_bytes -= len(content)
            remaining = self._task_artifact_retained_bytes[key[0]] - len(content)
            if remaining:
                self._task_artifact_retained_bytes[key[0]] = remaining
            else:
                self._task_artifact_retained_bytes.pop(key[0], None)

    def cache_retention(self, execution_id: str | None = None) -> dict[str, int]:
        """Exact cached artifact bytes, not an estimate of Python object heap size."""
        with self._state_lock:
            if execution_id is None:
                return {
                    "artifact_entries": len(self._artifact_bytes),
                    "artifact_retained_bytes": self._artifact_retained_bytes,
                    "task_value_entries": len(self._task_values),
                }
            return {
                "artifact_entries": sum(key[0] == execution_id for key in self._artifact_bytes),
                "artifact_retained_bytes": self._task_artifact_retained_bytes.get(execution_id, 0),
                "task_value_entries": sum(key[0] == execution_id for key in self._task_values),
            }

    def prune_task_caches(
        self, execution_id: str, *, namespaces: tuple[str, ...] = (),
        retained_artifacts: tuple[ArtifactRef, ...] = (),
        artifact_media_types: tuple[str, ...] = (),
    ) -> None:
        """Release obsolete cache ownership; active callers and durable artifacts survive."""
        retained = {self._artifact_key(execution_id, item) for item in retained_artifacts}
        with self._state_lock:
            self._task_revisions[execution_id] = self._task_revisions.get(execution_id, 0) + 1
            for key in tuple(self._task_values):
                if key[0] == execution_id and key[1] in namespaces:
                    self._task_values.pop(key, None)
            for key in tuple(self._artifact_bytes):
                if key[0] == execution_id and key[3] in artifact_media_types and key not in retained:
                    self._drop_artifact(key)

    def task_revision(self, execution_id: str) -> int:
        with self._state_lock:
            return self._task_revisions.get(execution_id, 0)

    def invalidate_artifact(
        self,
        execution_id: str,
        artifact: ArtifactRef,
    ) -> None:
        with self._state_lock:
            self._task_revisions[execution_id] = self._task_revisions.get(execution_id, 0) + 1
            self._drop_artifact(self._artifact_key(execution_id, artifact))

    def cached_task_value(
        self,
        execution_id: str,
        namespace: str,
        key: object,
    ) -> object:
        if not self.is_available:
            return _LIVE_CACHE_MISS
        with self._state_lock:
            if execution_id in self._retired_tasks:
                return _LIVE_CACHE_MISS
            value = self._task_values.get((execution_id, namespace, key))
            return _LIVE_CACHE_MISS if value is None else value.value

    def remember_task_value(
        self,
        execution_id: str,
        namespace: str,
        key: object,
        value: object,
        *,
        immutable: bool,
        replace_namespace: bool,
        revision: int,
    ) -> object:
        if not self.is_available:
            return value
        with self._state_lock:
            if not self.is_available or execution_id in self._retired_tasks or self._task_revisions.get(execution_id, 0) != revision:
                return value
            cached = self._task_values.get((execution_id, namespace, key))
            if cached is not None:
                return cached.value
            if replace_namespace:
                for candidate in tuple(self._task_values):
                    if (
                        candidate[0] == execution_id
                        and candidate[1] == namespace
                    ):
                        self._task_values.pop(candidate, None)
            self._task_values[(execution_id, namespace, key)] = _LiveTaskValue(
                value=value,
                immutable=immutable,
            )
            return value

    def invalidate_task_values(
        self,
        execution_id: str,
        *,
        include_immutable: bool,
    ) -> None:
        with self._state_lock:
            self._task_revisions[execution_id] = self._task_revisions.get(execution_id, 0) + 1
            for key, value in tuple(self._task_values.items()):
                if key[0] != execution_id:
                    continue
                if include_immutable or not value.immutable:
                    self._task_values.pop(key, None)
            if include_immutable:
                self._retired_tasks.add(execution_id)
                for key in tuple(self._ledger_states):
                    if key.ledger_kind == "task" and key.ledger_id == execution_id:
                        self._ledger_states.pop(key).invalidate()
                for key in tuple(self._artifact_bytes):
                    if key[0] == execution_id:
                        self._drop_artifact(key)

    def invalidate_task_namespace(self, execution_id: str, namespace: str) -> None:
        with self._state_lock:
            self._task_revisions[execution_id] = self._task_revisions.get(execution_id, 0) + 1
            for key in tuple(self._task_values):
                if key[:2] == (execution_id, namespace):
                    self._task_values.pop(key, None)

    def _retain_runtime_authorities(
        self,
        paths: tuple[Path, ...],
    ) -> None:
        """Retain static subsystem roots for this epoch, never task/item roots."""

        normalized = {}
        for path in paths:
            path = Path(path).expanduser().absolute()
            key = os.path.normcase(str(path))
            if self._path_authority._identity_for_key(key) is None:
                normalized[key] = path
        if not normalized:
            return
        with self._runtime_authority_lock:
            missing = {
                key: path
                for key, path in normalized.items()
                if key not in self._runtime_authorities
            }
            if missing:
                authority = _PinnedDirectoryAuthority(
                    tuple(missing.values()),
                    create=False,
                    borrow_live_epoch=False,
                )
                authority.__enter__()
                if not self.is_available:
                    authority._release_live_epoch_hold()
                    raise StartupAuthorityError("kernel live epoch is closing")
                for key in missing:
                    self._runtime_authorities[key] = authority

    def _borrow_runtime_authorities(
        self,
        paths: tuple[Path, ...],
    ) -> tuple[_PinnedDirectoryAuthority, ...] | None:
        """Borrow static ancestors, leaving dynamic suffixes locally owned."""

        if not self.is_available:
            return None
        with self._runtime_authority_lock:
            available = (self._path_authority, *tuple({
                id(item): item
                for item in self._runtime_authorities.values()
            }.values()))
            ancestor_keys = []
            for path in paths:
                if not path.is_relative_to(self._data_root):
                    return None
                ancestor_keys.append({
                    os.path.normcase(str(parent)) for parent in (path, *path.parents)
                })
            requested_keys = set().union(*ancestor_keys)
            covered_keys: set[str] = set()
            selected = []
            for candidate in available:
                matches = requested_keys.intersection(candidate._held_identity_keys())
                if matches:
                    selected.append(candidate)
                    covered_keys.update(matches)
            if any(keys.isdisjoint(covered_keys) for keys in ancestor_keys):
                return None
        return tuple(selected)

    def _release_runtime_authorities(self) -> None:
        with self._runtime_authority_lock:
            authorities = tuple({id(item): item for item in self._runtime_authorities.values()}.values())
            self._runtime_authorities.clear()
        errors: list[BaseException] = []
        for authority in reversed(authorities):
            try:
                authority._release_live_epoch_hold()
            except BaseException as exc:
                errors.append(exc)
        if errors:
            raise errors[0]

    @contextmanager
    def scope(self, gate: "_StartupAuthorityGate"):
        if gate.data_root != self._data_root:
            raise StartupAuthorityError("kernel live epoch root changed")
        key = _startup_gate_key(self._data_root)
        depths = self._thread_depths()
        outermost = depths.get(key, 0) == 0
        if outermost:
            with self._condition:
                if self._closing or self._owner_request.owner_ref() is None:
                    raise StartupAuthorityError("kernel live epoch is closing")
                self._active_operations += 1
            try:
                self._startup_lock._verify_identity()
                self._path_authority.verify_live_epoch_hold()
            except BaseException:
                with self._condition:
                    self._active_operations -= 1
                    self._condition.notify_all()
                raise
        try:
            depths[key] = depths.get(key, 0) + 1
        except BaseException:
            if outermost:
                with self._condition:
                    self._active_operations -= 1
                    self._condition.notify_all()
            raise
        body_failed = False
        try:
            self._retain_runtime_authorities(gate._authority_paths())
            yield
        except BaseException:
            body_failed = True
            raise
        finally:
            next_depth = depths[key] - 1
            if next_depth:
                depths[key] = next_depth
            else:
                depths.pop(key, None)
                verification_error: BaseException | None = None
                try:
                    self._startup_lock._verify_identity()
                    self._path_authority.verify_live_epoch_hold()
                except BaseException as exc:
                    verification_error = exc
                with self._condition:
                    self._active_operations -= 1
                    self._condition.notify_all()
                if verification_error is not None and not body_failed:
                    raise verification_error

    def close(
        self,
        *,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> _LiveRuntimeEpochCloseOutcome:
        if not self._matches_owner(owner, request):
            raise StartupAuthorityError("kernel live epoch close owner is foreign")
        key = _startup_gate_key(self._data_root)
        if self._thread_depths().get(key, 0) > 0:
            raise StartupAuthorityError(
                "kernel live epoch cannot close inside a runtime operation"
            )
        with self._condition:
            if self._poisoned:
                raise _LiveRuntimeEpochCloseError(
                    _LiveRuntimeEpochCloseOutcome.POISONED_RELEASE_UNCERTAIN,
                    "kernel live epoch release is poisoned",
                )
            if self._closing:
                raise _LiveRuntimeEpochCloseError(
                    _LiveRuntimeEpochCloseOutcome.RETRYABLE_PRECHECK_FAILURE,
                    "kernel live epoch close is already in progress",
                )
            self._closing = True
            while self._active_operations:
                self._condition.wait()

        try:
            with _LIVE_RUNTIME_EPOCHS_GUARD:
                with _STARTUP_READY_TOKENS_GUARD:
                    if (
                        _LIVE_RUNTIME_EPOCHS.get(key) is not self
                        or _LIVE_RUNTIME_EPOCH_REQUESTS.get(key) is not request
                        or _STARTUP_READY_TOKENS.get(key) is not self._token
                    ):
                        raise StartupAuthorityError(
                            "kernel live epoch close registry changed"
                        )
            self._startup_lock.verify_live_epoch_hold()
            self._path_authority.verify_live_epoch_hold()
        except BaseException as exc:
            with self._condition:
                self._closing = False
                self._condition.notify_all()
            raise _LiveRuntimeEpochCloseError(
                _LiveRuntimeEpochCloseOutcome.RETRYABLE_PRECHECK_FAILURE,
                "kernel live epoch close preflight failed",
            ) from exc

        with self._state_lock:
            self._ledger_states.clear()
            self._root_values.clear()
            self._artifact_bytes.clear()
            self._artifact_retained_bytes = 0
            self._task_artifact_retained_bytes.clear()
            self._task_values.clear()
            self._task_revisions.clear()
            self._retired_tasks.clear()
        errors: list[BaseException] = []
        try:
            self._release_runtime_authorities()
        except BaseException as exc:
            errors.append(exc)
        if not errors:
            try:
                self._path_authority._release_live_epoch_hold()
            except BaseException as exc:
                errors.append(exc)
        if not errors:
            try:
                # Release the cross-process startup writer only after every
                # directory authority protected by this epoch closed cleanly.
                self._startup_lock.close()
            except BaseException as exc:
                errors.append(exc)

        if errors:
            with self._condition:
                self._poisoned = True
            with _LIVE_RUNTIME_EPOCHS_GUARD:
                # The live registry guard is always outermost. Fresh work
                # observes either the poisoned epoch or the retired token,
                # never a no-epoch/still-ready intermediate state.
                with _STARTUP_READY_TOKENS_GUARD:
                    if _LIVE_RUNTIME_EPOCHS.get(key) is None:
                        # The physical release is uncertain, so retain an
                        # in-process poison fence even if the registry was lost.
                        _LIVE_RUNTIME_EPOCHS[key] = self
                    if _LIVE_RUNTIME_EPOCH_REQUESTS.get(key) is request:
                        _LIVE_RUNTIME_EPOCH_REQUESTS.pop(key, None)
                    if _STARTUP_READY_TOKENS.get(key) is self._token:
                        _STARTUP_READY_TOKENS.pop(key, None)
            close_error = _LiveRuntimeEpochCloseError(
                _LiveRuntimeEpochCloseOutcome.POISONED_RELEASE_UNCERTAIN,
                "kernel live epoch physical release is uncertain",
            )
            for error in errors[1:]:
                close_error.add_note(f"additional live epoch release failure: {error}")
            raise close_error from errors[0]

        registry_uncertain = False
        with _LIVE_RUNTIME_EPOCHS_GUARD:
            # Keep this lock order aligned with the preflight and poison
            # retirement above: live registry, then handoff token registry.
            with _STARTUP_READY_TOKENS_GUARD:
                if (
                    _LIVE_RUNTIME_EPOCHS.get(key) is not self
                    or _LIVE_RUNTIME_EPOCH_REQUESTS.get(key) is not request
                    or _STARTUP_READY_TOKENS.get(key) is not self._token
                ):
                    registry_uncertain = True
                    if _LIVE_RUNTIME_EPOCHS.get(key) is None:
                        _LIVE_RUNTIME_EPOCHS[key] = self
                    if _LIVE_RUNTIME_EPOCH_REQUESTS.get(key) is request:
                        _LIVE_RUNTIME_EPOCH_REQUESTS.pop(key, None)
                    if _STARTUP_READY_TOKENS.get(key) is self._token:
                        _STARTUP_READY_TOKENS.pop(key, None)
                else:
                    _LIVE_RUNTIME_EPOCHS.pop(key, None)
                    _LIVE_RUNTIME_EPOCH_REQUESTS.pop(key, None)
                    _STARTUP_READY_TOKENS.pop(key, None)
        if registry_uncertain:
            with self._condition:
                self._poisoned = True
            raise _LiveRuntimeEpochCloseError(
                _LiveRuntimeEpochCloseOutcome.POISONED_RELEASE_UNCERTAIN,
                "kernel live epoch close registry cleanup is uncertain",
            )
        return _LiveRuntimeEpochCloseOutcome.CLOSED


def _activate_live_runtime_epoch(
    *,
    lease: _StartupAuthorityLease,
    token: _StartupHandoffToken,
) -> _LiveRuntimeEpoch | None:
    key = _startup_gate_key(lease._data_root)
    with _LIVE_RUNTIME_EPOCHS_GUARD:
        request = _LIVE_RUNTIME_EPOCH_REQUESTS.get(key)
        if request is None:
            return None
        if (
            request.owner_ref() is None
            or key in _LIVE_RUNTIME_EPOCHS
            or lease._path_authority_transferred
        ):
            raise StartupAuthorityError("kernel live epoch owner is unavailable")
        detached = lease._writer_lock._detach_for_live_epoch()
        try:
            epoch = _LiveRuntimeEpoch(
                request=request,
                token=token,
                path_authority=lease._path_authority,
                startup_lock=detached,
            )
        except BaseException:
            detached.close()
            raise
        lease._path_authority_transferred = True
        _LIVE_RUNTIME_EPOCHS[key] = epoch
        return epoch


def _active_live_epoch_for_root(
    trusted_runtime_root: Path | str | None,
) -> _LiveRuntimeEpoch | None:
    if trusted_runtime_root is None:
        return None
    epoch = _live_runtime_epoch(Path(trusted_runtime_root).expanduser().absolute())
    return epoch if epoch is not None and epoch.is_available else None


def _borrow_live_epoch_directory_authorities(
    paths: tuple[Path, ...],
) -> tuple[_PinnedDirectoryAuthority, ...] | None:
    """Borrow only already-retained static roots from an active epoch."""

    if not paths:
        return ()
    with _LIVE_RUNTIME_EPOCHS_GUARD:
        epochs = tuple(_LIVE_RUNTIME_EPOCHS.values())
    for epoch in epochs:
        borrowed = epoch._borrow_runtime_authorities(paths)
        if borrowed is not None:
            return borrowed
    return None


def _invalidate_live_ledger_state_for_root(
    trusted_runtime_root: Path | str | None,
    *,
    ledger_root: Path,
    ledger_id: str,
    ledger_kind: str,
) -> None:
    epoch = _active_live_epoch_for_root(trusted_runtime_root)
    if epoch is not None:
        epoch.invalidate_ledger(
            ledger_root=ledger_root,
            ledger_id=ledger_id,
            ledger_kind=ledger_kind,
        )


class ImmutableJsonLedger:
    """Single-writer immutable JSON transaction ledger with a rebuildable head."""

    def __init__(
        self,
        root: Path | str,
        *,
        ledger_id: str,
        ledger_kind: str,
        max_transaction_bytes: int = DEFAULT_MAX_TRANSACTION_BYTES,
        require_valid_head_for_tail_repair: bool = False,
        fault_injector: FaultInjector | None = None,
        writer_lock_path: Path | None = None,
        trusted_runtime_root: Path | str | None = None,
    ) -> None:
        self.root = Path(root)
        self.ledger_id = ledger_id
        self.ledger_kind = ledger_kind
        self.max_transaction_bytes = max_transaction_bytes
        self.require_valid_head_for_tail_repair = require_valid_head_for_tail_repair
        self.fault_injector = fault_injector
        self.ledger_root = self.root / "ledger"
        self.head_path = self.root / "head.json"
        self.lock_path = writer_lock_path or self.root / ".writer.lock"
        self.tail_quarantine_root = self.root / "quarantine_tail"
        self._thread_lock = threading.RLock()
        self._trusted_runtime_root = (
            Path(trusted_runtime_root).expanduser().absolute()
            if trusted_runtime_root is not None
            else None
        )

    def _empty_head(self, *, at_unix_ms: int = 0) -> LedgerHead:
        return LedgerHead(
            schema_version=STORE_SCHEMA_VERSION,
            ledger_id=self.ledger_id,
            ledger_kind=self.ledger_kind,
            sequence=0,
            transaction_sha256=None,
            generation=0,
            updated_at_unix_ms=at_unix_ms,
        )

    def _live_state(self) -> _LiveLedgerState | None:
        epoch = _active_live_epoch_for_root(self._trusted_runtime_root)
        if epoch is None:
            return None
        return epoch.ledger_state(
            ledger_root=self.root,
            ledger_id=self.ledger_id,
            ledger_kind=self.ledger_kind,
        )

    def _try_live_transactions(self) -> tuple[LedgerTransaction, ...] | None:
        state = self._live_state()
        if state is None:
            return None
        snapshot = state.snapshot()
        return None if snapshot is None else snapshot[0]

    def _try_live_head(self) -> LedgerHead | None:
        state = self._live_state()
        if state is None:
            return None
        snapshot = state.snapshot()
        return None if snapshot is None else snapshot[1]

    def _invalidate_live_state(self) -> None:
        _invalidate_live_ledger_state_for_root(
            self._trusted_runtime_root,
            ledger_root=self.root,
            ledger_id=self.ledger_id,
            ledger_kind=self.ledger_kind,
        )

    def _suspend_live_state(self) -> None:
        state = self._live_state()
        if state is not None:
            state.suspend()

    def _transaction_indexes(self, transactions: tuple[LedgerTransaction, ...]):
        """Writer-owned indexes for exactly the already accepted prefix."""
        state = self._live_state()
        if state is not None:
            with state.lock:
                if state.transactions is transactions and state.head is not None:
                    return state.idempotency_transactions, state.event_ids
        record_probe_metric("store.ledger-index-build", units=len(transactions))
        return (
            {transaction.idempotency_key: transaction for transaction in transactions},
            {event.event_id for transaction in transactions for event in transaction.events},
        )

    def _project_live_value(
        self, namespace: str, lineage: object, *,
        transactions: tuple[LedgerTransaction, ...],
        builder: Callable[[object | None], object],
    ) -> object:
        """One projector owned by the complete ledger identity, not by a task."""
        state = self._live_state()
        if state is None:
            return builder(None)
        with state.lock:
            if not state.valid or state.transactions is not transactions:
                cell = None
            else:
                key = (namespace, lineage)
                cell = state.projections.get(key)
                if cell is None:
                    cell = _LiveProjectionValue()
                    state.projections[key] = cell
        if cell is None:
            return builder(None)
        head = transactions[-1] if transactions else None
        return cell.project(
            sequence=head.sequence if head is not None else 0,
            head=head.transaction_sha256 if head is not None else "",
            builder=builder,
        )

    def _remember_live_transactions(
        self,
        report: RecoveryReport,
        transactions: tuple[LedgerTransaction, ...],
    ) -> bool:
        """Publish only a clean, fully verified recovery into the live epoch."""

        if (
            report.disposition is not RecoveryDisposition.CLEAN
            or report.quarantined_tail_files
        ):
            return False
        head = report.recovered_head
        last = transactions[-1] if transactions else None
        if (
            head.sequence != len(transactions)
            or head.transaction_sha256
            != (last.transaction_sha256 if last is not None else None)
            or head.generation != (last.generation if last is not None else 0)
        ):
            return False
        state = self._live_state()
        return False if state is None else state.remember(transactions, head)

    def _remember_live_append(
        self,
        transactions: tuple[LedgerTransaction, ...],
    ) -> None:
        last = transactions[-1] if transactions else None
        head = LedgerHead(
            schema_version=STORE_SCHEMA_VERSION,
            ledger_id=self.ledger_id,
            ledger_kind=self.ledger_kind,
            sequence=(last.sequence if last is not None else 0),
            transaction_sha256=(
                last.transaction_sha256 if last is not None else None
            ),
            generation=(last.generation if last is not None else 0),
            updated_at_unix_ms=(
                last.committed_at_unix_ms if last is not None else 0
            ),
        )
        state = self._live_state()
        if state is not None:
            state.remember(transactions, head)

    def _cached_recovery_report(
        self,
        head: LedgerHead,
    ) -> RecoveryReport:
        return RecoveryReport(
            schema_version=STORE_SCHEMA_VERSION,
            ledger_id=self.ledger_id,
            disposition=RecoveryDisposition.CLEAN,
            previous_head_sequence=head.sequence,
            recovered_head=head,
            adopted_orphan_sequences=(),
            quarantined_tail_files=(),
        )

    def _recover_live_or_disk_locked(
        self,
        *,
        apply_repairs: bool = True,
        ledger_authority: _PinnedDirectoryAuthority | None = None,
    ) -> tuple[RecoveryReport, tuple[LedgerTransaction, ...]]:
        cached = self._live_state()
        snapshot = cached.snapshot() if cached is not None else None
        if snapshot is not None:
            transactions, head = snapshot
            return self._cached_recovery_report(head), transactions
        report, transactions = self._recover_locked(
            apply_repairs=apply_repairs,
            ledger_authority=ledger_authority,
        )
        self._remember_live_transactions(report, transactions)
        return report, transactions

    def _recover_readonly(
        self, *, ledger_authority: _PinnedDirectoryAuthority,
    ) -> tuple[RecoveryReport, tuple[LedgerTransaction, ...]]:
        # The live epoch already excludes other processes. Share the writer's
        # in-process lock for a cold read without creating any lock files.
        if self._live_state() is None:
            return self._recover_locked(apply_repairs=False, ledger_authority=ledger_authority)
        key, lock = _retain_writer_file_thread_lock(self.lock_path)
        try:
            with lock:
                return self._recover_live_or_disk_locked(
                    apply_repairs=False, ledger_authority=ledger_authority,
                )
        finally:
            _release_writer_file_thread_lock_ref(key, lock)

    def _write_head(self, head: LedgerHead) -> None:
        try:
            _atomic_write_bytes(
                self.head_path,
                canonical_json_bytes(head),
                fault_injector=self.fault_injector,
                stage="head",
            )
        except Exception as exc:
            raise StoreUnavailableError() from exc

    def _prepare_empty_ledger_locked(self) -> None:
        if self.ledger_root.exists() or self.head_path.exists():
            return
        self.ledger_root.mkdir(parents=True, exist_ok=False)
        self._write_head(self._empty_head())

    def _read_head_projection(
        self,
        *,
        parent_authority: _PinnedDirectoryAuthority | None = None,
    ) -> LedgerHead | None:
        if not self.head_path.exists():
            return None
        try:
            with _PinnedRegularFileAuthority(
                self.head_path,
                max_bytes=self.max_transaction_bytes,
                parent_authority=parent_authority,
            ) as authority:
                head = LedgerHead.model_validate_json(authority.read_bytes())
                authority.verify()
            if head.ledger_id != self.ledger_id or head.ledger_kind != self.ledger_kind:
                raise ValueError("head ledger identity does not match")
            return head
        except (OSError, ValueError, TypeError, ValidationError):
            return None

    def _quarantine_tail_file(self, path: Path) -> str:
        self.tail_quarantine_root.mkdir(parents=True, exist_ok=True)
        target = self.tail_quarantine_root / path.name
        suffix = 0
        while target.exists():
            suffix += 1
            target = self.tail_quarantine_root / f"{path.name}.{suffix}"
        try:
            os.replace(path, target)
            _fsync_directory(self.tail_quarantine_root)
        except OSError as exc:
            raise StoreUnavailableError("failed to quarantine a torn tail") from exc
        return target.name

    def _parse_transaction(
        self,
        path: Path,
        *,
        parent_authority: _PinnedDirectoryAuthority | None = None,
    ) -> LedgerTransaction:
        with _PinnedRegularFileAuthority(
            path,
            max_bytes=self.max_transaction_bytes,
            parent_authority=parent_authority,
        ) as authority:
            with probe_operation("store.ledger-transaction-read"):
                payload = authority.read_bytes()
            record_probe_metric(
                "store.ledger-transaction-bytes",
                units=len(payload),
            )
            with probe_operation("store.ledger-transaction-parse"):
                transaction = self._validate_transaction_payload(path, payload)
            with probe_operation("store.ledger-transaction-verify"):
                authority.verify()
            return transaction

    def _validate_transaction_payload(
        self,
        path: Path,
        payload: bytes,
    ) -> LedgerTransaction:
        transaction = LedgerTransaction.model_validate_json(payload)
        match = _TRANSACTION_FILE_RE.fullmatch(path.name)
        if match is None:
            raise ValueError("transaction filename is not canonical")
        file_sequence = int(match.group(1))
        file_digest = match.group(2)
        if transaction.sequence != file_sequence:
            raise ValueError("transaction filename sequence does not match")
        if transaction.transaction_sha256 != file_digest:
            raise ValueError("transaction filename digest does not match")
        if (
            transaction.ledger_id != self.ledger_id
            or transaction.ledger_kind != self.ledger_kind
        ):
            raise ValueError("transaction ledger identity does not match")
        return transaction

    def _recover_locked(
        self,
        *,
        apply_repairs: bool = True,
        ledger_authority: _PinnedDirectoryAuthority | None = None,
    ) -> tuple[RecoveryReport, tuple[LedgerTransaction, ...]]:
        head_file_present = self.head_path.exists()
        projected_head = self._read_head_projection(
            parent_authority=ledger_authority,
        )
        head_projection_invalid = head_file_present and projected_head is None
        previous_head_sequence = (
            projected_head.sequence if projected_head is not None else 0
        )
        candidates: dict[int, list[Path]] = {}
        malformed: list[Path] = []
        ledger_root_present = self.ledger_root.is_dir()
        if ledger_root_present:
            for path in sorted(self.ledger_root.iterdir()):
                if not path.is_file() or path.name.startswith("."):
                    continue
                match = _TRANSACTION_FILE_RE.fullmatch(path.name)
                if match is None:
                    malformed.append(path)
                    continue
                candidates.setdefault(int(match.group(1)), []).append(path)

        if any(len(paths) != 1 for paths in candidates.values()):
            raise LedgerCorruptionError("ambiguous transaction fork")

        max_sequence = max(candidates, default=0)
        transactions: list[LedgerTransaction] = []
        tail_quarantined: list[str] = []
        idempotency_keys: set[str] = set()
        event_ids: set[str] = set()
        previous_digest: str | None = None
        previous_generation = 0

        if ledger_root_present and ledger_authority is not None:
            ledger_authority.identity_for(self.ledger_root)
        authority_context = (
            nullcontext(ledger_authority)
            if ledger_root_present and ledger_authority is not None
            else (
                _PinnedDirectoryAuthority((self.ledger_root,), create=False)
                if ledger_root_present
                else nullcontext(None)
            )
        )
        with authority_context as ledger_authority:
            for sequence in range(1, max_sequence + 1):
                paths = candidates.get(sequence)
                if not paths:
                    raise LedgerCorruptionError(
                        f"ledger fact gap before transaction sequence {sequence + 1}"
                    )
                path = paths[0]
                try:
                    transaction = self._parse_transaction(
                        path,
                        parent_authority=ledger_authority,
                    )
                    if transaction.previous_transaction_sha256 != previous_digest:
                        raise ValueError("transaction digest chain is broken")
                    if (
                        not previous_generation
                        <= transaction.generation
                        <= previous_generation + 1
                    ):
                        raise ValueError("transaction generation is not monotonic")
                    if transaction.idempotency_key in idempotency_keys:
                        raise ValueError(
                            "idempotency key is duplicated in canonical ledger"
                        )
                    transaction_event_ids = {
                        event.event_id for event in transaction.events
                    }
                    if transaction_event_ids & event_ids:
                        raise ValueError("event ID is duplicated in canonical ledger")
                except (OSError, ValueError, TypeError, ValidationError) as exc:
                    is_tail = sequence == max_sequence
                    was_committed = (
                        projected_head is not None
                        and sequence <= projected_head.sequence
                    )
                    cannot_prove_unpublished = (
                        self.require_valid_head_for_tail_repair
                        and projected_head is None
                    )
                    if not is_tail or was_committed or cannot_prove_unpublished:
                        raise LedgerCorruptionError(
                            f"canonical transaction {sequence} is corrupt"
                        ) from exc
                    tail_quarantined.append(
                        self._quarantine_tail_file(path)
                        if apply_repairs
                        else path.name
                    )
                    break
                transactions.append(transaction)
                idempotency_keys.add(transaction.idempotency_key)
                event_ids.update(event.event_id for event in transaction.events)
                previous_digest = transaction.transaction_sha256
                previous_generation = transaction.generation

        # Non-canonical files cannot be ordered into the fact chain. Never move
        # one out of the way when a valid head claims an otherwise missing fact,
        # or when a strict allocator ledger has lost its publication fence.
        if malformed and (
            (projected_head is not None and projected_head.sequence > len(transactions))
            or (self.require_valid_head_for_tail_repair and projected_head is None)
        ):
            raise LedgerCorruptionError(
                "non-canonical file may contain a committed fact"
            )
        for path in malformed:
            tail_quarantined.append(
                self._quarantine_tail_file(path) if apply_repairs else path.name
            )

        recovered_sequence = len(transactions)
        if projected_head is not None and projected_head.sequence > recovered_sequence:
            raise LedgerCorruptionError("head advances beyond available durable facts")

        projected_head_matches = False
        if projected_head is not None:
            if projected_head.sequence == 0:
                projected_head_matches = projected_head.generation == 0
            elif projected_head.sequence <= recovered_sequence:
                projected = transactions[projected_head.sequence - 1]
                projected_head_matches = (
                    projected_head.transaction_sha256 == projected.transaction_sha256
                    and projected_head.generation == projected.generation
                )

        last = transactions[-1] if transactions else None
        recovered_head = LedgerHead(
            schema_version=STORE_SCHEMA_VERSION,
            ledger_id=self.ledger_id,
            ledger_kind=self.ledger_kind,
            sequence=recovered_sequence,
            transaction_sha256=(last.transaction_sha256 if last is not None else None),
            generation=(last.generation if last is not None else 0),
            updated_at_unix_ms=(last.committed_at_unix_ms if last is not None else 0),
        )

        adopted = (
            tuple(range(previous_head_sequence + 1, recovered_sequence + 1))
            if projected_head is not None
            and projected_head_matches
            and recovered_sequence > previous_head_sequence
            else ()
        )
        needs_head_write = (ledger_root_present or head_file_present) and (
            projected_head is None
            or not projected_head_matches
            or projected_head.sequence != recovered_sequence
            or bool(tail_quarantined)
        )
        if needs_head_write and apply_repairs:
            self._write_head(recovered_head)

        if tail_quarantined:
            disposition = RecoveryDisposition.TAIL_REPAIRED
        elif head_projection_invalid or (
            projected_head is None and recovered_sequence > 0
        ):
            disposition = RecoveryDisposition.HEAD_REBUILT
        elif adopted:
            disposition = RecoveryDisposition.ORPHAN_ADOPTED
        elif projected_head is None or not projected_head_matches:
            disposition = RecoveryDisposition.HEAD_REBUILT
        else:
            disposition = RecoveryDisposition.CLEAN

        return (
            RecoveryReport(
                schema_version=STORE_SCHEMA_VERSION,
                ledger_id=self.ledger_id,
                disposition=disposition,
                previous_head_sequence=previous_head_sequence,
                recovered_head=recovered_head,
                adopted_orphan_sequences=adopted,
                quarantined_tail_files=tuple(tail_quarantined),
            ),
            tuple(transactions),
        )

    def recover(self) -> RecoveryReport:
        self._invalidate_live_state()
        with self._thread_lock, _WriterFileLock(self.lock_path):
            report, _transactions = self._recover_locked()
            self._remember_live_transactions(report, _transactions)
            return report

    def read_transactions(self) -> tuple[LedgerTransaction, ...]:
        cached = self._try_live_transactions()
        if cached is not None:
            record_timing_operation("store.live-ledger-hit", 0)
            record_probe_metric(
                "store.live-ledger-hit",
                units=len(cached),
            )
            return cached
        with self._thread_lock, _WriterFileLock(self.lock_path):
            self._prepare_empty_ledger_locked()
            _report, transactions = self._recover_live_or_disk_locked()
            return transactions

    def load_head(self) -> LedgerHead:
        cached = self._try_live_head()
        if cached is not None:
            record_timing_operation("store.live-ledger-head-hit", 0)
            return cached
        with self._thread_lock, _WriterFileLock(self.lock_path):
            report, _transactions = self._recover_live_or_disk_locked()
            return report.recovered_head

    def commit(
        self,
        events: Iterable[LedgerEvent],
        *,
        expected_sequence: int,
        expected_generation: int,
        idempotency_key: str,
        committed_at_unix_ms: int | None = None,
        new_generation: int | None = None,
    ) -> LedgerTransaction:
        event_tuple = tuple(events)
        if not event_tuple:
            raise ValueError("a ledger transaction requires at least one event")
        if self.ledger_kind == "task":
            raise LedgerConflictError(
                "task ledgers are writable only through TaskExecutionStore"
            )
        committed_at = (
            _now_ms() if committed_at_unix_ms is None else committed_at_unix_ms
        )

        with self._thread_lock, _WriterFileLock(self.lock_path):
            _report, transactions = self._recover_live_or_disk_locked()
            try:
                transaction = self._commit_locked(
                    event_tuple,
                    transactions=transactions,
                    expected_sequence=expected_sequence,
                    expected_generation=expected_generation,
                    idempotency_key=idempotency_key,
                    committed_at_unix_ms=committed_at,
                    new_generation=new_generation,
                )
            except BaseException:
                self._invalidate_live_state()
                raise
            if transaction.sequence <= len(transactions):
                self._remember_live_append(transactions)
            else:
                self._remember_live_append((*transactions, transaction))
            return transaction

    def _commit_locked(
        self,
        event_tuple: tuple[LedgerEvent, ...],
        *,
        transactions: tuple[LedgerTransaction, ...],
        expected_sequence: int,
        expected_generation: int,
        idempotency_key: str,
        committed_at_unix_ms: int,
        new_generation: int | None,
    ) -> LedgerTransaction:
        prepared_events = _prepare_ledger_events(event_tuple)
        idempotency_transactions, event_ids = self._transaction_indexes(transactions)
        existing = idempotency_transactions.get(idempotency_key)
        if existing is not None:
            if existing.idempotency_payload_sha256 != prepared_events.idempotency_payload_sha256:
                raise IdempotencyConflictError()
            return existing

        head = transactions[-1] if transactions else None
        current_sequence = head.sequence if head is not None else 0
        current_generation = head.generation if head is not None else 0
        if expected_sequence != current_sequence:
            raise LedgerConflictError("expected ledger sequence is stale")
        if expected_generation != current_generation:
            raise LedgerConflictError("expected ledger generation is stale")
        resulting_generation = (
            current_generation if new_generation is None else new_generation
        )
        if not current_generation <= resulting_generation <= current_generation + 1:
            raise LedgerConflictError("ledger generation must remain or advance by one")

        if any(event.event_id in event_ids for event in event_tuple):
            raise LedgerConflictError("event ID is duplicated in canonical ledger")
        prepared = _prepare_ledger_transaction(
            prepared_events=prepared_events,
            ledger_id=self.ledger_id,
            ledger_kind=self.ledger_kind,
            sequence=current_sequence + 1,
            previous_transaction_sha256=(
                head.transaction_sha256 if head is not None else None
            ),
            generation=resulting_generation,
            idempotency_key=idempotency_key,
            committed_at_unix_ms=committed_at_unix_ms,
        )
        return self._publish_prevalidated_transaction_locked(
            prepared.transaction, prepared=prepared,
        )

    @counted("store.ledger-publish")
    def _publish_prevalidated_transaction_locked(
        self,
        transaction: LedgerTransaction,
        *,
        prepared=None,
    ) -> LedgerTransaction:
        """Publish one already-validated canonical transaction."""

        if (
            transaction.ledger_id != self.ledger_id
            or transaction.ledger_kind != self.ledger_kind
        ):
            raise LedgerConflictError("prevalidated transaction ledger is foreign")
        if prepared is not None and prepared.transaction is not transaction:
            raise LedgerConflictError("prepared transaction material is foreign")
        encoded = transaction.encoded() if prepared is None else prepared.encoded
        if len(encoded) > self.max_transaction_bytes:
            raise StoreError("ledger transaction exceeds the configured bound")
        transaction_path = self.ledger_root / (
            f"{transaction.sequence:020d}-{transaction.transaction_sha256}.json"
        )
        if transaction_path.exists():
            raise LedgerConflictError(
                "prevalidated transaction path is already occupied"
            )
        # Readers must wait for publication, but a successful append keeps the
        # accepted prefix and its indexes. An uncertain write invalidates them.
        self._suspend_live_state()
        try:
            _atomic_write_bytes(
                transaction_path,
                encoded,
                fault_injector=self.fault_injector,
                stage="transaction",
            )
        except LedgerConflictError:
            raise
        except Exception as exc:
            raise StoreUnavailableError(
                "prevalidated transaction publication failed"
            ) from exc
        try:
            self._write_head(
                LedgerHead(
                    schema_version=STORE_SCHEMA_VERSION,
                    ledger_id=self.ledger_id,
                    ledger_kind=self.ledger_kind,
                    sequence=transaction.sequence,
                    transaction_sha256=transaction.transaction_sha256,
                    generation=transaction.generation,
                    updated_at_unix_ms=transaction.committed_at_unix_ms,
                )
            )
        except Exception as exc:
            raise StoreUnavailableError(
                "prevalidated transaction head publication failed"
            ) from exc
        return transaction


_B03_SEALED_SECRET_MEDIA_TYPE = "application/vnd.yichen.b03-sealed-secret.v1"


def _build_b03_sealed_secret_port_broker():
    lock = threading.RLock()
    ports_by_store: WeakKeyDictionary[
        object,
        WeakKeyDictionary[object, object],
    ] = WeakKeyDictionary()
    issued_ports: WeakSet[object] = WeakSet()
    pending: dict[int, tuple[object, object, object]] = {}

    def bind(store: object, kernel: object):
        from ..kernel import WorkbenchV2ProductionKernel, _kernel_is_issued

        if (
            type(store) is not TaskExecutionStore
            or type(kernel) is not WorkbenchV2ProductionKernel
            or not _kernel_is_issued(kernel)
            or kernel.task_store is not store
        ):
            raise SealedSecretAuthorityError(
                "sealed secret authority requires the issued same-root kernel"
            )
        with lock:
            by_owner = ports_by_store.get(kernel.task_store)
            if by_owner is None:
                by_owner = WeakKeyDictionary()
                ports_by_store[kernel.task_store] = by_owner
            existing = by_owner.get(kernel)
            if existing is not None:
                return existing
            if by_owner:
                raise SealedSecretAuthorityError(
                    "sealed secret authority is already owned by another kernel"
                )
            ticket = object()
            pending[id(ticket)] = (ticket, store, kernel)
            try:
                port = _B03SealedSecretPort(
                    store=store,
                    owner=kernel,
                    _ticket=ticket,
                )
            finally:
                pending.pop(id(ticket), None)
            by_owner[kernel] = port
            issued_ports.add(port)
            return port

    def consume(ticket: object, store: object, owner: object) -> bool:
        with lock:
            record = pending.pop(id(ticket), None)
        return bool(
            record is not None
            and record[0] is ticket
            and record[1] is store
            and record[2] is owner
        )

    def verify(store: object, port: object) -> None:
        from ..kernel import _kernel_is_issued

        if type(store) is not TaskExecutionStore or type(port) is not _B03SealedSecretPort:
            raise SealedSecretAuthorityError("sealed secret port type is invalid")
        owner = port._owner_ref()
        with lock:
            by_owner = ports_by_store.get(store)
            exact = by_owner.get(owner) if by_owner is not None else None
        if (
            port._store is not store
            or port not in issued_ports
            or owner is None
            or not _kernel_is_issued(owner)
            or getattr(owner, "task_store", None) is not store
            or exact is not port
        ):
            raise SealedSecretAuthorityError(
                "sealed secret port lost its exact kernel binding"
            )

    def revoke(store: object, owner: object, port: object) -> None:
        """Remove one exact activation-only secret authority."""

        if type(store) is not TaskExecutionStore or type(port) is not _B03SealedSecretPort:
            raise SealedSecretAuthorityError("sealed secret revoke target is invalid")
        with lock:
            by_owner = ports_by_store.get(store)
            exact = by_owner.get(owner) if by_owner is not None else None
            if (
                exact is not port
                or port not in issued_ports
                or port._store is not store
                or port._owner_ref() is not owner
            ):
                raise SealedSecretAuthorityError(
                    "sealed secret revoke requires the exact store, owner, and port"
                )
            by_owner.pop(owner, None)
            issued_ports.discard(port)
            if not by_owner:
                ports_by_store.pop(store, None)

    def is_bound(store: object, owner: object, port: object) -> bool:
        with lock:
            by_owner = ports_by_store.get(store)
            exact = by_owner.get(owner) if by_owner is not None else None
            return bool(exact is port and port in issued_ports)

    return bind, verify, revoke, is_bound, consume


(
    _bind_b03_sealed_secret_port,
    _verify_b03_sealed_secret_port,
    _revoke_b03_sealed_secret_port,
    _b03_sealed_secret_port_is_bound,
    _consume_b03_sealed_secret_port_ticket,
) = _build_b03_sealed_secret_port_broker()
del _build_b03_sealed_secret_port_broker


@dataclass(frozen=True, slots=True)
class _B03SealedSecretRef:
    execution_id: str
    namespace: str
    secret_ref: str
    secret_sha256: str
    size_bytes: int

    def __post_init__(self) -> None:
        if (
            not self.execution_id
            or not re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,95}", self.namespace)
            or not re.fullmatch(r"b03-sealed-secret:[0-9a-f]{64}", self.secret_ref)
            or not re.fullmatch(r"[0-9a-f]{64}", self.secret_sha256)
            or not 16 <= self.size_bytes <= 4_096
        ):
            raise SealedSecretAuthorityError("sealed secret reference is invalid")


class _B03SealedSecretPort:
    """Kernel-bound port for Task-local secrets outside the public artifact API."""

    __slots__ = ("_owner_ref", "_sealed", "_store_ref", "__weakref__")

    def __init__(
        self,
        *,
        store: "TaskExecutionStore",
        owner: object,
        _ticket: object,
        _consume=_consume_b03_sealed_secret_port_ticket,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        if (
            not _consume(_ticket, store, owner)
            or type(store) is not TaskExecutionStore
        ):
            raise SealedSecretAuthorityError("sealed secret port issuer is invalid")
        self._store_ref = ref(store)
        self._owner_ref = ref(owner)
        object.__setattr__(self, "_sealed", True)

    @property
    def _store(self) -> "TaskExecutionStore":
        store = self._store_ref()
        if type(store) is not TaskExecutionStore:
            raise SealedSecretAuthorityError("sealed secret store is unavailable")
        return store

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise SealedSecretAuthorityError("sealed secret port is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("sealed secret port cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("sealed secret port cannot be copied")

    def __reduce__(self):
        raise TypeError("sealed secret port cannot be serialized")

    @staticmethod
    def _validate_request(execution_id: str, namespace: str, size_bytes: int) -> None:
        if (
            not execution_id
            or not re.fullmatch(r"[a-z0-9][a-z0-9._-]{0,95}", namespace)
            or not 16 <= size_bytes <= 4_096
        ):
            raise SealedSecretAuthorityError("sealed secret request is invalid")

    def _path(self, execution_id: str, namespace: str) -> Path:
        namespace_sha256 = hashlib.sha256(
            canonical_json_bytes([execution_id, namespace])
        ).hexdigest()
        return (
            self._store.task_path(execution_id)
            / ".sealed_secrets"
            / f"{namespace_sha256}.sealed"
        )

    def _decode(
        self,
        *,
        execution_id: str,
        namespace: str,
        payload: bytes,
    ) -> tuple[_B03SealedSecretRef, bytes]:
        try:
            values = json.loads(payload.decode("utf-8"))
            if type(values) is not dict:
                raise ValueError("sealed payload is not an object")
            record_sha256 = values.pop("record_sha256")
            if canonical_sha256(values) != record_sha256:
                raise ValueError("sealed payload digest changed")
            secret = base64.b64decode(values["secret_base64"], validate=True)
            reference = _B03SealedSecretRef(
                execution_id=str(values["execution_id"]),
                namespace=str(values["namespace"]),
                secret_ref=str(values["secret_ref"]),
                secret_sha256=str(values["secret_sha256"]),
                size_bytes=int(values["size_bytes"]),
            )
        except (KeyError, TypeError, ValueError, UnicodeError) as exc:
            raise SealedSecretAuthorityError("sealed secret record is corrupt") from exc
        if (
            reference.execution_id != execution_id
            or reference.namespace != namespace
            or len(secret) != reference.size_bytes
            or hashlib.sha256(secret).hexdigest() != reference.secret_sha256
        ):
            raise SealedSecretAuthorityError("sealed secret record is foreign or corrupt")
        return reference, secret

    def get_or_create(
        self,
        *,
        execution_id: str,
        namespace: str,
        size_bytes: int,
    ) -> tuple[_B03SealedSecretRef, bytes]:
        self._store._verify_b03_sealed_secret_port(self)
        self._validate_request(execution_id, namespace, size_bytes)
        path = self._path(execution_id, namespace)
        try:
            with (
                self._store._startup_runtime_fence(),
                _WriterFileLock(self._store._task_lock_path(execution_id)),
            ):
                self._store._load_live_ledger_locked(execution_id)
                with _PinnedDirectoryAuthority((path.parent,), create=True) as authority:
                    if path.exists():
                        with _PinnedRegularFileAuthority(
                            path,
                            max_bytes=16_384,
                        ) as file_authority:
                            reference, secret = self._decode(
                                execution_id=execution_id,
                                namespace=namespace,
                                payload=file_authority.read_bytes(),
                            )
                            file_authority.verify()
                        if reference.size_bytes != size_bytes:
                            raise SealedSecretAuthorityError(
                                "sealed secret namespace was rebound to another size"
                            )
                        authority.verify()
                        return reference, secret
                    secret = os.urandom(size_bytes)
                    secret_sha256 = hashlib.sha256(secret).hexdigest()
                    reference = _B03SealedSecretRef(
                        execution_id=execution_id,
                        namespace=namespace,
                        secret_ref=(
                            "b03-sealed-secret:"
                            + hashlib.sha256(
                                canonical_json_bytes(
                                    [execution_id, namespace, uuid4().hex]
                                )
                            ).hexdigest()
                        ),
                        secret_sha256=secret_sha256,
                        size_bytes=size_bytes,
                    )
                    values = {
                        "schema_version": "1.0",
                        "execution_id": execution_id,
                        "namespace": namespace,
                        "secret_ref": reference.secret_ref,
                        "secret_sha256": secret_sha256,
                        "size_bytes": size_bytes,
                        "secret_base64": base64.b64encode(secret).decode("ascii"),
                    }
                    _atomic_write_bytes(
                        path,
                        canonical_json_bytes(
                            {**values, "record_sha256": canonical_sha256(values)}
                        ),
                        fault_injector=self._store.fault_injector,
                        stage="sealed_secret",
                    )
                    authority.verify()
                    return reference, secret
        except SealedSecretAuthorityError:
            raise
        except (LedgerCorruptionError, StoreUnavailableError):
            raise
        except Exception as exc:
            raise SealedSecretAuthorityError("sealed secret storage failed") from exc

    def read(self, reference: _B03SealedSecretRef) -> bytes:
        self._store._verify_b03_sealed_secret_port(self)
        if type(reference) is not _B03SealedSecretRef:
            raise SealedSecretAuthorityError("sealed secret reference type is invalid")
        path = self._path(reference.execution_id, reference.namespace)
        try:
            with (
                self._store._startup_runtime_fence(),
                _WriterFileLock(self._store._task_lock_path(reference.execution_id)),
                _PinnedRegularFileAuthority(path, max_bytes=16_384) as authority,
            ):
                observed, secret = self._decode(
                    execution_id=reference.execution_id,
                    namespace=reference.namespace,
                    payload=authority.read_bytes(),
                )
                authority.verify()
            if observed != reference:
                raise SealedSecretAuthorityError("sealed secret reference changed")
            return secret
        except SealedSecretAuthorityError:
            raise
        except Exception as exc:
            raise SealedSecretAuthorityError("sealed secret is unavailable") from exc


def _build_b09_startup_store_scope_broker():
    active = threading.local()

    @contextmanager
    def scope(
        store: object,
        *,
        gateway: object,
        execution_id: str,
        source_head_sha256: str,
    ):
        from ..tools.execution_gateway import (
            _b09_startup_recovery_writer_is_exact,
        )

        bindings = getattr(active, "bindings", None)
        if bindings is None:
            bindings = {}
            active.bindings = bindings
        if (
            store in bindings
            or not _b09_startup_recovery_writer_is_exact(
                gateway,
                store=store,
                execution_id=execution_id,
                source_head_sha256=source_head_sha256,
            )
        ):
            raise StartupAuthorityError(
                "B09 startup writer scope is foreign or nested"
            )
        with store._startup_recovery_mutation_fence(
            operation="task.b09.recover",
            target_ref=execution_id,
            source_head_sha256=source_head_sha256,
        ):
            bindings[store] = (
                gateway,
                execution_id,
                source_head_sha256,
                threading.get_ident(),
            )
            try:
                yield
            finally:
                bindings.pop(store, None)
                if not bindings:
                    del active.bindings

    def is_active(store: object) -> bool:
        bindings = getattr(active, "bindings", None)
        binding = bindings.get(store) if isinstance(bindings, dict) else None
        return bool(
            isinstance(binding, tuple)
            and len(binding) == 4
            and binding[3] == threading.get_ident()
        )

    return scope, is_active


(
    _b09_startup_store_scope,
    _b09_startup_store_scope_is_active,
) = _build_b09_startup_store_scope_broker()
del _build_b09_startup_store_scope_broker


def _build_b08_startup_store_scope_broker(
    _enter_root=_enter_b08_startup_root_scope,
    _exit_root=_exit_b08_startup_root_scope,
):
    active = threading.local()

    @contextmanager
    def scope(
        store: object,
        *,
        controller: object,
        execution_id: str,
        source_head_sha256: str,
    ):
        from ..delegation import _b08_startup_recovery_writer_is_exact

        bindings = getattr(active, "bindings", None)
        if bindings is None:
            bindings = {}
            active.bindings = bindings
        if (
            store in bindings
            or not _b08_startup_recovery_writer_is_exact(
                controller,
                store=store,
                execution_id=execution_id,
                source_head_sha256=source_head_sha256,
            )
        ):
            raise StartupAuthorityError(
                "B08 startup writer scope is foreign or nested"
            )
        with store._startup_recovery_mutation_fence(
            operation="task.b08.recover",
            target_ref=execution_id,
            source_head_sha256=source_head_sha256,
        ):
            binding = (
                controller,
                execution_id,
                source_head_sha256,
                threading.get_ident(),
            )
            if not _enter_root(store.data_root, binding):
                raise StartupAuthorityError("B08 startup root scope cannot nest")
            bindings[store] = binding
            try:
                yield
            finally:
                bindings.pop(store, None)
                _exit_root(store.data_root, binding)
                if not bindings:
                    del active.bindings

    def is_active(store: object) -> bool:
        bindings = getattr(active, "bindings", None)
        binding = bindings.get(store) if isinstance(bindings, dict) else None
        return bool(
            isinstance(binding, tuple)
            and len(binding) == 4
            and binding[3] == threading.get_ident()
        )

    return scope, is_active


(
    _b08_startup_store_scope,
    _b08_startup_store_scope_is_active,
) = _build_b08_startup_store_scope_broker()
del _build_b08_startup_store_scope_broker


@dataclass(slots=True)
class _TaskMutationSession:
    execution_id: str
    ledger: ImmutableJsonLedger
    transactions: tuple[LedgerTransaction, ...]
    projection_fold_state: object
    task_projection: object
    inbox_projection: object
    idempotency_transactions: dict[str, LedgerTransaction]
    event_ids: set[str]
    finalized: bool
    depth: int = 1
    usable: bool = True


class TaskExecutionStore:
    def __init__(
        self,
        data_root: Path | str,
        *,
        max_transaction_bytes: int = DEFAULT_MAX_TRANSACTION_BYTES,
        max_checkpoint_bytes: int = DEFAULT_MAX_CHECKPOINT_BYTES,
        max_artifact_bytes: int = DEFAULT_MAX_ARTIFACT_BYTES,
        fault_injector: FaultInjector | None = None,
    ) -> None:
        self._configured_data_root = Path(data_root).expanduser().absolute()
        # Validate and pin every existing ancestor before creating any store
        # directory.  In particular, a configured junction must never receive
        # constructor side effects before it is rejected.
        with _PinnedDirectoryAuthority(
            (self._configured_data_root,), create=True
        ) as configured_authority:
            self.data_root = _canonical_data_root(self._configured_data_root)
            configured_authority.verify()
            self.task_root = self.data_root / "task_state_v2"
            self.task_lock_root = self.task_root / ".locks"
            self.artifact_lock_root = self.task_root / ".artifact_locks"
            self.seal_root = self.task_root / ".seals"
            self.retained_history_root = self.data_root / "retained_task_history_v2"
            self.quarantine_root = self.data_root / "quarantine"
            self.max_transaction_bytes = max_transaction_bytes
            self.max_checkpoint_bytes = max_checkpoint_bytes
            self.max_artifact_bytes = max_artifact_bytes
            self.fault_injector = fault_injector
            self._read_scope_local = threading.local()
            self._mutation_session_local = threading.local()
            self._local_mutation_lock = threading.Lock()
            self._local_mutation_revisions: dict[str, int] = {}
            self.__b04_startup_bindings: WeakKeyDictionary[
                object, _StartupCoordinatorBinding
            ] = WeakKeyDictionary()
            self.__b04_pipeline_scopes: WeakKeyDictionary[
                object, tuple[_StartupCoordinatorBinding, _StartupAuthorityLease]
            ] = WeakKeyDictionary()
            with _PinnedDirectoryAuthority(
                (
                    self.task_root,
                    self.task_lock_root,
                    self.artifact_lock_root,
                    self.seal_root,
                    self.retained_history_root,
                    self.quarantine_root,
                ),
                create=True,
            ):
                configured_authority.verify()
        self._startup_gate = _StartupAuthorityGate(
            self.data_root,
            self.task_lock_root,
            authority_paths=(
                self.task_root,
                self.artifact_lock_root,
                self.seal_root,
                self.retained_history_root,
                self.quarantine_root,
                self.data_root / "final_ledger",
            ),
        )
        self._startup_gate.initialize_empty_root()

    @contextmanager
    def _retained_history_read_fence(
        self,
        execution_id: str,
        *,
        outermost: bool,
    ):
        source_lock_path = getattr(
            self,
            "_retained_history_source_task_lock_path",
            None,
        )
        if not outermost or source_lock_path is None:
            yield
            return
        retained_execution_id = getattr(
            self,
            "_retained_history_execution_id",
            None,
        )
        if execution_id != retained_execution_id:
            raise StoreUnavailableError(
                "retained history cannot span multiple TaskExecutions"
            )
        local = self._retained_history_read_scope_local
        if getattr(local, "runtime_fence_active", False):
            raise StoreUnavailableError("retained history read fence is re-entered")
        with self._startup_gate.runtime_fence():
            local.runtime_fence_active = True
            try:
                with _WriterFileLock(source_lock_path):
                    yield
            finally:
                del local.runtime_fence_active

    @contextmanager
    def read_scope(self, execution_id: str):
        """Reuse one verified ledger snapshot inside a pure controller phase."""

        state = getattr(self._read_scope_local, "state", None)
        outermost = state is None
        retained_execution_id = getattr(
            self,
            "_retained_history_execution_id",
            None,
        )
        if retained_execution_id is not None and execution_id != retained_execution_id:
            raise StoreUnavailableError(
                "retained history cannot span multiple TaskExecutions"
            )
        with self._retained_history_read_fence(
            execution_id,
            outermost=outermost,
        ):
            if state is None:
                state = {
                    "execution_id": execution_id,
                    "depth": 1,
                    "transactions": None,
                    "signature": None,
                    "local_revision": 0,
                    "verified_at": 0.0,
                    "task_projections": None,
                    "task_projection_fold_state": None,
                    "lifecycle_view": None,
                    "domain_event_view": None,
                    "b05_registry_lineage": None,
                    "b05_fold_state": None,
                    "b06_projection_lineage": None,
                    "b06_projection": None,
                }
                self._read_scope_local.state = state
            else:
                if state["execution_id"] != execution_id:
                    raise StoreUnavailableError(
                        "one read scope cannot span multiple TaskExecutions"
                    )
                state["depth"] += 1
            try:
                yield
            finally:
                state["depth"] -= 1
                if state["depth"] == 0:
                    del self._read_scope_local.state

    def _invalidate_read_scope(self, execution_id: str) -> None:
        with self._local_mutation_lock:
            revision = self._local_mutation_revisions.get(execution_id, 0) + 1
            self._local_mutation_revisions[execution_id] = revision
        state = getattr(self._read_scope_local, "state", None)
        if state is not None and state["execution_id"] == execution_id:
            state["transactions"] = None
            state["signature"] = None
            state["local_revision"] = revision
            state["verified_at"] = 0.0
            self._clear_read_scope_derived(state)

    @staticmethod
    def _live_value_key(value: object) -> object:
        try:
            hash(value)
        except TypeError as exc:
            raise TypeError("live cache keys must be immutable and hashable") from exc
        return value

    def _cached_live_value(
        self,
        execution_id: str,
        namespace: str,
        key: object,
        builder: Callable[[], object],
        *,
        immutable: bool = False,
        replace_namespace: bool = False,
    ) -> object:
        """Cache a verified derived value only for the current live epoch.

        The builder deliberately runs outside the epoch cache lock: projection
        builders can read other ledger state and must never form a cache-lock
        cycle.  A racing successful builder simply returns the value already
        published for the same identity.
        """

        epoch = _active_live_epoch_for_root(self.data_root)
        if epoch is None:
            return builder()
        cache_key = self._live_value_key(key)
        revision = epoch.task_revision(execution_id)
        cached = epoch.cached_task_value(execution_id, namespace, cache_key)
        if cached is not _LIVE_CACHE_MISS:
            return cached
        value = builder()
        return epoch.remember_task_value(
            execution_id,
            namespace,
            cache_key,
            value,
            immutable=immutable,
            replace_namespace=replace_namespace,
            revision=revision,
        )

    def _cached_root_value(self, namespace: str, key: object, builder: Callable[[], object]) -> object:
        """Share root-owned runtime services without inventing a TaskExecution."""
        epoch = _active_live_epoch_for_root(self.data_root)
        return builder() if epoch is None else epoch.root_value(namespace, self._live_value_key(key), builder)

    def _prune_live_task_caches(
        self, execution_id: str, *, namespaces: tuple[str, ...] = (),
        retained_artifacts: tuple[ArtifactRef, ...] = (),
        artifact_media_types: tuple[str, ...] = (),
    ) -> None:
        epoch = _active_live_epoch_for_root(self.data_root)
        if epoch is not None:
            epoch.prune_task_caches(
                execution_id, namespaces=namespaces,
                retained_artifacts=retained_artifacts,
                artifact_media_types=artifact_media_types,
            )

    def live_cache_retention(self, execution_id: str | None = None) -> dict[str, int]:
        epoch = _active_live_epoch_for_root(self.data_root)
        return ({"artifact_entries": 0, "artifact_retained_bytes": 0, "task_value_entries": 0}
                if epoch is None else epoch.cache_retention(execution_id))

    def _invalidate_live_task_volatile_state(self, execution_id: str) -> None:
        self._ledger_for(execution_id)._invalidate_live_state()
        epoch = _active_live_epoch_for_root(self.data_root)
        if epoch is not None:
            epoch.invalidate_task_values(execution_id, include_immutable=False)

    def _project_live_value(
        self, execution_id: str, namespace: str, lineage: object, *,
        head_sequence: int, head_transaction_sha256: str,
        builder: Callable[[object | None], object],
    ) -> object:
        """Advance epoch-owned immutable state from a captured canonical cut.

        Historical reads cannot replace the current projection. Unknown writes
        invalidate this cell with other volatile state; retirement releases it.
        Builders must not mutate a previous snapshot shared with other readers.
        """

        cell = self._cached_live_value(
            execution_id, namespace, lineage, _LiveProjectionValue,
            replace_namespace=True,
        )
        return cell.project(
            sequence=head_sequence, head=head_transaction_sha256, builder=builder,
        )

    def _invalidate_live_task_all_state(self, execution_id: str) -> None:
        self._ledger_for(execution_id)._invalidate_live_state()
        epoch = _active_live_epoch_for_root(self.data_root)
        if epoch is not None:
            epoch.invalidate_task_values(execution_id, include_immutable=True)

    def _current_task_projection_state(
        self,
        execution_id: str,
        transactions: tuple[LedgerTransaction, ...],
        *,
        accepted_state=None,
    ):
        """Reuse the current committed projection; fold only a newly accepted suffix."""
        from .projections import (
            _advance_task_projection_state,
            _build_task_projection_fold_state,
            _project_task_projection_state,
        )

        head = transactions[-1] if transactions else None
        if accepted_state is None:
            accepted_state = self._read_scope_task_fold_state(
                execution_id, transactions,
            )

        def advance(previous):
            if accepted_state is not None:
                return accepted_state
            if previous is None:
                return _build_task_projection_fold_state(
                    execution_id=execution_id, transactions=transactions,
                )
            state, _projections = previous
            prefix_length = state.previous_sequence
            if (
                prefix_length > len(transactions)
                or (
                    prefix_length
                    and transactions[prefix_length - 1].transaction_sha256
                    != state.previous_digest
                )
            ):
                return _build_task_projection_fold_state(
                    execution_id=execution_id, transactions=transactions,
                )
            candidate = state.clone()
            for transaction in transactions[prefix_length:]:
                _advance_task_projection_state(candidate, transaction)
            return candidate, _project_task_projection_state(candidate)

        projected = self._project_live_value(
            execution_id, "task.current-projection", None,
            head_sequence=head.sequence if head is not None else 0,
            head_transaction_sha256=(
                head.transaction_sha256 if head is not None else ""
            ),
            builder=advance,
        )
        if self._read_scope_matches_transactions(execution_id, transactions):
            scope = self._read_scope_local.state
            scope["task_projection_fold_state"], scope["task_projections"] = projected
        return projected

    def _cached_live_artifact(
        self,
        execution_id: str,
        artifact: ArtifactRef,
    ) -> bytes | None:
        epoch = _active_live_epoch_for_root(self.data_root)
        return None if epoch is None else epoch.cached_artifact(execution_id, artifact)

    def _remember_live_artifact(
        self,
        execution_id: str,
        artifact: ArtifactRef,
        content: bytes,
        *,
        ticket: tuple[_LiveRuntimeEpoch, int] | None,
    ) -> None:
        if ticket is not None:
            epoch, revision = ticket
            epoch.remember_artifact(execution_id, artifact, content, revision=revision)

    def _live_task_ticket(self, execution_id: str) -> tuple[_LiveRuntimeEpoch, int] | None:
        epoch = _active_live_epoch_for_root(self.data_root)
        return None if epoch is None else (epoch, epoch.task_revision(execution_id))

    def _invalidate_live_artifact(
        self,
        execution_id: str,
        artifact: ArtifactRef,
    ) -> None:
        epoch = _active_live_epoch_for_root(self.data_root)
        if epoch is not None:
            epoch.invalidate_artifact(execution_id, artifact)

    def _local_mutation_revision(self, execution_id: str) -> int:
        with self._local_mutation_lock:
            return self._local_mutation_revisions.get(execution_id, 0)

    def _populate_read_scope(
        self,
        execution_id: str,
        *,
        transactions: tuple[LedgerTransaction, ...],
        head: LedgerHead,
        ledger_root: Path,
    ) -> None:
        state = getattr(self._read_scope_local, "state", None)
        if state is None or state["execution_id"] != execution_id:
            return
        signature = (
            head.sequence,
            head.transaction_sha256,
            head.generation,
            None if _active_live_epoch_for_root(self.data_root) is not None
            else ledger_root.stat().st_mtime_ns,
        )
        local_revision = self._local_mutation_revision(execution_id)
        if (
            state["transactions"] is not transactions
            or state["signature"] != signature
            or state["local_revision"] != local_revision
        ):
            self._clear_read_scope_derived(state)
        state["transactions"] = transactions
        state["signature"] = signature
        state["local_revision"] = local_revision
        state["verified_at"] = time.monotonic()

    @staticmethod
    def _clear_read_scope_derived(state: dict[str, object]) -> None:
        state["task_projections"] = None
        state["task_projection_fold_state"] = None
        state["lifecycle_view"] = None
        state["domain_event_view"] = None
        state["b05_registry_lineage"] = None
        state["b05_fold_state"] = None
        state["b06_projection_lineage"] = None
        state["b06_projection"] = None

    def _read_scope_matches_transactions(
        self,
        execution_id: str,
        transactions: tuple[LedgerTransaction, ...],
    ) -> bool:
        state = getattr(self._read_scope_local, "state", None)
        return bool(
            state is not None
            and state["execution_id"] == execution_id
            and state["transactions"] is transactions
            and state["signature"] is not None
            and state["local_revision"]
            == self._local_mutation_revision(execution_id)
            and state["verified_at"] > 0.0
        )

    def _read_scope_transactions_at_head(
        self,
        execution_id: str,
        *,
        head_sequence: int,
        head_transaction_sha256: str,
        generation: int,
    ) -> tuple[LedgerTransaction, ...] | None:
        state = getattr(self._read_scope_local, "state", None)
        transactions = state["transactions"] if state is not None else None
        if (
            not isinstance(transactions, tuple)
            or not transactions
            or not self._read_scope_matches_transactions(
                execution_id,
                transactions,
            )
        ):
            return None
        head = transactions[-1]
        if (
            head.sequence != head_sequence
            or head.transaction_sha256 != head_transaction_sha256
            or head.generation != generation
        ):
            return None
        return transactions

    def _read_scope_task_projections(
        self,
        execution_id: str,
        transactions: tuple[LedgerTransaction, ...],
    ) -> object | None:
        if not self._read_scope_matches_transactions(execution_id, transactions):
            return None
        return self._read_scope_local.state["task_projections"]

    def _reuse_recovered_read_scope_transactions(
        self,
        execution_id: str,
        transactions: tuple[LedgerTransaction, ...],
    ) -> tuple[LedgerTransaction, ...]:
        state = getattr(self._read_scope_local, "state", None)
        cached = state.get("transactions") if isinstance(state, dict) else None
        if (
            isinstance(cached, tuple)
            and self._read_scope_matches_transactions(execution_id, cached)
            and len(cached) == len(transactions)
            and (not cached or cached[-1].transaction_sha256 == transactions[-1].transaction_sha256)
        ):
            # The caller has revalidated the ledger under its writer lock.
            return cached
        return transactions

    def _read_scope_task_fold_state(
        self,
        execution_id: str,
        transactions: tuple[LedgerTransaction, ...],
    ):
        projections = self._read_scope_task_projections(execution_id, transactions)
        if projections is None:
            return None
        from .projections import (
            InboxProjection,
            TaskProjection,
            _TaskProjectionFoldState,
        )

        fold_state = self._read_scope_local.state["task_projection_fold_state"]
        if fold_state is None:
            return None
        head = transactions[-1] if transactions else None
        sequence = head.sequence if head is not None else 0
        digest = head.transaction_sha256 if head is not None else None
        generation = head.generation if head is not None else 0
        if (
            type(fold_state) is not _TaskProjectionFoldState
            or type(projections) is not tuple
            or len(projections) != 2
            or type(projections[0]) is not TaskProjection
            or type(projections[1]) is not InboxProjection
            or fold_state.execution_id != execution_id
            or fold_state.previous_sequence != sequence
            or fold_state.previous_digest != digest
            or fold_state.generation != generation
            or projections[0].generation != generation
            or any(
                projection.task_execution_id != execution_id
                or projection.last_sequence != sequence
                or projection.last_transaction_sha256 != digest
                for projection in projections
            )
        ):
            raise LedgerCorruptionError("read scope contains invalid task fold state")
        return fold_state, projections

    def _read_scope_lifecycle_view(
        self,
        execution_id: str,
        transactions: tuple[LedgerTransaction, ...],
    ) -> object | None:
        if not self._read_scope_matches_transactions(execution_id, transactions):
            return None
        return self._read_scope_local.state["lifecycle_view"]

    def _cache_read_scope_lifecycle_view(
        self,
        execution_id: str,
        transactions: tuple[LedgerTransaction, ...],
        view: object,
    ) -> None:
        if self._read_scope_matches_transactions(execution_id, transactions):
            self._read_scope_local.state["lifecycle_view"] = view

    def _read_scope_domain_event_view(
        self,
        execution_id: str,
        transactions: tuple[LedgerTransaction, ...],
    ) -> object | None:
        if not self._read_scope_matches_transactions(execution_id, transactions):
            return None
        return self._read_scope_local.state["domain_event_view"]

    def _cache_read_scope_domain_event_view(
        self,
        execution_id: str,
        transactions: tuple[LedgerTransaction, ...],
        view: object,
    ) -> None:
        if self._read_scope_matches_transactions(execution_id, transactions):
            self._read_scope_local.state["domain_event_view"] = view

    def _read_scope_b05_fold_state(
        self,
        execution_id: str,
        *,
        registry_lineage: object,
        head_sequence: int,
        head_transaction_sha256: str,
        generation: int,
    ) -> object | None:
        state = getattr(self._read_scope_local, "state", None)
        transactions = self._read_scope_transactions_at_head(
            execution_id,
            head_sequence=head_sequence,
            head_transaction_sha256=head_transaction_sha256,
            generation=generation,
        )
        if transactions is None or state["b05_registry_lineage"] != registry_lineage:
            return None
        return state["b05_fold_state"]

    def _cache_read_scope_b05_fold_state(
        self,
        execution_id: str,
        *,
        registry_lineage: object,
        head_sequence: int,
        head_transaction_sha256: str,
        generation: int,
        fold_state: object,
    ) -> None:
        state = getattr(self._read_scope_local, "state", None)
        transactions = self._read_scope_transactions_at_head(
            execution_id,
            head_sequence=head_sequence,
            head_transaction_sha256=head_transaction_sha256,
            generation=generation,
        )
        if transactions is None:
            return
        state["b05_registry_lineage"] = registry_lineage
        state["b05_fold_state"] = fold_state

    def _read_scope_b06_projection(
        self,
        execution_id: str,
        *,
        lineage: object,
        head_sequence: int,
        head_transaction_sha256: str,
        generation: int,
    ) -> object | None:
        transactions = self._read_scope_transactions_at_head(
            execution_id,
            head_sequence=head_sequence,
            head_transaction_sha256=head_transaction_sha256,
            generation=generation,
        )
        if transactions is None:
            return None
        state = self._read_scope_local.state
        if state["b06_projection_lineage"] != lineage:
            return None
        return state["b06_projection"]

    def _cache_read_scope_b06_projection(
        self,
        execution_id: str,
        *,
        lineage: object,
        head_sequence: int,
        head_transaction_sha256: str,
        generation: int,
        projection: object,
    ) -> None:
        transactions = self._read_scope_transactions_at_head(
            execution_id,
            head_sequence=head_sequence,
            head_transaction_sha256=head_transaction_sha256,
            generation=generation,
        )
        if transactions is not None:
            state = self._read_scope_local.state
            state["b06_projection_lineage"] = lineage
            state["b06_projection"] = projection

    def _task_mutation_session_state(
        self,
        execution_id: str,
    ) -> _TaskMutationSession | None:
        state = getattr(self._mutation_session_local, "state", None)
        if state is None:
            return None
        if type(state) is not _TaskMutationSession:
            raise StoreUnavailableError("task mutation session state is invalid")
        if state.execution_id != execution_id:
            raise StoreUnavailableError(
                "one task mutation session cannot span multiple TaskExecutions"
            )
        if not state.usable:
            raise StoreUnavailableError(
                "task mutation session requires a fresh canonical recovery"
            )
        return state

    def _mutation_session_is_active(self, execution_id: str) -> bool:
        state = getattr(self._mutation_session_local, "state", None)
        return bool(
            type(state) is _TaskMutationSession
            and state.execution_id == execution_id
            and state.usable
        )

    @contextmanager
    def _task_mutation_session(
        self,
        execution_id: str,
        *,
        startup_authority_held: bool = False,
    ):
        """Hold one verified task prefix while a logical mutation is assembled."""

        current = getattr(self._mutation_session_local, "state", None)
        if current is not None:
            current = self._task_mutation_session_state(execution_id)
            assert current is not None
            current.depth += 1
            try:
                yield current
            finally:
                current.depth -= 1
            return

        startup_fence = (
            nullcontext()
            if startup_authority_held
            else self._startup_runtime_fence()
        )
        with startup_fence:
            task_path = self.task_path(execution_id)
            # Waiters must not pin the subtree that the lock owner may delete.
            with _WriterFileLock(self._task_lock_path(execution_id)):
                if (
                    not task_path.exists()
                    and (
                        self._deleting_path(execution_id).exists()
                        or self._seal_path(execution_id).exists()
                        or self._final_record_path(execution_id).exists()
                    )
                ):
                    if not task_path.is_dir():
                        raise LedgerSealedError(
                            "FinalLedger already sealed this TaskExecution"
                        )
                with _PinnedDirectoryAuthority(
                    (task_path, task_path / "ledger"),
                    create=True,
                ) as path_authority:
                    if self._deleting_path(execution_id).exists():
                        raise LedgerSealedError(
                            "TaskExecution live cleanup is in progress"
                        )
                    finalized = (
                        self._seal_path(execution_id).exists()
                        or self._final_record_path(execution_id).exists()
                    )
                    if finalized and not task_path.is_dir():
                        raise LedgerSealedError(
                            "FinalLedger already sealed this TaskExecution"
                        )
                    if (
                        not task_path.is_dir()
                        or task_path.is_symlink()
                        or not (task_path / "ledger").is_dir()
                    ):
                        raise LedgerCorruptionError(
                            "canonical task ledger directory is missing or invalid"
                        )
                    ledger = self._ledger_for(execution_id)
                    with ledger._thread_lock:
                        ledger._prepare_empty_ledger_locked()
                        report, transactions = ledger._recover_live_or_disk_locked(
                            apply_repairs=False,
                            ledger_authority=path_authority,
                        )
                        transactions = self._reuse_recovered_read_scope_transactions(
                            execution_id, transactions
                        )
                        cached_fold = self._read_scope_task_fold_state(
                            execution_id, transactions
                        )
                        if cached_fold is None:
                            cached_fold = self._current_task_projection_state(
                                execution_id, transactions,
                            )
                        fold_state, projections = cached_fold
                        task_projection, inbox_projection = projections
                        task_execution = task_projection.task_execution
                        terminal = bool(
                            task_execution is not None
                            and task_execution.lifecycle_state
                            is TaskLifecycleState.TERMINAL
                        )
                        if (
                            not finalized
                            and not terminal
                            and report.disposition
                            is not RecoveryDisposition.CLEAN
                        ):
                            _repaired_report, repaired_transactions = (
                                ledger._recover_locked(
                                    apply_repairs=True,
                                    ledger_authority=path_authority,
                                )
                            )
                            if repaired_transactions != transactions:
                                raise LedgerCorruptionError(
                                    "task repair changed the canonical transaction prefix"
                                )
                        idempotency_transactions, event_ids = ledger._transaction_indexes(transactions)
                        state = _TaskMutationSession(
                            execution_id=execution_id,
                            ledger=ledger,
                            transactions=transactions,
                            projection_fold_state=fold_state,
                            task_projection=task_projection,
                            inbox_projection=inbox_projection,
                            idempotency_transactions=idempotency_transactions,
                            event_ids=event_ids,
                            finalized=finalized,
                        )
                        self._mutation_session_local.state = state
                        try:
                            yield state
                        finally:
                            del self._mutation_session_local.state

    def _bind_b03_sealed_secret_port(
        self,
        kernel: object,
        _bind=_bind_b03_sealed_secret_port,
    ) -> _B03SealedSecretPort:
        return _bind(self, kernel)

    def _verify_b03_sealed_secret_port(
        self,
        port: object,
        _verify=_verify_b03_sealed_secret_port,
    ) -> None:
        _verify(self, port)

    def _revoke_b03_sealed_secret_port(
        self,
        kernel: object,
        port: object,
        _revoke=_revoke_b03_sealed_secret_port,
    ) -> None:
        _revoke(self, kernel, port)

    def _b03_sealed_secret_port_is_bound(
        self,
        kernel: object,
        port: object,
        _is_bound=_b03_sealed_secret_port_is_bound,
    ) -> bool:
        return _is_bound(self, kernel, port)

    def _register_b04_startup_coordinator(
        self,
        coordinator: object,
    ) -> None:
        pipeline_runner, components = (
            self.__b04_exact_coordinator_registration(coordinator)
        )
        if coordinator in self.__b04_startup_bindings:
            raise StartupAuthorityError(
                "startup coordinator is already registered"
            )
        self.__b04_startup_bindings[coordinator] = _StartupCoordinatorBinding(
            gate=self._startup_gate,
            coordinator=coordinator,
            components=components,
            pipeline_runner=pipeline_runner,
            _capability=_STARTUP_COORDINATOR_BINDING_CAPABILITY,
        )

    def __b04_exact_coordinator_registration(
        self,
        coordinator: object,
    ) -> tuple[FunctionType, tuple[object, ...]]:
        # Runtime imports avoid the admission -> store module import cycle while
        # still comparing exact class identities rather than spoofable names.
        from ..admission import AdmissionController, B04StartupRecoveryCoordinator
        from ..leases import MainSessionLeaseManager
        from ..lifecycle import LifecycleController
        from ..scheduler import DurableMainScheduler
        from .final_records import FinalLedgerStore
        from .identity_allocator import IdentityAllocator

        if type(coordinator) is not B04StartupRecoveryCoordinator:
            raise StartupAuthorityError(
                "startup authority can only bind the exact B04 coordinator class"
            )
        try:
            pipeline_runner = B04StartupRecoveryCoordinator.__dict__[
                "_b04_official_startup_pipeline"
            ]
            final_store = coordinator.final_store
            task_store = coordinator.task_store
            admission = coordinator.admission
            scheduler = coordinator.scheduler
            lease_manager = coordinator.lease_manager
            identity_allocator = admission.identity_allocator
            scheduler_lifecycle = scheduler.lifecycle
            lease_lifecycle = lease_manager.lifecycle
        except (AttributeError, KeyError) as exc:
            raise StartupAuthorityError(
                "startup coordinator lacks its constructed component facts"
            ) from exc
        rooted_components = (
            final_store,
            task_store,
            admission,
            scheduler,
            lease_manager,
            identity_allocator,
            scheduler_lifecycle,
            lease_lifecycle,
        )
        if (
            type(pipeline_runner) is not FunctionType
            or type(final_store) is not FinalLedgerStore
            or task_store is not self
            or type(admission) is not AdmissionController
            or type(scheduler) is not DurableMainScheduler
            or type(lease_manager) is not MainSessionLeaseManager
            or type(identity_allocator) is not IdentityAllocator
            or type(scheduler_lifecycle) is not LifecycleController
            or type(lease_lifecycle) is not LifecycleController
            or admission.task_store is not self
            or admission.scheduler is not scheduler
            or scheduler.task_store is not self
            or scheduler_lifecycle.task_store is not self
            or lease_manager.task_store is not self
            or lease_lifecycle.task_store is not self
            or any(
                component.data_root != self.data_root
                for component in rooted_components
            )
        ):
            raise StartupAuthorityError(
                "startup authority can only bind the exact same-root B04 composition"
            )
        return pipeline_runner, rooted_components

    def __b04_startup_binding_for(
        self,
        coordinator: object,
    ) -> _StartupCoordinatorBinding:
        pipeline_runner, components = (
            self.__b04_exact_coordinator_registration(coordinator)
        )
        try:
            binding = self.__b04_startup_bindings[coordinator]
        except (KeyError, TypeError) as exc:
            raise StartupAuthorityError(
                "startup coordinator is not registered with this store"
            ) from exc
        binding._require_coordinator(
            coordinator,
            components=components,
            pipeline_runner=pipeline_runner,
        )
        return binding

    @contextmanager
    def _b04_registered_startup_scope(self, coordinator: object):
        binding = self.__b04_startup_binding_for(coordinator)
        with self._startup_gate.startup_lease(binding) as lease:
            scope = _StartupPipelineScope(
                _capability=_STARTUP_GATE_CAPABILITY,
            )
            self.__b04_pipeline_scopes[scope] = (binding, lease)
            try:
                yield scope
            finally:
                scope._active = False
                self.__b04_pipeline_scopes.pop(scope, None)

    def __b04_pipeline_lease_for(
        self,
        coordinator: object,
        scope: object | None,
    ) -> _StartupAuthorityLease:
        binding = self.__b04_startup_binding_for(coordinator)
        if (
            type(scope) is not _StartupPipelineScope
            or not scope.is_current()
        ):
            raise StartupAuthorityError(
                "startup pipeline requires its currently held opaque scope"
            )
        try:
            scope_binding, lease = self.__b04_pipeline_scopes[scope]
        except (KeyError, TypeError) as exc:
            raise StartupAuthorityError(
                "startup pipeline scope is released or foreign"
            ) from exc
        if scope_binding is not binding:
            raise StartupAuthorityError(
                "startup pipeline scope belongs to another coordinator"
            )
        return binding.require(coordinator, lease)

    def _b04_validate_registered_startup_scope(
        self,
        coordinator: object,
        scope: object | None,
    ) -> None:
        self.__b04_pipeline_lease_for(coordinator, scope)

    def _b04_run_registered_startup_pipeline(
        self,
        coordinator: object,
        scope: object,
        request: object,
    ) -> object:
        binding = self.__b04_startup_binding_for(coordinator)
        lease = self.__b04_pipeline_lease_for(coordinator, scope)
        if scope._consumed:
            raise StartupAuthorityError(
                "startup pipeline scope is already consumed"
            )
        scope._consumed = True
        active = True
        completion_request: tuple[bytes, bytes] | None = None

        def run_phase(
            *,
            phase: str,
            binding_payload: object,
            source_head_payload: object,
            runner_ref: str,
            runner: object,
            mutation_grants: tuple[_StartupMutationGrant, ...] = (),
        ) -> object:
            if not active or not callable(runner):
                raise StartupAuthorityError(
                    "startup phase runner is outside its registered pipeline"
                )
            self.__b04_pipeline_lease_for(coordinator, scope)
            binding_facts_json = canonical_json_bytes(binding_payload)
            source_head_facts_json = canonical_json_bytes(source_head_payload)
            binding_sha256 = hashlib.sha256(binding_facts_json).hexdigest()
            source_head_sha256 = hashlib.sha256(
                source_head_facts_json
            ).hexdigest()
            capability = self._startup_gate.issue_recovery_capability(
                binding,
                lease,
                phase=phase,
                binding_sha256=binding_sha256,
                binding_facts_json=binding_facts_json,
                source_head_sha256=source_head_sha256,
                source_head_facts_json=source_head_facts_json,
                mutation_grants=mutation_grants,
                runner=runner,
                runner_ref=runner_ref,
            )
            return self._startup_gate.execute_recovery(
                capability,
                phase=phase,
                binding_sha256=binding_sha256,
                binding_facts_json=binding_facts_json,
                source_head_sha256=source_head_sha256,
                source_head_facts_json=source_head_facts_json,
                mutation_grants=mutation_grants,
                runner=runner,
                runner_ref=runner_ref,
            )

        def request_handoff(
            *,
            expected_final_inventory_json: bytes,
            downstream_receipts_json: bytes,
        ) -> None:
            nonlocal completion_request
            if not active or completion_request is not None:
                raise StartupAuthorityError(
                    "startup handoff request is stale or repeated"
                )
            self.__b04_pipeline_lease_for(coordinator, scope)
            if (
                type(expected_final_inventory_json) is not bytes
                or type(downstream_receipts_json) is not bytes
            ):
                raise StartupAuthorityError(
                    "startup handoff request is not canonical"
                )
            completion_request = (
                expected_final_inventory_json,
                downstream_receipts_json,
            )

        try:
            result = binding._pipeline_runner(
                coordinator,
                request,
                run_phase=run_phase,
                request_handoff=request_handoff,
                startup_epoch=lease._epoch,
                startup_nonce=lease._nonce,
                startup_in_progress_record_sha256=(
                    lease._in_progress_record_sha256
                ),
            )
        finally:
            active = False

        result_state = getattr(result, "startup_state", None)
        if result_state == "handoff_complete":
            if completion_request is None:
                raise StartupAuthorityError(
                    "registered startup pipeline omitted its handoff facts"
                )
            expected_inventory, downstream_receipts = completion_request
            observed_inventory = self._startup_inventory_facts_json()
            if observed_inventory != expected_inventory:
                raise StartupAuthorityError(
                    "final TaskExecution inventory changed before handoff"
                )
            attestation = self._startup_gate.issue_handoff_attestation(
                binding,
                lease,
                final_inventory_json=observed_inventory,
                downstream_receipts_json=downstream_receipts,
            )
            if (
                self._startup_inventory_facts_json()
                != attestation._final_inventory_json
            ):
                raise StartupAuthorityError(
                    "final TaskExecution inventory changed after attestation"
                )
            self._startup_gate.complete_attested_handoff(
                binding,
                attestation,
            )
        elif completion_request is not None or lease._completed:
            raise StartupAuthorityError(
                "blocked startup pipeline cannot request or complete handoff"
            )
        return result

    @contextmanager
    def _startup_runtime_fence(
        self,
        _b09_active=_b09_startup_store_scope_is_active,
        _b08_active=_b08_startup_store_scope_is_active,
    ):
        retained_read_scope = getattr(
            self,
            "_retained_history_read_scope_local",
            None,
        )
        if (
            retained_read_scope is not None
            and getattr(retained_read_scope, "runtime_fence_active", False)
        ):
            yield
            return
        if _b09_active(self) or _b08_active(self):
            yield
            return
        with self._startup_gate.runtime_fence():
            yield

    def _arm_kernel_live_epoch(self, owner: object) -> _LiveRuntimeEpochRequest:
        return self._startup_gate.arm_live_epoch(owner)

    def _disarm_kernel_live_epoch(
        self,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> None:
        self._startup_gate.disarm_live_epoch(owner, request)

    def _kernel_live_epoch_is_owned(
        self,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> bool:
        return self._startup_gate.live_epoch_is_owned(owner, request)

    def _kernel_live_epoch_is_armed(
        self,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> bool:
        return self._startup_gate.live_epoch_is_armed(owner, request)

    def _close_kernel_live_epoch(
        self,
        owner: object,
        request: _LiveRuntimeEpochRequest,
    ) -> _LiveRuntimeEpochCloseOutcome:
        return self._startup_gate.close_live_epoch(owner, request)

    def _startup_inventory_facts_json(self) -> bytes:
        execution_ids = self.list_live_execution_ids()
        facts: list[dict[str, object]] = []
        for execution_id in execution_ids:
            (
                fingerprint,
                lifecycle_state,
                task_final_record_id,
                durable_final_record_id,
            ) = self._startup_authority_snapshot(execution_id)
            facts.append(
                {
                    "task_execution_id": execution_id,
                    "fingerprint": fingerprint,
                    "lifecycle_state": (
                        lifecycle_state.value
                        if lifecycle_state is not None
                        else None
                    ),
                    "task_final_record_id": task_final_record_id,
                    "durable_final_record_id": durable_final_record_id,
                }
            )
        if self.list_live_execution_ids() != execution_ids:
            raise StartupAuthorityError(
                "live TaskExecution inventory changed before handoff attestation"
            )
        return canonical_json_bytes(facts)

    @contextmanager
    def _startup_recovery_mutation_fence(
        self,
        *,
        operation: str,
        target_ref: str,
        source_head_sha256: str,
    ):
        with self._startup_gate.recovery_mutation_fence(
            operation=operation,
            target_ref=target_ref,
            source_head_sha256=source_head_sha256,
        ):
            yield

    @contextmanager
    def _b09_startup_recovery_mutation_scope(
        self,
        *,
        gateway: object,
        execution_id: str,
        source_head_sha256: str,
        _scope=_b09_startup_store_scope,
    ):
        with _scope(
            self,
            gateway=gateway,
            execution_id=execution_id,
            source_head_sha256=source_head_sha256,
        ):
            yield

    @contextmanager
    def _b08_startup_recovery_mutation_scope(
        self,
        *,
        controller: object,
        execution_id: str,
        source_head_sha256: str,
        _scope=_b08_startup_store_scope,
    ):
        with _scope(
            self,
            controller=controller,
            execution_id=execution_id,
            source_head_sha256=source_head_sha256,
        ):
            yield

    @contextmanager
    def _fresh_runtime_fence(
        self,
        _b09_active=_b09_startup_store_scope_is_active,
        _b08_active=_b08_startup_store_scope_is_active,
    ):
        if _b09_active(self) or _b08_active(self):
            yield
            return
        with self._startup_gate.fresh_runtime_fence():
            yield

    @staticmethod
    def execution_hash(execution_id: str) -> str:
        return hashlib.sha256(execution_id.encode("utf-8")).hexdigest()

    def task_path(self, execution_id: str) -> Path:
        return self.task_root / self.execution_hash(execution_id)

    def retained_history_data_root(self, execution_id: str) -> Path:
        return _retained_history_data_root(self.data_root, execution_id)

    def retained_history_manifest_path(self, execution_id: str) -> Path:
        return self.retained_history_data_root(execution_id) / "retained_history.json"

    def _retained_history_archive_lock_path(self, execution_id: str) -> Path:
        return (
            self.data_root
            / "final_ledger"
            / "locks"
            / f"{self.execution_hash(execution_id)}.retained-history.lock"
        )

    def _open_retained_history_readonly_store(
        self,
        manifest: RetainedTaskHistoryManifest,
    ) -> "TaskExecutionStore":
        """Build a non-initializing reader over one retained TaskExecution."""

        if type(manifest) is not RetainedTaskHistoryManifest:
            raise TypeError("retained history requires an exact immutable manifest")
        execution_id = manifest.task_execution_id
        if manifest.execution_sha256 != self.execution_hash(execution_id):
            raise LedgerCorruptionError("retained history manifest execution changed")
        history_root = self.retained_history_data_root(execution_id)
        task_root = history_root / "task_state_v2"
        task_path = task_root / self.execution_hash(execution_id)
        ledger_root = task_path / "ledger"
        external_lock_root = self.data_root / "final_ledger" / "locks"
        try:
            if (
                self._is_redirected_path(history_root)
                or self._is_redirected_path(task_root)
                or self._is_redirected_path(task_path)
                or self._is_redirected_path(ledger_root)
            ):
                raise LedgerCorruptionError("retained history contains a redirected root")
            with _PinnedDirectoryAuthority(
                (
                    self.data_root,
                    history_root,
                    task_root,
                    task_path,
                    ledger_root,
                    external_lock_root,
                ),
                create=False,
            ) as authority:
                authority.verify()
        except LedgerCorruptionError:
            raise
        except OSError as exc:
            raise StoreUnavailableError("retained history could not be opened") from exc

        retained = object.__new__(TaskExecutionStore)
        retained._configured_data_root = history_root
        retained.data_root = history_root
        retained.task_root = task_root
        retained.task_lock_root = task_root / ".locks"
        retained.artifact_lock_root = task_root / ".artifact_locks"
        retained.seal_root = task_root / ".seals"
        retained.retained_history_root = history_root / "retained_task_history_v2"
        retained.quarantine_root = history_root / "quarantine"
        retained.max_transaction_bytes = self.max_transaction_bytes
        retained.max_checkpoint_bytes = self.max_checkpoint_bytes
        retained.max_artifact_bytes = self.max_artifact_bytes
        retained.fault_injector = None
        retained._read_scope_local = threading.local()
        retained._retained_history_read_scope_local = threading.local()
        retained._mutation_session_local = threading.local()
        retained._local_mutation_lock = threading.Lock()
        retained._local_mutation_revisions = {}
        retained._TaskExecutionStore__b04_startup_bindings = WeakKeyDictionary()
        retained._TaskExecutionStore__b04_pipeline_scopes = WeakKeyDictionary()
        retained._startup_gate = self._startup_gate
        retained._retained_history_execution_id = execution_id
        retained._retained_history_source_task_lock_path = self._task_lock_path(
            execution_id
        )
        retained._retained_history_external_lock_path = (
            self._retained_history_archive_lock_path(execution_id)
        )
        retained._retained_history_inventory = {
            item.root_kind: frozenset(item.item_keys)
            for item in manifest.auxiliary_inventory
            if item.retained
        }
        return retained

    def _retained_history_declares_auxiliary_item(
        self,
        root_kind: str,
        item_key: str,
    ) -> bool:
        inventory = getattr(self, "_retained_history_inventory", None)
        return bool(
            isinstance(inventory, dict)
            and item_key in inventory.get(root_kind, ())
        )

    def open_retained_history_store(
        self,
        record: FinalLedgerRecord,
    ) -> "TaskExecutionStore | None":
        """Open a FinalLedger-bound read-only history as an isolated store root."""

        if type(record) is not FinalLedgerRecord:
            raise TypeError("retained history requires an exact FinalLedgerRecord")
        with (
            self._startup_runtime_fence(),
            _WriterFileLock(self._task_lock_path(record.task_execution_id)),
        ):
            return self._open_retained_history_store_locked(record)

    def _open_retained_history_store_locked(
        self,
        record: FinalLedgerRecord,
    ) -> "TaskExecutionStore | None":
        history_root = self.retained_history_data_root(record.task_execution_id)
        manifest_path = history_root / "retained_history.json"
        if not manifest_path.exists():
            return None
        if self._is_redirected_path(history_root) or not history_root.is_dir():
            raise LedgerCorruptionError("retained history root is redirected or invalid")
        try:
            manifest = RetainedTaskHistoryManifest.model_validate_json(
                _read_pinned_regular_file(
                    manifest_path,
                    max_bytes=self.max_transaction_bytes,
                )
            ).validate_against_final_record(record)
        except Exception as exc:
            raise LedgerCorruptionError("retained history manifest is corrupt") from exc
        seal = self._validate_finalization_seal_locked(record)
        if (
            manifest.task_ledger_sequence != seal.ledger_sequence
            or manifest.task_ledger_transaction_sha256
            != seal.transaction_sha256
            or manifest.task_generation != seal.generation
        ):
            raise LedgerCorruptionError(
                "retained task history disagrees with its finalization seal"
            )
        try:
            from .auxiliary_cleanup import (
                AuxiliaryCleanupTarget,
                AuxiliaryRootKind,
                _AuxiliaryStoreCleanup,
            )

            cleanup = _AuxiliaryStoreCleanup(self.data_root)
            for item in manifest.auxiliary_inventory:
                cleanup.verify_target_absent(
                    execution_id=record.task_execution_id,
                    target=AuxiliaryCleanupTarget(
                        root_kind=AuxiliaryRootKind(item.root_kind),
                        item_keys=item.item_keys,
                        inventory_sha256=item.inventory_sha256,
                    ),
                    retain_history=item.retained,
                )
        except StoreError:
            raise
        except Exception as exc:
            raise LedgerCorruptionError(
                "retained auxiliary history is corrupt"
            ) from exc
        retained = self._open_retained_history_readonly_store(manifest)
        transactions = retained.read_transactions(record.task_execution_id)
        if not transactions:
            raise LedgerCorruptionError("retained task history is empty")
        head = transactions[-1]
        if (
            head.sequence != manifest.task_ledger_sequence
            or head.transaction_sha256
            != manifest.task_ledger_transaction_sha256
            or head.generation != manifest.task_generation
        ):
            raise LedgerCorruptionError(
                "retained task history disagrees with its immutable manifest"
            )
        return retained

    def _task_lock_path(self, execution_id: str) -> Path:
        retained_execution_id = getattr(
            self,
            "_retained_history_execution_id",
            None,
        )
        if retained_execution_id is not None:
            if execution_id != retained_execution_id:
                raise StoreUnavailableError(
                    "retained history cannot address another TaskExecution"
                )
            return self._retained_history_external_lock_path
        return self.task_lock_root / f"{self.execution_hash(execution_id)}.lock"

    def _artifact_lock_path(self, execution_id: str, digest: str) -> Path:
        return (
            self.artifact_lock_root
            / self.execution_hash(execution_id)
            / f"{digest}.lock"
        )

    def _final_record_path(self, execution_id: str) -> Path:
        return (
            self.data_root
            / "final_ledger"
            / f"{self.execution_hash(execution_id)}.json"
        )

    def _seal_path(self, execution_id: str) -> Path:
        return self.seal_root / f"{self.execution_hash(execution_id)}.json"

    @staticmethod
    def _seal_for_record(
        record: FinalLedgerRecord,
        head: LedgerHead,
    ) -> TaskLedgerSeal:
        if head.transaction_sha256 is None:
            raise LedgerConflictError("cannot seal an empty task ledger")
        return TaskLedgerSeal(
            schema_version=STORE_SCHEMA_VERSION,
            task_execution_id=record.task_execution_id,
            final_record_id=record.final_record_id,
            final_record_sha256=canonical_sha256(record),
            ledger_sequence=head.sequence,
            transaction_sha256=head.transaction_sha256,
            generation=head.generation,
            sealed_at_unix_ms=record.finalized_at_unix_ms,
        )

    def _ensure_finalization_seal_locked(
        self,
        record: FinalLedgerRecord,
        head: LedgerHead,
    ) -> TaskLedgerSeal:
        expected = self._seal_for_record(record, head)
        path = self._seal_path(record.task_execution_id)
        if path.exists():
            try:
                existing = TaskLedgerSeal.model_validate_json(
                    _read_pinned_regular_file(
                        path,
                        max_bytes=self.max_transaction_bytes,
                    )
                )
            except Exception as exc:
                raise LedgerCorruptionError(
                    "task finalization seal is corrupt"
                ) from exc
            if existing != expected:
                raise LedgerConflictError(
                    "task finalization seal conflicts with FinalLedger"
                )
            return existing
        try:
            _atomic_write_bytes(
                path,
                canonical_json_bytes(expected),
                fault_injector=self.fault_injector,
                stage="task_seal",
            )
        except Exception as exc:
            self._invalidate_live_task_volatile_state(record.task_execution_id)
            raise StoreUnavailableError("task finalization seal commit failed") from exc
        return expected

    def _validate_finalization_seal(self, record: FinalLedgerRecord) -> TaskLedgerSeal:
        with _WriterFileLock(self._task_lock_path(record.task_execution_id)):
            return self._validate_finalization_seal_locked(record)

    def _validate_finalization_seal_locked(
        self,
        record: FinalLedgerRecord,
    ) -> TaskLedgerSeal:
        path = self._seal_path(record.task_execution_id)
        try:
            seal = TaskLedgerSeal.model_validate_json(
                _read_pinned_regular_file(
                    path,
                    max_bytes=self.max_transaction_bytes,
                )
            )
        except Exception as exc:
            raise LedgerCorruptionError(
                "task finalization seal is missing or corrupt"
            ) from exc
        if (
            seal.task_execution_id != record.task_execution_id
            or seal.final_record_id != record.final_record_id
            or seal.final_record_sha256 != canonical_sha256(record)
            or seal.ledger_sequence != record.last_ledger_sequence
        ):
            raise LedgerConflictError(
                "task finalization seal conflicts with FinalLedger"
            )
        if self.task_path(record.task_execution_id).is_dir():
            ledger = self._ledger_for(record.task_execution_id)
            with ledger._thread_lock:
                report, _transactions = ledger._recover_live_or_disk_locked(
                    apply_repairs=False
                )
            head = report.recovered_head
            if (
                seal.ledger_sequence != head.sequence
                or seal.transaction_sha256 != head.transaction_sha256
                or seal.generation != head.generation
            ):
                raise LedgerConflictError(
                    "task finalization seal conflicts with canonical head"
                )
        return seal

    def _ledger_for(self, execution_id: str) -> ImmutableJsonLedger:
        return ImmutableJsonLedger(
            self.task_path(execution_id),
            ledger_id=execution_id,
            ledger_kind="task",
            max_transaction_bytes=self.max_transaction_bytes,
            fault_injector=self.fault_injector,
            writer_lock_path=self._task_lock_path(execution_id),
            trusted_runtime_root=self.data_root,
        )

    def _load_live_ledger_locked(
        self,
        execution_id: str,
        *,
        apply_repairs: bool = False,
    ) -> tuple[ImmutableJsonLedger, RecoveryReport, tuple[LedgerTransaction, ...]]:
        task_path = self.task_path(execution_id)
        if self._deleting_path(execution_id).exists():
            raise LedgerSealedError("TaskExecution live cleanup is in progress")
        if not task_path.is_dir() or task_path.is_symlink():
            raise LedgerConflictError("canonical task ledger does not exist")
        if not (task_path / "ledger").is_dir():
            raise LedgerCorruptionError("canonical task ledger directory is missing")
        ledger = self._ledger_for(execution_id)
        with ledger._thread_lock:
            report, transactions = ledger._recover_live_or_disk_locked(
                apply_repairs=apply_repairs
            )
        return ledger, report, transactions

    def _require_mutable_task_locked(
        self,
        execution_id: str,
        task_projection,
    ) -> None:
        if (
            self._seal_path(execution_id).exists()
            or self._final_record_path(execution_id).exists()
            or (
                task_projection.task_execution is not None
                and task_projection.task_execution.lifecycle_state
                is TaskLifecycleState.TERMINAL
            )
        ):
            raise LedgerSealedError("TaskExecution is terminal or finalized")

    @counted("store.task-read-transactions")
    @probed("store.read-transactions")
    def read_transactions(self, execution_id: str) -> tuple[LedgerTransaction, ...]:
        mutation_state = self._task_mutation_session_state(execution_id)
        if mutation_state is not None:
            record_timing_operation("store.read-mutation-hit", 0)
            record_probe_metric(
                "store.read-transactions.mutation-hit",
                units=len(mutation_state.transactions),
            )
            return mutation_state.transactions
        ledger = self._ledger_for(execution_id)
        live = ledger._live_state()
        snapshot = None if live is None else live.snapshot()
        if snapshot is not None:
            transactions, head = snapshot
            self._populate_read_scope(
                execution_id, transactions=transactions, head=head,
                ledger_root=ledger.ledger_root,
            )
            record_probe_metric("store.read-transactions.live-hit", units=len(transactions))
            return transactions
        state = getattr(self._read_scope_local, "state", None)
        if (
            state is not None
            and state["execution_id"] == execution_id
            and state["transactions"] is not None
        ):
            local_revision = self._local_mutation_revision(execution_id)
            if local_revision != state["local_revision"]:
                state["transactions"] = None
                state["signature"] = None
            elif time.monotonic() - state["verified_at"] < 1.0:
                record_timing_operation("store.read-scope-hit", 0)
                record_probe_metric(
                    "store.read-transactions.scope-hit",
                    units=len(state["transactions"]),
                )
                return state["transactions"]
        if (
            state is not None
            and state["execution_id"] == execution_id
            and state["transactions"] is not None
        ):
            with _WriterFileLock(self._task_lock_path(execution_id)):
                ledger = self._ledger_for(execution_id)
                head = ledger._read_head_projection()
                if head is not None and ledger.ledger_root.is_dir():
                    signature = (
                        head.sequence,
                        head.transaction_sha256,
                        head.generation,
                        ledger.ledger_root.stat().st_mtime_ns,
                    )
                    if signature == state["signature"]:
                        state["verified_at"] = time.monotonic()
                        record_timing_operation("store.read-head-validated", 0)
                        record_probe_metric(
                            "store.read-transactions.head-hit",
                            units=len(state["transactions"]),
                        )
                        return state["transactions"]
                state["transactions"] = None
                state["signature"] = None
        with _WriterFileLock(self._task_lock_path(execution_id)):
            ledger, report, transactions = self._load_live_ledger_locked(execution_id)
            record_timing_operation("store.read-full-recovery", 0)
            record_probe_metric(
                "store.read-transactions.full-recovery",
                units=len(transactions),
            )
            self._populate_read_scope(
                execution_id,
                transactions=transactions,
                head=report.recovered_head,
                ledger_root=ledger.ledger_root,
            )
            return transactions

    def load_head(self, execution_id: str) -> LedgerHead:
        mutation_state = self._task_mutation_session_state(execution_id)
        if mutation_state is not None:
            transaction = (
                mutation_state.transactions[-1]
                if mutation_state.transactions
                else None
            )
            return LedgerHead(
                schema_version=STORE_SCHEMA_VERSION,
                ledger_id=execution_id,
                ledger_kind="task",
                sequence=(transaction.sequence if transaction is not None else 0),
                transaction_sha256=(
                    transaction.transaction_sha256
                    if transaction is not None
                    else None
                ),
                generation=(transaction.generation if transaction is not None else 0),
                updated_at_unix_ms=(
                    transaction.committed_at_unix_ms
                    if transaction is not None
                    else 0
                ),
            )
        head = self._ledger_for(execution_id)._try_live_head()
        if head is not None:
            return head
        with _WriterFileLock(self._task_lock_path(execution_id)):
            _ledger, report, _transactions = self._load_live_ledger_locked(execution_id)
            return report.recovered_head

    @contextmanager
    def _finalization_fence(
        self,
        execution_id: str,
        *,
        startup_source_head_sha256: str | None = None,
    ):
        startup_fence = (
            self._startup_runtime_fence()
            if startup_source_head_sha256 is None
            else self._startup_recovery_mutation_fence(
                operation="task.finalization.seal",
                target_ref=execution_id,
                source_head_sha256=startup_source_head_sha256,
            )
        )
        with startup_fence:
            task_path = self.task_path(execution_id)
            with _WriterFileLock(self._task_lock_path(execution_id)):
                with _PinnedDirectoryAuthority(
                    (task_path, task_path / "ledger"), create=False
                ):
                    _ledger, report, transactions = self._load_live_ledger_locked(
                        execution_id
                    )
                    task_projection, inbox_projection = self._current_task_projection_state(
                        execution_id, transactions,
                    )[1]
                    yield task_projection, inbox_projection, report.recovered_head

    def has_live_task(self, execution_id: str) -> bool:
        return (
            self.task_path(execution_id).is_dir()
            or self._deleting_path(execution_id).is_dir()
        )

    @staticmethod
    def _has_windows_reparse_point(path: Path) -> bool:
        path_stat = path.lstat()
        attributes = getattr(path_stat, "st_file_attributes", 0)
        reparse_tag = getattr(path_stat, "st_reparse_tag", 0)
        reparse_attribute = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
        return bool(attributes & reparse_attribute or reparse_tag)

    @staticmethod
    def _is_redirected_path(path: Path) -> bool:
        is_junction = getattr(path, "is_junction", None)
        if path.is_symlink() or bool(is_junction is not None and is_junction()):
            return True
        try:
            return TaskExecutionStore._has_windows_reparse_point(path)
        except FileNotFoundError:
            return False

    @staticmethod
    def _same_direct_path(left: Path, right: Path) -> bool:
        return os.path.normcase(str(left)) == os.path.normcase(str(right))

    def _validate_direct_inventory_directory(
        self,
        path: Path,
        *,
        label: str,
        expected_parent: Path | None = None,
    ) -> None:
        try:
            if self._is_redirected_path(path) or not path.is_dir():
                raise LedgerCorruptionError(f"{label} is missing or redirected")
            resolved = path.resolve(strict=True)
            direct = path.absolute()
            if not self._same_direct_path(resolved, direct):
                raise LedgerCorruptionError(
                    f"{label} is not a direct physical directory"
                )
            if expected_parent is not None:
                resolved_parent = expected_parent.resolve(strict=True)
                if (
                    path.parent != expected_parent
                    or not self._same_direct_path(resolved.parent, resolved_parent)
                ):
                    raise LedgerCorruptionError(
                        f"{label} is not directly contained by its authority root"
                    )
        except LedgerCorruptionError:
            raise
        except OSError as exc:
            raise StoreUnavailableError(f"failed to inspect {label}") from exc

    def _validate_inventory_roots(self) -> None:
        try:
            configured_resolved = self._configured_data_root.resolve(strict=True)
            if (
                self._is_redirected_path(self._configured_data_root)
                or not self._configured_data_root.is_dir()
                or not self._same_direct_path(
                    configured_resolved,
                    self._configured_data_root.absolute(),
                )
                or not self._same_direct_path(configured_resolved, self.data_root)
            ):
                raise LedgerCorruptionError(
                    "durable data root is not a direct physical directory"
                )
        except LedgerCorruptionError:
            raise
        except OSError as exc:
            raise StoreUnavailableError(
                "failed to inspect the durable data root"
            ) from exc

        self._validate_direct_inventory_directory(
            self.task_root,
            label="TaskExecution root",
            expected_parent=self.data_root,
        )
        for control_root in (
            self.artifact_lock_root,
            self.task_lock_root,
            self.seal_root,
        ):
            self._validate_direct_inventory_directory(
                control_root,
                label=f"TaskExecution control root {control_root.name}",
                expected_parent=self.task_root,
            )
        self._validate_direct_inventory_directory(
            self._startup_gate.journal_root,
            label="startup authority journal root",
            expected_parent=self.task_lock_root,
        )
        final_root = self.data_root / "final_ledger"
        try:
            final_root_present = final_root.exists()
            final_root_redirected = self._is_redirected_path(final_root)
        except OSError as exc:
            raise StoreUnavailableError(
                "failed to inspect the FinalLedger root"
            ) from exc
        if final_root_present or final_root_redirected:
            self._validate_direct_inventory_directory(
                final_root,
                label="FinalLedger root",
                expected_parent=self.data_root,
            )

    @contextmanager
    def _inventory_root_authority(self):
        paths = [
            self.data_root,
            self.task_root,
            self.artifact_lock_root,
            self.task_lock_root,
            self.seal_root,
            self.quarantine_root,
        ]
        final_root = self.data_root / "final_ledger"
        if final_root.exists() or self._is_redirected_path(final_root):
            paths.append(final_root)
        with _PinnedDirectoryAuthority(paths, create=False) as authority:
            self._validate_inventory_roots()
            yield authority
            authority.verify()

    def _validate_control_inventory_entries(self) -> None:
        try:
            lock_entries = tuple(self.task_lock_root.iterdir())
            artifact_lock_entries = tuple(self.artifact_lock_root.iterdir())
            seal_entries = tuple(self.seal_root.iterdir())
        except OSError as exc:
            raise StoreUnavailableError(
                "failed to inspect TaskExecution control roots"
            ) from exc
        for entry in lock_entries:
            if entry.name == "startup-authority-journal":
                if self._is_redirected_path(entry) or not entry.is_dir():
                    raise LedgerCorruptionError(
                        "TaskExecution lock root contains a non-canonical entry"
                    )
                continue
            elif entry.name in {
                "startup-authority.lock",
                "startup-authority-state.json",
            }:
                valid_name = True
            else:
                valid_name = re.fullmatch(r"[0-9a-f]{64}\.lock", entry.name) is not None
            if (
                not valid_name
                or self._is_redirected_path(entry)
                or not entry.is_file()
            ):
                raise LedgerCorruptionError(
                    "TaskExecution lock root contains a non-canonical entry"
                )
        try:
            journal_entries = tuple(self._startup_gate.journal_root.iterdir())
        except OSError as exc:
            raise StoreUnavailableError(
                "failed to inspect startup authority journal"
            ) from exc
        for entry in journal_entries:
            if (
                _STARTUP_JOURNAL_RECORD_RE.fullmatch(entry.name) is None
                or self._is_redirected_path(entry)
                or not entry.is_file()
            ):
                raise LedgerCorruptionError(
                    "startup authority journal contains a non-canonical entry"
                )
        for entry in artifact_lock_entries:
            if (
                re.fullmatch(r"[0-9a-f]{64}", entry.name) is None
                or self._is_redirected_path(entry)
                or not entry.is_dir()
            ):
                raise LedgerCorruptionError(
                    "TaskExecution artifact lock root contains a non-canonical entry"
                )
            for child in entry.iterdir():
                if (
                    re.fullmatch(r"[0-9a-f]{64}\.lock", child.name) is None
                    or self._is_redirected_path(child)
                    or not child.is_file()
                ):
                    raise LedgerCorruptionError(
                        "TaskExecution artifact lock root contains a temporary entry"
                    )
        for entry in seal_entries:
            if (
                re.fullmatch(r"[0-9a-f]{64}\.json", entry.name) is None
                or self._is_redirected_path(entry)
                or not entry.is_file()
            ):
                raise LedgerCorruptionError(
                    "TaskExecution seal root contains a non-canonical entry"
                )

    def _validate_task_local_inventory_entries(self, task_dir: Path) -> None:
        try:
            entries = tuple(task_dir.iterdir())
        except OSError as exc:
            raise StoreUnavailableError(
                "failed to inspect the canonical live task directory"
            ) from exc
        for entry in entries:
            is_regular_file = (
                entry.name in _TASK_LOCAL_REGULAR_FILES
                or _CORRUPT_CHECKPOINT_RE.fullmatch(entry.name) is not None
            )
            try:
                redirected = self._is_redirected_path(entry)
                if is_regular_file:
                    valid = not redirected and entry.is_file()
                elif entry.name in _TASK_LOCAL_DIRECTORIES:
                    valid = not redirected and entry.is_dir()
                else:
                    valid = False
            except OSError as exc:
                raise StoreUnavailableError(
                    "failed to inspect a task-local inventory entry"
                ) from exc
            if not valid:
                raise LedgerCorruptionError(
                    "canonical live task contains a non-canonical, redirected, "
                    "or temporary entry"
                )

    @staticmethod
    def _read_optional_inventory_record(path: Path, model_type, *, label: str):
        try:
            redirected = TaskExecutionStore._is_redirected_path(path)
            if not path.exists():
                if redirected:
                    raise ValueError(f"{label} is a broken redirected path")
                return None
            if (
                redirected or not path.is_file()
            ):
                raise ValueError(f"{label} is not a canonical file")
            return model_type.model_validate_json(
                _read_pinned_regular_file(
                    path,
                    max_bytes=DEFAULT_MAX_TRANSACTION_BYTES,
                )
            )
        except (OSError, ValueError, TypeError, ValidationError) as exc:
            raise LedgerCorruptionError(f"{label} is corrupt") from exc

    def _validate_inventory_final_state(
        self,
        execution_id: str,
        *,
        head: LedgerHead,
        task_projection,
    ) -> None:
        seal = self._read_optional_inventory_record(
            self._seal_path(execution_id),
            TaskLedgerSeal,
            label="task finalization seal",
        )
        final_record = self._read_optional_inventory_record(
            self._final_record_path(execution_id),
            FinalLedgerRecord,
            label="FinalLedger record",
        )
        task_execution = task_projection.task_execution
        is_terminal = (
            task_execution is not None
            and task_execution.lifecycle_state is TaskLifecycleState.TERMINAL
        )
        if (seal is not None or final_record is not None) and not is_terminal:
            raise LedgerCorruptionError(
                "sealed or finalized live task lacks a terminal projection"
            )
        if seal is not None:
            if (
                seal.task_execution_id != execution_id
                or seal.ledger_sequence != head.sequence
                or seal.transaction_sha256 != head.transaction_sha256
                or seal.generation != head.generation
                or task_execution is None
                or task_execution.final_ledger_record_id != seal.final_record_id
            ):
                raise LedgerCorruptionError(
                    "task finalization seal conflicts with the canonical live ledger"
                )
        if final_record is None:
            return
        if seal is None:
            raise LedgerCorruptionError(
                "live FinalLedger record lacks its durable task seal"
            )
        if (
            final_record.task_execution_id != execution_id
            or seal.final_record_id != final_record.final_record_id
            or seal.final_record_sha256 != canonical_sha256(final_record)
            or seal.ledger_sequence != final_record.last_ledger_sequence
        ):
            raise LedgerCorruptionError(
                "FinalLedger record conflicts with its canonical live task seal"
            )
        main_agent = task_projection.main_agent
        if task_execution is None or main_agent is None:
            raise LedgerCorruptionError(
                "live FinalLedger record lacks terminal Task/Main projections"
            )
        live_agent_sessions = tuple(
            session
            for session in task_projection.agent_sessions
            if session.state not in {AgentSessionState.RELEASED, AgentSessionState.LOST}
        )
        try:
            final_record.validate_against_task_execution_and_main_agent(
                task_execution=task_execution,
                main_agent=main_agent,
                live_agent_sessions=live_agent_sessions,
            )
        except ValueError as exc:
            raise LedgerCorruptionError(
                "FinalLedger record conflicts with canonical live projections"
            ) from exc

    def _inventory_execution_id(self, task_dir: Path) -> str:
        execution_id, _identity = self._inventory_execution(task_dir)
        return execution_id

    def _inventory_execution(
        self,
        task_dir: Path,
    ) -> tuple[str, _DirectoryIdentity]:
        ledger_root = task_dir / "ledger"
        if (
            task_dir.parent != self.task_root
            or _CANONICAL_TASK_DIRECTORY_RE.fullmatch(task_dir.name) is None
        ):
            raise LedgerCorruptionError("canonical task inventory path is invalid")
        with (
            _WriterFileLock(self.task_lock_root / f"{task_dir.name}.lock"),
            _PinnedDirectoryAuthority((task_dir, ledger_root), create=False) as authority,
        ):
            execution_id = self._inventory_execution_id_authority_held(task_dir)
            identity = authority.identity_for(task_dir)
            authority.verify()
            return execution_id, identity

    def _inventory_execution_id_authority_held(self, task_dir: Path) -> str:
        from .projections import ProjectionError, fold_task_projections

        ledger_root = task_dir / "ledger"
        try:
            if (
                self._is_redirected_path(task_dir)
                or not task_dir.is_dir()
                or task_dir.resolve().parent != self.task_root.resolve()
            ):
                raise LedgerCorruptionError(
                    "canonical task entry is not a contained directory"
                )
            self._validate_task_local_inventory_entries(task_dir)
            if self._is_redirected_path(ledger_root) or not ledger_root.is_dir():
                raise LedgerCorruptionError(
                    "canonical task ledger directory is missing or redirected"
                )
            ledger_entries = tuple(sorted(ledger_root.iterdir()))
        except LedgerCorruptionError:
            raise
        except OSError as exc:
            raise StoreUnavailableError("failed to inspect live task ledger") from exc

        transaction_paths: list[Path] = []
        for path in ledger_entries:
            if (
                self._is_redirected_path(path)
                or not path.is_file()
                or _TRANSACTION_FILE_RE.fullmatch(path.name) is None
            ):
                raise LedgerCorruptionError(
                    "task ledger contains a non-canonical or temporary entry"
                )
            transaction_paths.append(path)
        if not transaction_paths:
            raise LedgerCorruptionError(
                "canonical live task has no immutable identity transaction"
            )

        first_path = transaction_paths[0]
        try:
            with _PinnedRegularFileAuthority(
                first_path,
                max_bytes=self.max_transaction_bytes,
            ) as authority:
                first = LedgerTransaction.model_validate_json(
                    authority.read_bytes()
                )
                match = _TRANSACTION_FILE_RE.fullmatch(first_path.name)
                if (
                    match is None
                    or int(match.group(1)) != 1
                    or first.sequence != 1
                    or match.group(2) != first.transaction_sha256
                    or first.ledger_kind != "task"
                ):
                    raise ValueError("first transaction identity is not canonical")
                authority.verify()
        except (OSError, ValueError, TypeError, ValidationError) as exc:
            raise LedgerCorruptionError(
                "canonical live task identity transaction is corrupt"
            ) from exc

        execution_id = first.ledger_id
        if self.execution_hash(execution_id) != task_dir.name:
            raise LedgerCorruptionError(
                "task directory hash does not match its immutable ledger identity"
            )
        ledger = self._ledger_for(execution_id)
        try:
            with ledger._thread_lock:
                report, transactions = ledger._recover_live_or_disk_locked(
                    apply_repairs=False
                )
            task_projection, _inbox_projection = fold_task_projections(
                execution_id=execution_id,
                transactions=transactions,
            )
        except LedgerCorruptionError:
            raise
        except (OSError, ValueError, TypeError, ValidationError, ProjectionError) as exc:
            raise LedgerCorruptionError(
                "canonical live task ledger or projection is corrupt"
            ) from exc
        if (
            report.disposition is RecoveryDisposition.TAIL_REPAIRED
            or report.quarantined_tail_files
        ):
            raise LedgerCorruptionError(
                "canonical live task has a corrupt or repairable ledger tail"
            )
        if report.recovered_head.sequence == 0:
            raise LedgerCorruptionError("canonical live task ledger is empty")
        self._validate_inventory_final_state(
            execution_id,
            head=report.recovered_head,
            task_projection=task_projection,
        )
        return execution_id

    def list_live_execution_ids(self) -> tuple[str, ...]:
        """Enumerate canonical TaskExecution snapshots under their writer fences."""

        with self._inventory_root_authority():
            return self._list_live_execution_ids_authority_held()

    def _list_live_execution_ids_authority_held(self) -> tuple[str, ...]:
        self._validate_control_inventory_entries()
        try:
            entries = tuple(sorted(self.task_root.iterdir(), key=lambda path: path.name))
        except OSError as exc:
            raise StoreUnavailableError("failed to scan the live task root") from exc

        execution_ids: list[str] = []
        seen_execution_ids: set[str] = set()
        seen_directories: set[_DirectoryIdentity] = set()
        for entry in entries:
            if entry.name in _TASK_ROOT_CONTROL_DIRECTORIES:
                try:
                    if self._is_redirected_path(entry) or not entry.is_dir():
                        raise LedgerCorruptionError(
                            "task root control entry is not a canonical directory"
                        )
                except OSError as exc:
                    raise StoreUnavailableError(
                        "failed to inspect the task root control directories"
                    ) from exc
                continue
            deleting_match = _DELETING_TASK_DIRECTORY_RE.fullmatch(entry.name)
            if (
                deleting_match is None
                and _CANONICAL_TASK_DIRECTORY_RE.fullmatch(entry.name) is None
            ):
                raise LedgerCorruptionError(
                    "task root contains a non-canonical or temporary entry"
                )
            directory_hash = deleting_match.group(1) if deleting_match else entry.name
            task_dir = self.task_root / directory_hash
            deleting = self.task_root / f".deleting-{directory_hash}"
            with _WriterFileLock(self.task_lock_root / f"{directory_hash}.lock"):
                if deleting.exists() or self._is_redirected_path(deleting):
                    raise LedgerCorruptionError(
                        "live task cleanup tombstone must be recovered before enumeration"
                    )
                if self._is_redirected_path(task_dir):
                    raise LedgerCorruptionError("canonical task entry is redirected")
                if not task_dir.exists():
                    # Cleanup may finish after root enumeration but before this lock.
                    record = self._read_optional_inventory_record(
                        self.data_root / "final_ledger" / f"{directory_hash}.json",
                        FinalLedgerRecord,
                        label="FinalLedger record",
                    )
                    if (
                        record is None
                        or self.execution_hash(record.task_execution_id) != directory_hash
                    ):
                        raise LedgerCorruptionError(
                            "canonical live task disappeared without FinalLedger authority"
                        )
                    self._validate_finalization_seal(record)
                    continue
                if deleting_match is not None:
                    raise LedgerCorruptionError("cleanup tombstone returned to live state")
                execution_id, directory_identity = self._inventory_execution(task_dir)
            if (
                execution_id in seen_execution_ids
                or directory_identity in seen_directories
            ):
                raise LedgerCorruptionError(
                    "live task inventory contains a duplicate TaskExecution"
                )
            seen_execution_ids.add(execution_id)
            seen_directories.add(directory_identity)
            execution_ids.append(execution_id)
        return tuple(sorted(execution_ids))

    def _startup_authority_snapshot(
        self,
        execution_id: str,
    ) -> tuple[str, TaskLifecycleState | None, str | None, str | None]:
        task_path = self.task_path(execution_id)
        with (
            self._inventory_root_authority(),
            _WriterFileLock(self._task_lock_path(execution_id)),
            _PinnedDirectoryAuthority(
                (task_path, task_path / "ledger"), create=False
            ) as authority,
        ):
            snapshot = self._startup_authority_snapshot_authority_held(
                execution_id,
                directory_identity=authority.identity_for(task_path),
            )
            authority.verify()
            return snapshot

    def _startup_authority_snapshot_authority_held(
        self,
        execution_id: str,
        *,
        directory_identity: _DirectoryIdentity,
    ) -> tuple[str, TaskLifecycleState | None, str | None, str | None]:
        """Read one task's canonical startup authority under its writer fence."""

        from .projections import fold_task_projections

        self._validate_inventory_roots()
        task_path = self.task_path(execution_id)
        task_lock_path = self._task_lock_path(execution_id)
        try:
            if self._is_redirected_path(task_lock_path):
                raise LedgerCorruptionError(
                    "TaskExecution startup writer fence is redirected"
                )
        except OSError as exc:
            raise StoreUnavailableError(
                "failed to inspect the TaskExecution startup writer fence"
            ) from exc
        with _WriterFileLock(task_lock_path):
            if self._inventory_execution_id(task_path) != execution_id:
                raise LedgerCorruptionError(
                    "TaskExecution startup inventory identity changed"
                )
            ledger = self._ledger_for(execution_id)
            with ledger._thread_lock:
                report, transactions = ledger._recover_live_or_disk_locked(
                    apply_repairs=False
                )
            task_projection, _inbox_projection = fold_task_projections(
                execution_id=execution_id,
                transactions=transactions,
            )
            seal = self._read_optional_inventory_record(
                self._seal_path(execution_id),
                TaskLedgerSeal,
                label="task finalization seal",
            )
            final_record = self._read_optional_inventory_record(
                self._final_record_path(execution_id),
                FinalLedgerRecord,
                label="FinalLedger record",
            )
            task_execution = task_projection.task_execution
            fingerprint = canonical_sha256(
                {
                    "execution_id": execution_id,
                    "task_directory": task_path.name,
                    "task_directory_device": directory_identity.volume_or_device,
                    "task_directory_inode": directory_identity.file_id,
                    "head": report.recovered_head.model_dump(mode="json"),
                    "task_projection_sha256": (
                        canonical_sha256(task_projection)
                    ),
                    "seal_sha256": (
                        canonical_sha256(seal) if seal is not None else None
                    ),
                    "final_record_sha256": (
                        canonical_sha256(final_record)
                        if final_record is not None
                        else None
                    ),
                }
            )
            return (
                fingerprint,
                (
                    task_execution.lifecycle_state
                    if task_execution is not None
                    else None
                ),
                (
                    task_execution.final_ledger_record_id
                    if task_execution is not None
                    else None
                ),
                (
                    final_record.final_record_id
                    if final_record is not None
                    else None
                ),
            )

    def _task_directory_identity(self, execution_id: str) -> str:
        task_path = self.task_path(execution_id)
        with (
            self._inventory_root_authority(),
            _WriterFileLock(self._task_lock_path(execution_id)),
            _PinnedDirectoryAuthority(
                (task_path, task_path / "ledger"), create=False
            ) as authority,
        ):
            if self._inventory_execution_id_authority_held(task_path) != execution_id:
                raise LedgerCorruptionError("TaskExecution directory identity changed")
            identity = authority.identity_for(task_path)
            authority.verify()
            return canonical_sha256(
                {
                    "task_execution_id": execution_id,
                    "directory_name": task_path.name,
                    "volume_or_device": identity.volume_or_device,
                    "file_id": identity.file_id,
                }
            )

    def _deleting_path(self, execution_id: str) -> Path:
        return self.task_root / f".deleting-{self.execution_hash(execution_id)}"

    def commit(
        self,
        execution_id: str,
        events: Iterable[LedgerEvent],
        *,
        expected_sequence: int,
        expected_generation: int,
        idempotency_key: str,
        committed_at_unix_ms: int | None = None,
        new_generation: int | None = None,
    ) -> LedgerTransaction:
        if self._task_mutation_session_state(execution_id) is not None:
            return self._commit_path_authority_held(
                execution_id,
                events,
                expected_sequence=expected_sequence,
                expected_generation=expected_generation,
                idempotency_key=idempotency_key,
                committed_at_unix_ms=committed_at_unix_ms,
                new_generation=new_generation,
            )
        with self._startup_runtime_fence():
            return self._commit_startup_gate_held(
                execution_id,
                events,
                expected_sequence=expected_sequence,
                expected_generation=expected_generation,
                idempotency_key=idempotency_key,
                committed_at_unix_ms=committed_at_unix_ms,
                new_generation=new_generation,
            )

    def _commit_startup_gate_held(
        self,
        execution_id: str,
        events: Iterable[LedgerEvent],
        *,
        expected_sequence: int,
        expected_generation: int,
        idempotency_key: str,
        committed_at_unix_ms: int | None = None,
        new_generation: int | None = None,
    ) -> LedgerTransaction:
        with self._task_mutation_session(
            execution_id,
            startup_authority_held=True,
        ):
            return self._commit_path_authority_held(
                execution_id,
                events,
                expected_sequence=expected_sequence,
                expected_generation=expected_generation,
                idempotency_key=idempotency_key,
                committed_at_unix_ms=committed_at_unix_ms,
                new_generation=new_generation,
            )

    def _commit_admission_recovery(
        self,
        execution_id: str,
        events: Iterable[LedgerEvent],
        *,
        expected_sequence: int,
        expected_generation: int,
        idempotency_key: str,
        committed_at_unix_ms: int | None,
        new_generation: int | None,
        source_head_sha256: str,
    ) -> LedgerTransaction:
        with self._startup_recovery_mutation_fence(
            operation="task.admission.recover",
            target_ref=execution_id,
            source_head_sha256=source_head_sha256,
        ):
            return self._commit_startup_gate_held(
                execution_id,
                events,
                expected_sequence=expected_sequence,
                expected_generation=expected_generation,
                idempotency_key=idempotency_key,
                committed_at_unix_ms=committed_at_unix_ms,
                new_generation=new_generation,
            )

    def _commit_lifecycle_recovery(
        self,
        execution_id: str,
        events: Iterable[LedgerEvent],
        *,
        expected_sequence: int,
        expected_generation: int,
        idempotency_key: str,
        committed_at_unix_ms: int | None,
        new_generation: int | None,
        target_ref: str,
        source_head_sha256: str,
    ) -> LedgerTransaction:
        with self._startup_recovery_mutation_fence(
            operation="lifecycle.effect.recover",
            target_ref=target_ref,
            source_head_sha256=source_head_sha256,
        ):
            return self._commit_startup_gate_held(
                execution_id,
                events,
                expected_sequence=expected_sequence,
                expected_generation=expected_generation,
                idempotency_key=idempotency_key,
                committed_at_unix_ms=committed_at_unix_ms,
                new_generation=new_generation,
            )

    @counted("store.task-commit")
    def _commit_path_authority_held(
        self,
        execution_id: str,
        events: Iterable[LedgerEvent],
        *,
        expected_sequence: int,
        expected_generation: int,
        idempotency_key: str,
        committed_at_unix_ms: int | None = None,
        new_generation: int | None = None,
    ) -> LedgerTransaction:
        state = self._task_mutation_session_state(execution_id)
        if state is None:
            raise StoreUnavailableError(
                "task commit requires its verified mutation session"
            )
        event_tuple = tuple(events)
        if not event_tuple:
            raise ValueError("a task ledger transaction requires at least one event")
        if any(
            event.task_execution_id not in (None, execution_id) for event in event_tuple
        ):
            raise LedgerConflictError("task event belongs to another TaskExecution")
        committed_at = (
            _now_ms() if committed_at_unix_ms is None else committed_at_unix_ms
        )
        prepared_events = _prepare_ledger_events(event_tuple)
        existing = state.idempotency_transactions.get(idempotency_key)
        if existing is not None:
            if existing.idempotency_payload_sha256 != prepared_events.idempotency_payload_sha256:
                raise IdempotencyConflictError()
            return existing
        task_execution = state.task_projection.task_execution
        if state.finalized:
            raise LedgerSealedError("FinalLedger already sealed this TaskExecution")
        if (
            task_execution is not None
            and task_execution.lifecycle_state is TaskLifecycleState.TERMINAL
        ):
            raise LedgerSealedError(
                "terminal TaskExecution ledger rejects new transactions"
            )
        current = state.transactions[-1] if state.transactions else None
        current_sequence = current.sequence if current is not None else 0
        current_generation = current.generation if current is not None else 0
        if expected_sequence != current_sequence:
            raise LedgerConflictError("expected ledger sequence is stale")
        if expected_generation != current_generation:
            raise LedgerConflictError("expected ledger generation is stale")
        resulting_generation = (
            current_generation if new_generation is None else new_generation
        )
        if not current_generation <= resulting_generation <= current_generation + 1:
            raise LedgerConflictError(
                "ledger generation must remain or advance by one"
            )
        candidate_event_ids = {event.event_id for event in event_tuple}
        if (
            len(candidate_event_ids) != len(event_tuple)
            or candidate_event_ids & state.event_ids
        ):
            raise LedgerConflictError("event ID is duplicated in canonical ledger")
        prepared = _prepare_ledger_transaction(
            prepared_events=prepared_events,
            ledger_id=execution_id,
            ledger_kind="task",
            sequence=current_sequence + 1,
            previous_transaction_sha256=(
                current.transaction_sha256 if current is not None else None
            ),
            generation=resulting_generation,
            idempotency_key=idempotency_key,
            committed_at_unix_ms=committed_at,
        )
        candidate = prepared.transaction
        from .projections import _advance_task_projection_fold_state

        candidate_fold_state, candidate_projections = (
            _advance_task_projection_fold_state(
                state.projection_fold_state,
                candidate,
            )
        )
        try:
            transaction = state.ledger._publish_prevalidated_transaction_locked(
                candidate, prepared=prepared,
            )
        except BaseException as publication_error:
            try:
                self._invalidate_read_scope(execution_id)
            except BaseException as invalidation_error:
                publication_error.add_note(
                    "read-scope invalidation after unknown publication failed: "
                    f"{invalidation_error}"
                )
            self._invalidate_live_task_volatile_state(execution_id)
            state.usable = False
            raise
        if transaction != candidate:
            mismatch = LedgerCorruptionError(
                "published transaction differs from its validated projection"
            )
            try:
                self._invalidate_read_scope(execution_id)
            except BaseException as invalidation_error:
                mismatch.add_note(
                    "read-scope invalidation after publication mismatch failed: "
                    f"{invalidation_error}"
                )
            self._invalidate_live_task_volatile_state(execution_id)
            state.usable = False
            raise mismatch
        self._invalidate_read_scope(execution_id)
        state.transactions = (*state.transactions, transaction)
        state.projection_fold_state = candidate_fold_state
        state.task_projection, state.inbox_projection = candidate_projections
        state.idempotency_transactions[idempotency_key] = transaction
        state.event_ids.update(candidate_event_ids)
        state.ledger._remember_live_append(state.transactions)
        self._current_task_projection_state(
            execution_id, state.transactions,
            accepted_state=(candidate_fold_state, candidate_projections),
        )
        self._populate_read_scope(
            execution_id,
            transactions=state.transactions,
            head=LedgerHead(
                schema_version=STORE_SCHEMA_VERSION,
                ledger_id=execution_id,
                ledger_kind="task",
                sequence=transaction.sequence,
                transaction_sha256=transaction.transaction_sha256,
                generation=transaction.generation,
                updated_at_unix_ms=transaction.committed_at_unix_ms,
            ),
            ledger_root=state.ledger.ledger_root,
        )
        if self._read_scope_matches_transactions(execution_id, state.transactions):
            read_state = self._read_scope_local.state
            read_state["task_projection_fold_state"] = candidate_fold_state
            read_state["task_projections"] = candidate_projections
        return transaction

    def canonical_projections(self, execution_id: str):
        mutation_state = self._task_mutation_session_state(execution_id)
        if mutation_state is not None:
            return (
                mutation_state.task_projection,
                mutation_state.inbox_projection,
            )
        transactions = self._ledger_for(execution_id)._try_live_transactions()
        if transactions is not None:
            return self._current_task_projection_state(execution_id, transactions)[1]
        with _WriterFileLock(self._task_lock_path(execution_id)):
            _ledger, _report, transactions = self._load_live_ledger_locked(execution_id)
            return self._current_task_projection_state(execution_id, transactions)[1]

    def read_projections(self, execution_id: str):
        """Read verified canonical state without repairing disposable files."""

        with self._startup_runtime_fence(), self.read_scope(execution_id):
            projections = self._read_projections_in_scope(execution_id)
            if projections is None:
                raise StoreUnavailableError("task projection read scope is absent")
            return projections

    def _read_projections_in_scope(self, execution_id: str):
        """Reuse an existing controller phase without changing startup access."""

        state = getattr(self._read_scope_local, "state", None)
        if state is None or state["execution_id"] != execution_id:
            return None
        from .projections import (
            InboxProjection,
            TaskProjection,
        )

        mutation_state = self._task_mutation_session_state(execution_id)
        if mutation_state is not None:
            return mutation_state.task_projection, mutation_state.inbox_projection
        transactions = self.read_transactions(execution_id)
        projections = self._read_scope_task_projections(execution_id, transactions)
        if projections is None:
            _fold_state, projections = self._current_task_projection_state(
                execution_id, transactions,
            )
        if (
            type(projections) is not tuple
            or len(projections) != 2
            or type(projections[0]) is not TaskProjection
            or type(projections[1]) is not InboxProjection
        ):
            raise LedgerCorruptionError("read scope contains invalid task projections")
        return projections

    def _write_projections_locked(
        self,
        execution_id: str,
        task_projection,
        inbox_projection,
    ) -> None:
        root = self.task_path(execution_id)
        if not root.is_dir() or self._deleting_path(execution_id).exists():
            return
        try:
            _atomic_write_bytes_if_changed(
                root / "projection.json",
                canonical_json_bytes(task_projection),
                fault_injector=self.fault_injector,
                stage="projection",
            )
            _atomic_write_bytes_if_changed(
                root / "inbox_projection.json",
                canonical_json_bytes(inbox_projection),
                fault_injector=self.fault_injector,
                stage="inbox_projection",
            )
        except Exception:
            # These files are disposable accelerators. Canonical decisions and
            # successful commits must not depend on projection write health.
            pass

    def rebuild_projections(self, execution_id: str):
        with self._startup_runtime_fence():
            return self._rebuild_projections_startup_gate_held(execution_id)

    def _rebuild_projections_startup_gate_held(self, execution_id: str):
        from .projections import fold_task_projections

        with _WriterFileLock(self._task_lock_path(execution_id)):
            _ledger, _report, transactions = self._load_live_ledger_locked(execution_id)
            task_projection, inbox_projection = fold_task_projections(
                execution_id=execution_id,
                transactions=transactions,
            )
            self._require_mutable_task_locked(execution_id, task_projection)
            self._write_projections_locked(
                execution_id,
                task_projection,
                inbox_projection,
            )
            return task_projection, inbox_projection

    def load_projections(self, execution_id: str):
        """Compatibility alias for the incremental, non-repairing projection read."""

        return self.read_projections(execution_id)

    def save_checkpoint(
        self,
        execution_id: str,
        *,
        expected_sequence: int,
        expected_generation: int,
        expected_checkpoint_payload_sha256: str | None,
        checkpoint_kind: str,
        payload: dict[str, JsonValue],
        artifact_refs: tuple[ArtifactRef, ...] = (),
        created_at_unix_ms: int | None = None,
    ) -> CheckpointRecord:
        with self._startup_runtime_fence():
            return self._save_checkpoint_startup_gate_held(
                execution_id,
                expected_sequence=expected_sequence,
                expected_generation=expected_generation,
                expected_checkpoint_payload_sha256=(
                    expected_checkpoint_payload_sha256
                ),
                checkpoint_kind=checkpoint_kind,
                payload=payload,
                artifact_refs=artifact_refs,
                created_at_unix_ms=created_at_unix_ms,
            )

    def _save_checkpoint_startup_gate_held(
        self,
        execution_id: str,
        *,
        expected_sequence: int,
        expected_generation: int,
        expected_checkpoint_payload_sha256: str | None,
        checkpoint_kind: str,
        payload: dict[str, JsonValue],
        artifact_refs: tuple[ArtifactRef, ...] = (),
        created_at_unix_ms: int | None = None,
    ) -> CheckpointRecord:
        if expected_checkpoint_payload_sha256 is not None and re.fullmatch(
            r"[0-9a-f]{64}", expected_checkpoint_payload_sha256
        ) is None:
            raise ValueError("expected checkpoint payload digest is invalid")

        with _WriterFileLock(self._task_lock_path(execution_id)):
            _ledger, report, transactions = self._load_live_ledger_locked(execution_id)
            task_projection, _inbox_projection = self._current_task_projection_state(
                execution_id, transactions,
            )[1]
            self._require_mutable_task_locked(execution_id, task_projection)
            head = report.recovered_head
            if (
                head.sequence != expected_sequence
                or head.generation != expected_generation
            ):
                raise LedgerConflictError("checkpoint fence is stale")
            checkpoint = CheckpointRecord(
                schema_version=STORE_SCHEMA_VERSION,
                ledger_id=execution_id,
                sequence=head.sequence,
                transaction_sha256=head.transaction_sha256,
                generation=head.generation,
                checkpoint_kind=checkpoint_kind,
                payload=payload,
                payload_sha256=canonical_sha256(payload),
                artifact_refs=artifact_refs,
                created_at_unix_ms=(
                    _now_ms() if created_at_unix_ms is None else created_at_unix_ms
                ),
            )
            encoded = canonical_json_bytes(checkpoint)
            if len(encoded) > self.max_checkpoint_bytes:
                raise CheckpointTooLargeError()
            checkpoint_path = self.task_path(execution_id) / "checkpoint.json"
            existing = self._checkpoint_predecessor_locked(execution_id, transactions)
            if existing is not None:
                # A response-loss retry of the same current-fence checkpoint is
                # idempotent even though its caller-generated timestamp may differ.
                if (
                    existing.sequence == checkpoint.sequence
                    and existing.transaction_sha256 == checkpoint.transaction_sha256
                    and existing.generation == checkpoint.generation
                    and existing.checkpoint_kind == checkpoint.checkpoint_kind
                    and existing.payload == checkpoint.payload
                    and existing.payload_sha256 == checkpoint.payload_sha256
                    and existing.artifact_refs == checkpoint.artifact_refs
                ):
                    return existing
                if existing.checkpoint_kind != checkpoint_kind:
                    raise LedgerConflictError(
                        "checkpoint slot is owned by another checkpoint kind"
                    )
                if (
                    expected_checkpoint_payload_sha256 is None
                    or existing.payload_sha256
                    != expected_checkpoint_payload_sha256
                ):
                    raise LedgerConflictError("checkpoint predecessor CAS is stale")
            elif expected_checkpoint_payload_sha256 is not None:
                raise LedgerConflictError("checkpoint predecessor is missing")
            self._invalidate_live_checkpoint(execution_id)
            try:
                _atomic_write_bytes(
                    checkpoint_path,
                    encoded,
                    fault_injector=self.fault_injector,
                    stage="checkpoint",
                )
            except Exception as exc:
                raise StoreUnavailableError() from exc
            self._cache_checkpoint(execution_id, lambda: checkpoint)
            return checkpoint

    def load_checkpoint(self, execution_id: str) -> CheckpointRecord | None:
        with self._startup_runtime_fence():
            return self._cache_checkpoint(
                execution_id, lambda: self._load_checkpoint_startup_gate_held(execution_id),
            )

    def _cache_checkpoint(self, execution_id: str, builder: Callable[[], CheckpointRecord | None]):
        return self._cached_live_value(
            execution_id, "store.live-checkpoint.v1", "current", builder,
            replace_namespace=True,
        )

    def _invalidate_live_checkpoint(self, execution_id: str) -> None:
        epoch = _active_live_epoch_for_root(self.data_root)
        if epoch is not None:
            epoch.invalidate_task_namespace(execution_id, "store.live-checkpoint.v1")

    def _checkpoint_predecessor_locked(
        self, execution_id: str, transactions: tuple[LedgerTransaction, ...],
    ) -> CheckpointRecord | None:
        def read() -> CheckpointRecord | None:
            path = self.task_path(execution_id) / "checkpoint.json"
            if not path.exists():
                return None
            try:
                with _PinnedRegularFileAuthority(path, max_bytes=self.max_checkpoint_bytes) as authority:
                    checkpoint = CheckpointRecord.model_validate_json(authority.read_bytes())
                    if not _checkpoint_matches_ledger_prefix(
                        checkpoint, execution_id=execution_id, transactions=transactions,
                    ):
                        raise ValueError("checkpoint does not match a durable ledger prefix")
                    return checkpoint
            except (OSError, ValueError, TypeError, ValidationError) as exc:
                raise LedgerCorruptionError("checkpoint predecessor is corrupt") from exc
        return self._cache_checkpoint(execution_id, read)

    def replace_checkpoint_payload(
        self,
        execution_id: str,
        *,
        expected_checkpoint: CheckpointRecord,
        payload: dict[str, JsonValue],
    ) -> CheckpointRecord:
        """Replace only the current checkpoint payload at its original ledger prefix."""

        with self._startup_runtime_fence():
            with _WriterFileLock(self._task_lock_path(execution_id)):
                _ledger, _report, transactions = self._load_live_ledger_locked(
                    execution_id
                )
                checkpoint_path = self.task_path(execution_id) / "checkpoint.json"
                current = self._checkpoint_predecessor_locked(execution_id, transactions)
                if current is None:
                    raise LedgerConflictError("checkpoint predecessor is missing")
                if current != expected_checkpoint:
                    raise LedgerConflictError("checkpoint predecessor CAS is stale")
                replacement = current.model_copy(
                    update={
                        "payload": payload,
                        "payload_sha256": canonical_sha256(payload),
                    }
                )
                encoded = canonical_json_bytes(replacement)
                if len(encoded) > self.max_checkpoint_bytes:
                    raise CheckpointTooLargeError()
                self._invalidate_live_checkpoint(execution_id)
                try:
                    _atomic_write_bytes(
                        checkpoint_path,
                        encoded,
                        fault_injector=self.fault_injector,
                        stage="checkpoint",
                    )
                except Exception as exc:
                    raise StoreUnavailableError() from exc
                self._cache_checkpoint(execution_id, lambda: replacement)
                return replacement

    def _load_checkpoint_startup_gate_held(
        self,
        execution_id: str,
    ) -> CheckpointRecord | None:
        with _WriterFileLock(self._task_lock_path(execution_id)):
            _ledger, report, transactions = self._load_live_ledger_locked(execution_id)
            transactions = self._reuse_recovered_read_scope_transactions(
                execution_id, transactions
            )
            cached_fold = self._read_scope_task_fold_state(execution_id, transactions)
            if cached_fold is None:
                task_projection, _inbox_projection = self._current_task_projection_state(
                    execution_id, transactions,
                )[1]
            else:
                _fold_state, (task_projection, _inbox_projection) = cached_fold
            writable = True
            try:
                self._require_mutable_task_locked(execution_id, task_projection)
            except LedgerSealedError:
                writable = False
            path = self.task_path(execution_id) / "checkpoint.json"
            if not path.exists():
                return None
            try:
                with _PinnedRegularFileAuthority(
                    path,
                    max_bytes=self.max_checkpoint_bytes,
                ) as authority:
                    checkpoint = CheckpointRecord.model_validate_json(
                        authority.read_bytes()
                    )
                    if not _checkpoint_matches_ledger_prefix(
                        checkpoint,
                        execution_id=execution_id,
                        transactions=transactions,
                    ):
                        raise ValueError(
                            "checkpoint does not match a durable ledger prefix"
                        )
                    authority.verify()
                    return checkpoint
            except (OSError, ValueError, TypeError, ValidationError):
                if writable:
                    corrupt = path.with_name(f"checkpoint.json.corrupt.{_now_ms()}")
                    try:
                        os.replace(path, corrupt)
                    except OSError:
                        pass
                return None

    def put_artifact(
        self,
        execution_id: str,
        content: bytes,
        *,
        media_type: str,
    ) -> ArtifactRef:
        with self._startup_runtime_fence():
            return self._put_artifact_startup_gate_held(
                execution_id,
                content,
                media_type=media_type,
            )

    def _put_artifact_startup_gate_held(
        self,
        execution_id: str,
        content: bytes,
        *,
        media_type: str,
    ) -> ArtifactRef:
        ticket = self._live_task_ticket(execution_id)
        if len(content) > self.max_artifact_bytes:
            raise ArtifactTooLargeError()
        digest = hashlib.sha256(content).hexdigest()
        artifact = ArtifactRef(
            artifact_ref=f"artifact:{digest}",
            sha256=digest,
            media_type=media_type,
            size_bytes=len(content),
        )
        artifact_root = self.task_path(execution_id) / "artifacts"
        blob_path = artifact_root / f"{digest}.blob"
        descriptor_path = artifact_root / f"{digest}.json"
        try:
            # The task writer already serializes all artifact descriptor/blob
            # publication across instances; a second per-digest lock adds no fence.
            with _WriterFileLock(self._task_lock_path(execution_id)):
                _ledger, _report, transactions = self._load_live_ledger_locked(
                    execution_id
                )
                projection_state = self._current_task_projection_state(
                    execution_id, transactions
                )
                task_projection, _inbox_projection = projection_state[1]
                self._require_mutable_task_locked(execution_id, task_projection)
                if self._cached_live_artifact(execution_id, artifact) is not None:
                    return artifact
                if descriptor_path.exists():
                    try:
                        with _PinnedRegularFileAuthority(
                            descriptor_path,
                            max_bytes=self.max_checkpoint_bytes,
                        ) as descriptor_authority:
                            existing_descriptor = ArtifactRef.model_validate_json(
                                descriptor_authority.read_bytes()
                            )
                            descriptor_authority.verify()
                    except (OSError, ValueError, TypeError, ValidationError) as exc:
                        raise LedgerCorruptionError(
                            "artifact descriptor is corrupt"
                        ) from exc
                    if existing_descriptor != artifact:
                        raise LedgerConflictError(
                            "artifact digest is already bound to another descriptor"
                        )
                if blob_path.exists():
                    with _PinnedRegularFileAuthority(
                        blob_path,
                        max_bytes=self.max_artifact_bytes,
                    ) as blob_authority:
                        existing = blob_authority.read_bytes()
                        if (
                            len(existing) != artifact.size_bytes
                            or hashlib.sha256(existing).hexdigest() != digest
                        ):
                            raise LedgerCorruptionError(
                                "artifact digest collision or corruption"
                            )
                        blob_authority.verify()
                else:
                    _atomic_write_bytes(
                        blob_path,
                        content,
                        fault_injector=self.fault_injector,
                        stage="artifact_blob",
                    )
                if not descriptor_path.exists():
                    _atomic_write_bytes(
                        descriptor_path,
                        canonical_json_bytes(artifact),
                        fault_injector=self.fault_injector,
                        stage="artifact_descriptor",
                    )
        except (LedgerConflictError, LedgerCorruptionError):
            self._invalidate_live_artifact(execution_id, artifact)
            raise
        except Exception as exc:
            self._invalidate_live_artifact(execution_id, artifact)
            raise StoreUnavailableError() from exc
        self._remember_live_artifact(execution_id, artifact, content, ticket=ticket)
        return artifact

    @probed("store.read-artifact")
    def read_artifact(self, execution_id: str, artifact: ArtifactRef) -> bytes:
        if artifact.media_type == _B03_SEALED_SECRET_MEDIA_TYPE:
            raise SealedSecretAuthorityError(
                "sealed secrets are unavailable through the public artifact reader"
            )
        ticket = self._live_task_ticket(execution_id)
        cached = self._cached_live_artifact(execution_id, artifact)
        if cached is not None:
            record_timing_operation("store.live-artifact-hit", 0)
            record_probe_metric("store.live-artifact-hit", units=len(cached))
            return cached
        artifact_root = self.task_path(execution_id) / "artifacts"
        blob_path = artifact_root / f"{artifact.sha256}.blob"
        descriptor_path = artifact_root / f"{artifact.sha256}.json"
        try:
            with _WriterFileLock(self._task_lock_path(execution_id)), ExitStack() as stack:
                descriptor_authority = stack.enter_context(
                    _PinnedRegularFileAuthority(
                        descriptor_path,
                        max_bytes=self.max_checkpoint_bytes,
                    )
                )
                blob_authority = stack.enter_context(
                    _PinnedRegularFileAuthority(
                        blob_path,
                        max_bytes=self.max_artifact_bytes,
                    )
                )
                with probe_operation("store.artifact-descriptor-read"):
                    descriptor_payload = descriptor_authority.read_bytes()
                record_probe_metric(
                    "store.artifact-descriptor-bytes",
                    units=len(descriptor_payload),
                )
                with probe_operation("store.artifact-descriptor-parse"):
                    descriptor = ArtifactRef.model_validate_json(
                        descriptor_payload
                    )
                with probe_operation("store.artifact-blob-read"):
                    content = blob_authority.read_bytes()
                record_probe_metric(
                    "store.artifact-blob-bytes",
                    units=len(content),
                )
                if descriptor != artifact:
                    raise LedgerCorruptionError(
                        "artifact request does not match its canonical descriptor"
                    )
                with probe_operation("store.artifact-content-hash"):
                    content_matches = (
                        len(content) == descriptor.size_bytes
                        and hashlib.sha256(content).hexdigest()
                        == descriptor.sha256
                    )
                if not content_matches:
                    raise LedgerCorruptionError(
                        "artifact content does not match its immutable descriptor"
                    )
                with probe_operation("store.artifact-authority-verify"):
                    descriptor_authority.verify()
                    blob_authority.verify()
        except LedgerCorruptionError:
            self._invalidate_live_artifact(execution_id, artifact)
            raise
        except OSError as exc:
            self._invalidate_live_artifact(execution_id, artifact)
            raise LedgerCorruptionError(
                "artifact files are missing or unreadable"
            ) from exc
        except (ValueError, TypeError, ValidationError) as exc:
            self._invalidate_live_artifact(execution_id, artifact)
            raise LedgerCorruptionError("artifact descriptor is corrupt") from exc
        self._remember_live_artifact(execution_id, artifact, content, ticket=ticket)
        return content

    @contextmanager
    def materialize_tool_source(
        self,
        execution_id: str,
        *,
        generation: int,
        step_id: str,
        attempt_ref: str,
        source: ArtifactRef,
        source_artifacts: tuple[ArtifactRef, ...],
        source_fence_sha256: str,
    ):
        """Materialize one fenced canonical source under Task cleanup ownership."""

        expected_fence = canonical_sha256(
            {
                "schema_version": "1.0",
                "execution_id": execution_id,
                "generation": generation,
                "step_id": step_id,
                "attempt_ref": attempt_ref,
                "source_artifacts": [
                    item.model_dump(mode="json") for item in source_artifacts
                ],
            }
        )
        if (
            source_fence_sha256 != expected_fence
            or source not in source_artifacts
            or not step_id
            or not attempt_ref
        ):
            raise StoreError("tool materialization source fence is invalid")
        content = self.read_artifact(execution_id, source)
        if (
            len(content) != source.size_bytes
            or hashlib.sha256(content).hexdigest() != source.sha256
        ):
            raise LedgerCorruptionError(
                "tool materialization source differs from its canonical artifact"
            )

        task_root = self.task_path(execution_id)
        materialization_root = task_root / ".tool_materializations"
        step_root = materialization_root / hashlib.sha256(
            step_id.encode("utf-8")
        ).hexdigest()
        attempt_root = step_root / hashlib.sha256(
            attempt_ref.encode("utf-8")
        ).hexdigest()
        suffix = _TOOL_MATERIALIZATION_SUFFIXES.get(source.media_type, ".bin")
        target = attempt_root / f"{source.sha256}{suffix}"
        with self._startup_runtime_fence():
            with _WriterFileLock(self._task_lock_path(execution_id)):
                _ledger, _report, transactions = self._load_live_ledger_locked(
                    execution_id
                )
                projection_state = self._current_task_projection_state(
                    execution_id, transactions
                )
                task_projection, _inbox_projection = projection_state[1]
                self._require_mutable_task_locked(execution_id, task_projection)
                for directory in (
                    materialization_root,
                    step_root,
                    attempt_root,
                ):
                    if directory.exists():
                        if (
                            self._is_redirected_path(directory)
                            or not directory.is_dir()
                        ):
                            raise LedgerCorruptionError(
                                "tool materialization directory is redirected"
                            )
                    else:
                        directory.mkdir()
                if target.exists():
                    if self._is_redirected_path(target) or not target.is_file():
                        raise LedgerCorruptionError(
                            "tool materialization target is redirected"
                        )
                    if target.read_bytes() != content:
                        raise LedgerCorruptionError(
                            "tool materialization target changed"
                        )
                else:
                    _atomic_write_bytes(
                        target,
                        content,
                        stage="tool_materialization",
                    )
        try:
            yield str(target.resolve(strict=True))
        finally:
            try:
                target.unlink(missing_ok=True)
                attempt_root.rmdir()
                step_root.rmdir()
                materialization_root.rmdir()
            except OSError:
                # Crash residue stays under the live Task root and the existing
                # finalization cleanup remains its only durable cleanup owner.
                pass

    def identity_publication_evidence(
        self,
        execution_id: str,
        *,
        ledger_sequence: int,
        identity: AgentIdentity,
        name_lease: NameLease,
    ) -> IdentityPublicationEvidence:
        from .events import MAIN_AGENT_SNAPSHOT_EVENT, TASK_SNAPSHOT_EVENT
        from .projections import CHILD_ASSIGNMENT_SNAPSHOT_EVENT, projection_event_value

        transactions = self.read_transactions(execution_id)
        self._current_task_projection_state(execution_id, transactions)
        if ledger_sequence < 1 or ledger_sequence > len(transactions):
            raise LedgerConflictError("identity publication sequence is not durable")
        transaction = transactions[ledger_sequence - 1]
        if identity.agent_kind is AgentKind.CHILD:
            assignment_events = tuple(
                event
                for event in transaction.events
                if event.event_type == CHILD_ASSIGNMENT_SNAPSHOT_EVENT
            )
            if len(assignment_events) != 1:
                raise LedgerConflictError(
                    "child identity publication requires one ChildAssignment snapshot"
                )
            try:
                assignment = projection_event_value(ChildAssignment, assignment_events[0])
            except (TypeError, ValueError, ValidationError) as exc:
                raise LedgerCorruptionError(
                    "child identity publication evidence is corrupt"
                ) from exc
            if (
                assignment.task_execution_id != execution_id
                or assignment.child_identity != identity
                or assignment.child_name_lease != name_lease
                or assignment_events[0].agent_owner
                != assignment.parent_main_agent.as_ref()
            ):
                raise LedgerConflictError(
                    "ChildAssignment publication evidence does not match reservation"
                )
            return ChildAssignmentPublicationEvidence(
                schema_version=STORE_SCHEMA_VERSION,
                task_execution_id=execution_id,
                assignment_id=assignment.assignment_id,
                ledger_sequence=ledger_sequence,
                transaction_sha256=transaction.transaction_sha256,
                assignment_snapshot_payload_sha256=(
                    assignment_events[0].payload_sha256
                ),
                child_identity_payload_sha256=canonical_sha256(identity),
                child_name_lease_payload_sha256=canonical_sha256(name_lease),
                parent_main_agent_payload_sha256=canonical_sha256(
                    assignment.parent_main_agent
                ),
            )
        if identity.agent_kind is not AgentKind.MAIN:
            raise LedgerConflictError("unsupported identity publication kind")
        task_events = tuple(
            event
            for event in transaction.events
            if event.event_type == TASK_SNAPSHOT_EVENT
        )
        main_events = tuple(
            event
            for event in transaction.events
            if event.event_type == MAIN_AGENT_SNAPSHOT_EVENT
        )
        if len(task_events) != 1 or len(main_events) != 1:
            raise LedgerConflictError(
                "identity publication requires one Task and MainAgent snapshot"
            )
        try:
            task = projection_event_value(TaskExecution, task_events[0])
            main = projection_event_value(MainAgent, main_events[0])
        except (TypeError, ValueError, ValidationError) as exc:
            raise LedgerCorruptionError(
                "identity publication evidence is corrupt"
            ) from exc
        if (
            task.execution_id != execution_id
            or task.ledger_sequence != ledger_sequence
            or task.main_agent_identity != identity
            or main.task_execution_id != execution_id
            or main.identity != identity
            or main.name_lease != name_lease
        ):
            raise LedgerConflictError(
                "task ledger identity publication evidence does not match reservation"
            )
        return TaskIdentityPublicationEvidence(
            schema_version=STORE_SCHEMA_VERSION,
            task_execution_id=execution_id,
            ledger_sequence=ledger_sequence,
            transaction_sha256=transaction.transaction_sha256,
            task_snapshot_payload_sha256=task_events[0].payload_sha256,
            main_agent_snapshot_payload_sha256=main_events[0].payload_sha256,
        )

    def child_result_evidence(
        self,
        execution_id: str,
        *,
        child_result_record_id: str,
    ) -> ChildResultLedgerEvidence:
        transactions = self.read_transactions(execution_id)
        state, _projections = self._current_task_projection_state(execution_id, transactions)
        matches = state.child_result_sources.get(child_result_record_id, ())
        if len(matches) != 1:
            raise LedgerConflictError(
                "child result evidence is missing or not immutable"
            )
        transaction, event, result = matches[0]
        return ChildResultLedgerEvidence(
            schema_version=STORE_SCHEMA_VERSION,
            child_result=result,
            ledger_sequence=transaction.sequence,
            transaction_sha256=transaction.transaction_sha256,
            event_payload_sha256=event.payload_sha256,
        )

    def unpublished_child_compensation_evidence(
        self,
        execution_id: str,
        *,
        assignment_id: str,
        identity_reservation_id: str,
        identity_reservation_sha256: str,
        name_lease: NameLease,
    ) -> UnpublishedChildCompensationEvidence:
        """Prove a B08 compensation fact has no ChildAssignment publication."""

        from .projections import projection_event_value

        transactions = self.read_transactions(execution_id)
        state, _projections = self._current_task_projection_state(execution_id, transactions)
        if assignment_id in state.child_assignments:
            raise LedgerConflictError(
                "unpublished Child compensation conflicts with an assignment"
            )
        matches: list[
            tuple[LedgerTransaction, LedgerEvent, UnpublishedChildCompensationFact]
        ] = []
        for transaction, event in state.events_by_type.get("b08.spawn.compensated", ()):
            try:
                fact = projection_event_value(UnpublishedChildCompensationFact, event)
            except (TypeError, ValueError, ValidationError) as exc:
                raise LedgerCorruptionError("unpublished Child compensation evidence is corrupt") from exc
            if fact.assignment_id == assignment_id:
                matches.append((transaction, event, fact))
        if len(matches) != 1:
            raise LedgerConflictError(
                "unpublished Child compensation is missing or ambiguous"
            )
        transaction, event, fact = matches[0]
        if (
            fact.task_execution_id != execution_id
            or fact.identity_reservation_id != identity_reservation_id
            or fact.identity_reservation_sha256 != identity_reservation_sha256
            or fact.name_lease_id != name_lease.lease_id
            or fact.name_lease_sha256 != canonical_sha256(name_lease)
            or fact.no_assignment_predecessor_sequence != transaction.sequence - 1
            or fact.no_assignment_predecessor_sha256
            != transaction.previous_transaction_sha256
            or event.task_execution_id != execution_id
            or event.agent_owner != name_lease.parent_main_agent
        ):
            raise LedgerConflictError(
                "unpublished Child compensation does not bind this reservation"
            )

        from ..budget import (
            B06EventEnvelope,
            RESERVATION_CREATED_EVENT,
            UNPUBLISHED_CHILD_COMPENSATED_EVENT,
            ReservationCreatedEventData,
            ReservationKind,
            UnpublishedChildTrancheCompensatedEventData,
        )

        spawn_stages: list[tuple[LedgerTransaction, LedgerEvent]] = []
        identity_stages: list[tuple[LedgerTransaction, LedgerEvent]] = []
        budget_stages: list[tuple[LedgerTransaction, LedgerEvent]] = []
        compensation_intents: list[tuple[LedgerTransaction, LedgerEvent]] = []
        b06_reservations = []
        b06_compensations = []
        for event_type in (
            "b08.spawn.intent", "b08.identity.reserved", "b08.budget.reserved",
            "b08.spawn.compensation_intent", RESERVATION_CREATED_EVENT,
            UNPUBLISHED_CHILD_COMPENSATED_EVENT,
        ):
            for candidate_transaction, candidate_event in state.events_by_type.get(event_type, ()):
                payload = candidate_event.payload
                if candidate_event.event_type == "b08.spawn.intent":
                    request = payload.get("request")
                    request_get = getattr(request, "get", None)
                    if (
                        callable(request_get)
                        and request_get("assignment_id") == assignment_id
                    ):
                        spawn_stages.append(
                            (candidate_transaction, candidate_event)
                        )
                elif candidate_event.event_type == "b08.identity.reserved" and (
                    payload.get("assignment_id") == assignment_id
                ):
                    identity_stages.append(
                        (candidate_transaction, candidate_event)
                    )
                elif candidate_event.event_type == "b08.budget.reserved" and (
                    payload.get("assignment_id") == assignment_id
                ):
                    budget_stages.append((candidate_transaction, candidate_event))
                elif candidate_event.event_type == (
                    "b08.spawn.compensation_intent"
                ) and payload.get("assignment_id") == assignment_id:
                    compensation_intents.append(
                        (candidate_transaction, candidate_event)
                    )
                elif candidate_event.event_type in {
                    RESERVATION_CREATED_EVENT,
                    UNPUBLISHED_CHILD_COMPENSATED_EVENT,
                }:
                    try:
                        envelope = B06EventEnvelope.model_validate_json(
                            canonical_json_bytes(payload)
                        )
                        if candidate_event.event_type == RESERVATION_CREATED_EVENT:
                            body = ReservationCreatedEventData.model_validate_json(
                                canonical_json_bytes(envelope.body)
                            )
                            reservation = body.reservation
                            if reservation.assignment_id == assignment_id:
                                b06_reservations.append(
                                    (
                                        candidate_transaction,
                                        candidate_event,
                                        envelope,
                                        reservation,
                                    )
                                )
                        else:
                            body = (
                                UnpublishedChildTrancheCompensatedEventData.model_validate_json(
                                    canonical_json_bytes(envelope.body)
                                )
                            )
                            if (
                                body.compensation.request.assignment_id
                                == assignment_id
                            ):
                                b06_compensations.append(
                                    (
                                        candidate_transaction,
                                        candidate_event,
                                        envelope,
                                        body.compensation,
                                    )
                                )
                    except (TypeError, ValueError, ValidationError) as exc:
                        raise LedgerCorruptionError(
                            "B06 Child compensation evidence is corrupt"
                        ) from exc

        if (
            len(spawn_stages) != 1
            or len(identity_stages) != 1
            or len(compensation_intents) != 1
            or len(budget_stages) > 1
        ):
            raise LedgerConflictError(
                "unpublished Child compensation predecessors are incomplete: "
                f"spawn={len(spawn_stages)}, identity={len(identity_stages)}, "
                f"budget={len(budget_stages)}, "
                f"compensation_intent={len(compensation_intents)}"
            )
        spawn_transaction, spawn_event = spawn_stages[0]
        identity_transaction, identity_event = identity_stages[0]
        intent_transaction, intent_event = compensation_intents[0]
        spawn_payload = spawn_event.payload
        identity_payload = identity_event.payload
        intent_payload = intent_event.payload
        identity_reservation = identity_payload.get("reservation")
        identity_reservation_get = getattr(identity_reservation, "get", None)
        identity_name_lease = (
            identity_reservation_get("name_lease")
            if callable(identity_reservation_get)
            else None
        )
        identity_name_lease_get = getattr(identity_name_lease, "get", None)
        expected_budget_id = intent_payload.get(
            "expected_budget_reservation_id"
        )
        expected_budget_sha256 = intent_payload.get(
            "expected_budget_reservation_sha256"
        )
        predecessor_events = (spawn_event, identity_event, intent_event)
        if (
            any(
                item.task_execution_id != execution_id
                or item.agent_owner != name_lease.parent_main_agent
                for item in predecessor_events
            )
            or not (
                spawn_transaction.sequence
                < identity_transaction.sequence
                < intent_transaction.sequence
                < transaction.sequence
            )
            or spawn_payload.get("request_sha256") != fact.spawn_intent_sha256
            or identity_payload.get("assignment_id") != assignment_id
            or not callable(identity_reservation_get)
            or identity_reservation_get("reservation_id")
            != identity_reservation_id
            or canonical_sha256(identity_reservation)
            != identity_reservation_sha256
            or not callable(identity_name_lease_get)
            or identity_name_lease_get("lease_id") != name_lease.lease_id
            or canonical_sha256(identity_name_lease) != canonical_sha256(name_lease)
            or intent_payload.get("spawn_intent_sha256")
            != fact.spawn_intent_sha256
            or intent_payload.get("identity_reservation_id")
            != identity_reservation_id
            or intent_payload.get("identity_reservation_sha256")
            != identity_reservation_sha256
            or intent_payload.get("name_lease_id") != name_lease.lease_id
            or intent_payload.get("reason") != fact.compensation_reason
        ):
            raise LedgerConflictError(
                "unpublished Child compensation predecessor binding conflicts"
            )

        budget_stage = budget_stages[0][1].payload if budget_stages else None
        if budget_stage is None:
            if expected_budget_id is not None or expected_budget_sha256 is not None:
                raise LedgerConflictError(
                    "unpublished Child compensation invents a B08 budget stage"
                )
        elif (
            expected_budget_id != budget_stage.get("reservation_id")
            or expected_budget_sha256 != budget_stage.get("reservation_sha256")
        ):
            raise LedgerConflictError(
                "unpublished Child compensation intent rewrites its B08 budget"
            )

        if fact.budget_disposition == "not_reserved":
            if budget_stage is not None or b06_reservations or b06_compensations:
                raise LedgerConflictError(
                    "not-reserved Child compensation conflicts with a tranche"
                )
        else:
            if len(b06_reservations) != 1 or len(b06_compensations) != 1:
                raise LedgerConflictError(
                    "compensated Child tranche evidence is missing or ambiguous"
                )
            (
                reservation_transaction,
                reservation_event,
                _reservation_envelope,
                b06_reservation,
            ) = b06_reservations[0]
            (
                compensation_transaction,
                compensation_event,
                compensation_envelope,
                b06_compensation,
            ) = b06_compensations[0]
            if (
                reservation_event.agent_owner != name_lease.parent_main_agent
                or compensation_event.agent_owner != name_lease.parent_main_agent
                or reservation_transaction.sequence >= intent_transaction.sequence
                or compensation_transaction.sequence <= intent_transaction.sequence
                or compensation_transaction.sequence >= transaction.sequence
                or b06_reservation.kind is not ReservationKind.CHILD_TRANCHE
                or b06_reservation.assignment_id != assignment_id
                or b06_reservation.reservation_id
                != fact.budget_reservation_id
                or b06_reservation.reservation_sha256
                != fact.budget_reservation_sha256
                or b06_compensation.request.reservation_id
                != b06_reservation.reservation_id
                or b06_compensation.request.compensation_intent_ref
                != intent_payload.get("compensation_intent_ref")
                or b06_compensation.request.reason != fact.compensation_reason
                or b06_compensation.compensation_ref
                != fact.budget_compensation_receipt_ref
                or b06_compensation.verification.reservation_sha256
                != b06_reservation.reservation_sha256
                or b06_compensation.verification.identity_reservation_id
                != identity_reservation_id
                or b06_compensation.verification.identity_reservation_sha256
                != identity_reservation_sha256
                or fact.budget_state_revision
                < compensation_envelope.aggregate_revision
            ):
                raise LedgerConflictError(
                    "B06 unpublished Child tranche compensation binding conflicts"
                )
        return UnpublishedChildCompensationEvidence(
            **fact.model_dump(mode="python"),
            ledger_sequence=transaction.sequence,
            transaction_sha256=transaction.transaction_sha256,
            event_payload_sha256=event.payload_sha256,
            assignment_absent=True,
        )

    def recover_task(self, execution_id: str) -> RecoveryReport:
        with self._startup_runtime_fence():
            return self._recover_task_startup_gate_held(execution_id)

    def _recover_task_for_startup(
        self,
        execution_id: str,
        *,
        source_head_sha256: str,
    ) -> RecoveryReport:
        observed = self._startup_authority_snapshot(execution_id)[0]
        if observed != source_head_sha256:
            raise StartupAuthorityError(
                "startup task recovery source head changed"
            )
        with self._startup_recovery_mutation_fence(
            operation="task.recover",
            target_ref=execution_id,
            source_head_sha256=source_head_sha256,
        ):
            return self._recover_task_startup_gate_held(execution_id)

    def _recover_task_startup_gate_held(self, execution_id: str) -> RecoveryReport:
        return self._recover_task_path_authority_held(execution_id)

    def _recover_task_path_authority_held(self, execution_id: str) -> RecoveryReport:
        from .projections import ProjectionError, fold_task_projections

        try:
            with _WriterFileLock(self._task_lock_path(execution_id)):
                self._invalidate_live_task_volatile_state(execution_id)
                if (
                    self._seal_path(execution_id).exists()
                    or self._final_record_path(execution_id).exists()
                ):
                    raise LedgerSealedError(
                        "finalized TaskExecution is not recoverable"
                    )
                task_path = self.task_path(execution_id)
                with _PinnedDirectoryAuthority(
                    (task_path, task_path / "ledger"), create=False
                ) as authority:
                    if (
                        self._seal_path(execution_id).exists()
                        or self._final_record_path(execution_id).exists()
                    ):
                        raise LedgerSealedError(
                            "finalized TaskExecution is not recoverable"
                        )
                    ledger, _preview_report, transactions = (
                        self._load_live_ledger_locked(execution_id)
                    )
                    task_projection, inbox_projection = fold_task_projections(
                        execution_id=execution_id,
                        transactions=transactions,
                    )
                    self._require_mutable_task_locked(execution_id, task_projection)
                    with ledger._thread_lock:
                        report, repaired_transactions = ledger._recover_locked(
                            apply_repairs=True
                        )
                    ledger._remember_live_transactions(report, repaired_transactions)
                    if repaired_transactions != transactions:
                        raise LedgerCorruptionError(
                            "task recovery changed the canonical transaction prefix"
                        )
                    self._write_projections_locked(
                        execution_id,
                        task_projection,
                        inbox_projection,
                    )
                    checkpoint_path = task_path / "checkpoint.json"
                    if checkpoint_path.exists():
                        try:
                            with _PinnedRegularFileAuthority(
                                checkpoint_path,
                                max_bytes=self.max_checkpoint_bytes,
                            ) as checkpoint_authority:
                                checkpoint = CheckpointRecord.model_validate_json(
                                    checkpoint_authority.read_bytes()
                                )
                                if not _checkpoint_matches_ledger_prefix(
                                    checkpoint,
                                    execution_id=execution_id,
                                    transactions=transactions,
                                ):
                                    raise ValueError(
                                        "checkpoint does not match a durable ledger prefix"
                                    )
                                checkpoint_authority.verify()
                        except (OSError, ValueError, TypeError, ValidationError):
                            corrupt = checkpoint_path.with_name(
                                f"checkpoint.json.corrupt.{_now_ms()}"
                            )
                            try:
                                os.replace(checkpoint_path, corrupt)
                            except OSError:
                                pass
                    authority.verify()
                    return report
        except (LedgerCorruptionError, ProjectionError) as exc:
            self._quarantine_task(execution_id, detail=str(exc))
            raise LedgerQuarantinedError(
                f"TaskExecution was quarantined during recovery: {exc}"
            ) from exc

    def recover_all(self) -> dict[str, RecoveryReport]:
        with self._startup_runtime_fence():
            return self._recover_all_startup_gate_held()

    def _recover_all_startup_gate_held(self) -> dict[str, RecoveryReport]:
        recovered: dict[str, RecoveryReport] = {}
        for task_dir in sorted(self.task_root.iterdir()):
            if not task_dir.is_dir() or task_dir.name.startswith("."):
                continue
            head_path = task_dir / "head.json"
            try:
                head = LedgerHead.model_validate_json(
                    _read_pinned_regular_file(
                        head_path,
                        max_bytes=self.max_transaction_bytes,
                    )
                )
            except Exception:
                # A missing/corrupt head is recoverable only when the ledger ID
                # can be read from an immutable transaction.
                transaction_files = sorted((task_dir / "ledger").glob("*.json"))
                if not transaction_files:
                    unresolved_id = f"unresolved:{task_dir.name}"
                    self._quarantine_task(
                        unresolved_id,
                        detail="task head is unreadable and no immutable identity fact exists",
                        source=task_dir,
                    )
                    raise LedgerQuarantinedError(
                        "unresolved task directory was quarantined"
                    )
                try:
                    transaction = LedgerTransaction.model_validate_json(
                        _read_pinned_regular_file(
                            transaction_files[0],
                            max_bytes=self.max_transaction_bytes,
                        )
                    )
                    execution_id = transaction.ledger_id
                except Exception as exc:
                    unresolved_id = f"unresolved:{task_dir.name}"
                    self._quarantine_task(
                        unresolved_id,
                        detail="task head and first immutable transaction are unreadable",
                        source=task_dir,
                    )
                    raise LedgerQuarantinedError(
                        "unresolved task directory was quarantined"
                    ) from exc
            else:
                execution_id = head.ledger_id
            if task_dir.name != self.execution_hash(execution_id):
                self._quarantine_task(
                    execution_id,
                    detail="task directory hash does not match its immutable ledger identity",
                    source=task_dir,
                )
                raise LedgerQuarantinedError(
                    "task directory identity mismatch was quarantined"
                )
            recovered[execution_id] = self._recover_task_startup_gate_held(
                execution_id
            )
        return recovered

    def _quarantine_task(
        self,
        execution_id: str,
        *,
        detail: str,
        source: Path | None = None,
    ) -> None:
        self._invalidate_live_task_all_state(execution_id)
        source = self.task_path(execution_id) if source is None else source
        if source.resolve().parent != self.task_root.resolve():
            raise StoreUnavailableError("task quarantine escaped the task root")
        timestamp = _now_ms()
        quarantine_id = f"task-{self.execution_hash(execution_id)}-{timestamp}"
        target = self.quarantine_root / quarantine_id
        suffix = 0
        while target.exists():
            suffix += 1
            target = self.quarantine_root / f"{quarantine_id}-{suffix}"
        try:
            # A damaged task may not have a readable execution identity. Its
            # actual directory still determines the same writer lock as readers.
            with _WriterFileLock(self.task_lock_root / f"{source.name}.lock"):
                self._invalidate_live_task_all_state(execution_id)
                if source.exists():
                    os.replace(source, target)
                record = QuarantineRecord(
                    schema_version=STORE_SCHEMA_VERSION,
                    quarantine_id=target.name,
                    ledger_id=execution_id,
                    reason_code="ledger_fact_gap_or_corruption",
                    detail=(detail or "ledger corruption")[:2_048],
                    quarantined_at_unix_ms=timestamp,
                )
                _atomic_write_bytes(
                    target.with_suffix(".reason.json"),
                    canonical_json_bytes(record),
                    stage="quarantine_record",
                )
        except Exception as exc:
            raise StoreUnavailableError("failed to quarantine task ledger") from exc

    @contextmanager
    def _live_state_fence(self, execution_id: str):
        with self._startup_runtime_fence():
            with _WriterFileLock(self._task_lock_path(execution_id)):
                yield self.has_live_task(execution_id)

    @contextmanager
    def _retire_live_task_after_finalization(
        self,
        record: FinalLedgerRecord,
        *,
        retain_history: bool = True,
        startup_source_head_sha256: str | None = None,
        admit_live_handoff: bool = False,
    ):
        """Hold move authority until the retained manifest accepts its input.

        Only an uninterrupted source move can hand off an admitted seal. A
        preexisting tombstone/archive belongs to cold recovery, never this call.
        """
        execution_id = record.task_execution_id
        fence = (
            self._startup_recovery_mutation_fence(
                operation="task.finalization.delete",
                target_ref=execution_id,
                source_head_sha256=startup_source_head_sha256,
            )
            if startup_source_head_sha256 is not None
            else self._startup_runtime_fence()
        )
        with fence:
            history_root = self.retained_history_data_root(execution_id)
            retained_task_root = history_root / "task_state_v2"
            retained_task = retained_task_root / self.execution_hash(execution_id)
            with _PinnedDirectoryAuthority(
                (
                    self.data_root,
                    self.task_root,
                    self.retained_history_root,
                    history_root,
                    retained_task_root,
                ),
                create=True,
            ):
                with _WriterFileLock(self._task_lock_path(execution_id)):
                    source = self.task_path(execution_id)
                    deleting = self._deleting_path(execution_id)
                    present = sum(
                        int(path.exists()) for path in (source, deleting, retained_task)
                    )
                    if present > 1:
                        raise StoreError(
                            "completed task has multiple live or retained copies"
                        )
                    if retained_task.exists():
                        self._invalidate_live_task_all_state(execution_id)
                        if not retain_history:
                            raise StoreError(
                                "legacy cleanup found an unexpected retained task"
                            )
                        if self._is_redirected_path(retained_task):
                            raise StoreError("retained task history became redirected")
                        yield None
                        return
                    if not source.exists() and not deleting.exists():
                        self._invalidate_live_task_all_state(execution_id)
                        yield None
                        return
                    cleanup_source = source if source.exists() else deleting
                    if (
                        cleanup_source.parent != self.task_root
                        or self._is_redirected_path(cleanup_source)
                        or not cleanup_source.is_dir()
                    ):
                        raise StoreError(
                            "live task deletion is redirected or escaped the task root"
                        )
                    admitted_seal = (
                        self._validate_finalization_seal_locked(record)
                        if admit_live_handoff and source.exists() and retain_history
                        else None
                    )
                    admitted_identity = (
                        _PinnedDirectoryAuthority._current_identity(source)
                        if admitted_seal is not None else None
                    )
                    self._invalidate_live_task_all_state(execution_id)
                    try:
                        for runtime_only_name in (
                            ".sealed_secrets",
                            ".tool_materializations",
                        ):
                            runtime_only = cleanup_source / runtime_only_name
                            if runtime_only.exists():
                                if self._is_redirected_path(runtime_only):
                                    raise StoreError(
                                        "runtime-only task material is redirected"
                                    )
                                shutil.rmtree(runtime_only)
                                _fsync_directory(cleanup_source)
                        if source.exists():
                            os.replace(source, deleting)
                            if self.fault_injector is not None:
                                self.fault_injector(
                                    "live_cleanup.after_tombstone_move",
                                    deleting,
                                )
                        if self._is_redirected_path(deleting):
                            raise StoreError(
                                "live task cleanup tombstone became redirected"
                            )
                        if retain_history:
                            os.replace(deleting, retained_task)
                        else:
                            shutil.rmtree(deleting)
                        _fsync_directory(self.task_root)
                        if retain_history:
                            _fsync_directory(retained_task_root)
                    except StoreError:
                        raise
                    except OSError as exc:
                        raise StoreUnavailableError(
                            "failed to retire completed live task"
                        ) from exc
                    if retain_history:
                        with _PinnedDirectoryAuthority(
                            (retained_task, retained_task / "ledger"), create=False,
                        ):
                            if (
                                admitted_identity is not None
                                and _PinnedDirectoryAuthority._current_identity(retained_task)
                                != admitted_identity
                            ):
                                raise LedgerCorruptionError(
                                    "retained task identity changed during its move"
                                )
                            yield admitted_seal
                    else:
                        yield None


del _bind_b03_sealed_secret_port
del _verify_b03_sealed_secret_port
del _revoke_b03_sealed_secret_port
del _b03_sealed_secret_port_is_bound
del _consume_b03_sealed_secret_port_ticket
del _b09_startup_store_scope
del _b09_startup_store_scope_is_active
del _b08_startup_store_scope
del _b08_startup_store_scope_is_active
del _enter_b08_startup_root_scope
del _exit_b08_startup_root_scope
del _b08_startup_root_scope_is_active


__all__ = [
    "ArtifactTooLargeError",
    "CheckpointTooLargeError",
    "FaultInjector",
    "IdempotencyConflictError",
    "LedgerConflictError",
    "LedgerCorruptionError",
    "LedgerQuarantinedError",
    "LedgerSealedError",
    "StoreError",
    "StartupAuthorityError",
    "StoreUnavailableError",
    "TaskExecutionStore",
]
