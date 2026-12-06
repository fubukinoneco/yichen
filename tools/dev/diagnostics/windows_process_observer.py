from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from collections import Counter
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable

try:
    import psutil
except ImportError:  # pragma: no cover - exercised by the command-line environment
    psutil = None  # type: ignore[assignment]


SCHEMA = "yichen.windows-process-observer.v1"
PROGRESS_SCHEMA = "workbench.out-of-band-progress.v1"
RECOVERY_SCHEMA = "workbench.recovery-envelope-check.v1"
RUST_CAPTURE_SCHEMA = "workbench.desktop-process-capture.v1"
MAX_RECEIPT_BYTES = 64 * 1024
MAX_RUST_JSONL_LINE_BYTES = 64 * 1024
MAX_RUST_JSONL_READ_BYTES = 256 * 1024
MAX_RUST_JSONL_TOTAL_BYTES = 32 * 1024 * 1024
MAX_OBSERVER_DURATION_SECONDS = 3 * 60 * 60
FINAL_RESERVE_BYTES = 4096
SAFE_TOKEN = re.compile(r"^[a-z0-9][a-z0-9_.:-]{0,63}$")
CAPTURE_SESSION = re.compile(r"^[0-9a-f]{16,32}$")
STACK_TOKEN = re.compile(r"^[A-Za-z0-9_<>.:-]{1,128}$")
DIAGNOSTIC_LOGS_DIRECTORY = "logs"
WORKBENCH_DIAGNOSTICS_DIRECTORY = "llm-workbench-diagnostics"
PY_SPY_SHA256 = "6e83ab095f40453742d01a2719a178f308534015da519ec0659d2584139dc995"
PYTHON_STACK_TARGETS = {
    "beichen-sidecar.exe",
    "llm-workbench-sidecar.exe",
    "pyspy-frozen-dummy.exe",
}
DIAGNOSTIC_RECEIPT_NAME = re.compile(
    r"^(?:workbench-out-of-band-progress|workbench-recovery-envelope-check)\."
    r"(?P<pid>[0-9]{1,10})\.(?P<session>[0-9a-f]{16,32})\.json$|"
    r"^llm-workbench-(?P<rust_session>[0-9a-f]{16,32})\.jsonl$"
)


def _utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace(
        "+00:00", "Z"
    )


def _start_ms(process: Any) -> int:
    return int(round(float(process.create_time()) * 1000))


def _path_key(path: Path) -> str:
    return os.path.normcase(os.path.abspath(str(path)))


def _path_hash(path: Path) -> str:
    return hashlib.sha256(_path_key(path).encode("utf-8")).hexdigest()[:16]


def _instance_nonce(pid: int, started_at_ms: int, executable: Path) -> str:
    payload = f"{pid}\n{started_at_ms}\n{_path_key(executable)}".encode("utf-8")
    return hashlib.sha256(payload).hexdigest()[:16]


def _vendored_py_spy() -> Path:
    path = (
        Path(__file__).resolve().parent
        / "vendor"
        / "py-spy-0.4.2"
        / "py_spy-0.4.2.data"
        / "scripts"
        / "py-spy.exe"
    )
    if not path.is_file():
        raise ValueError("vendored_py_spy_missing")
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    if digest.hexdigest() != PY_SPY_SHA256:
        raise ValueError("vendored_py_spy_hash_mismatch")
    return path


def _safe_code(error: BaseException) -> str:
    if psutil is not None:
        if isinstance(error, psutil.AccessDenied):
            return "access_denied"
        if isinstance(error, psutil.NoSuchProcess):
            return "process_missing"
        if isinstance(error, psutil.ZombieProcess):
            return "process_zombie"
        if isinstance(error, psutil.TimeoutExpired):
            return "wait_timeout"
    if isinstance(error, PermissionError):
        return "access_denied"
    if isinstance(error, (json.JSONDecodeError, UnicodeDecodeError)):
        return "invalid_json"
    if isinstance(error, OSError):
        return f"os_error_{error.errno}" if error.errno is not None else "os_error"
    return "unexpected_error"


def _pid_parent_snapshot() -> dict[int, int]:
    if os.name != "nt":
        rows: dict[int, int] = {}
        for process in psutil.process_iter(attrs=["pid", "ppid"]):
            try:
                rows[int(process.info["pid"])] = int(process.info["ppid"])
            except (psutil.NoSuchProcess, psutil.ZombieProcess, psutil.AccessDenied, TypeError):
                continue
        return rows
    from ctypes import wintypes

    TH32CS_SNAPPROCESS = 0x00000002
    INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value

    class ProcessEntry32(ctypes.Structure):
        _fields_ = [
            ("dwSize", wintypes.DWORD),
            ("cntUsage", wintypes.DWORD),
            ("th32ProcessID", wintypes.DWORD),
            ("th32DefaultHeapID", ctypes.c_size_t),
            ("th32ModuleID", wintypes.DWORD),
            ("cntThreads", wintypes.DWORD),
            ("th32ParentProcessID", wintypes.DWORD),
            ("pcPriClassBase", wintypes.LONG),
            ("dwFlags", wintypes.DWORD),
            ("szExeFile", wintypes.WCHAR * 260),
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
    kernel.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    kernel.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(ProcessEntry32)]
    kernel.Process32FirstW.restype = wintypes.BOOL
    kernel.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(ProcessEntry32)]
    kernel.Process32NextW.restype = wintypes.BOOL
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    snapshot = kernel.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if snapshot == INVALID_HANDLE_VALUE:
        raise OSError(ctypes.get_last_error(), "process_snapshot_failed")
    rows: dict[int, int] = {}
    entry = ProcessEntry32()
    entry.dwSize = ctypes.sizeof(entry)
    try:
        ok = kernel.Process32FirstW(snapshot, ctypes.byref(entry))
        while ok:
            rows[int(entry.th32ProcessID)] = int(entry.th32ParentProcessID)
            ok = kernel.Process32NextW(snapshot, ctypes.byref(entry))
    finally:
        kernel.CloseHandle(snapshot)
    return rows


class BoundedJsonl:
    def __init__(
        self,
        path: Path,
        *,
        max_bytes: int,
        max_events: int,
        max_event_bytes: int,
    ) -> None:
        if max_bytes < 8192:
            raise ValueError("max_bytes must be at least 8192")
        if max_events < 4:
            raise ValueError("max_events must be at least 4")
        if max_event_bytes < 1024 or max_event_bytes > max_bytes - FINAL_RESERVE_BYTES:
            raise ValueError("max_event_bytes is outside the safe output bounds")
        path.parent.mkdir(parents=True, exist_ok=True)
        self._stream = path.open("xb")
        self.max_bytes = max_bytes
        self.max_events = max_events
        self.max_event_bytes = max_event_bytes
        self.bytes_written = 0
        self.events_written = 0
        self.dropped: Counter[str] = Counter()

    def _encode(self, event: dict[str, Any]) -> bytes:
        envelope = {
            "schema_version": SCHEMA,
            "observed_at": _utc_now(),
            "monotonic_ms": int(time.monotonic() * 1000),
            **event,
        }
        return (
            json.dumps(envelope, ensure_ascii=True, separators=(",", ":")) + "\n"
        ).encode("utf-8")

    def write(self, event: dict[str, Any], *, force_final: bool = False) -> bool:
        encoded = self._encode(event)
        if len(encoded) > self.max_event_bytes and not force_final:
            self.dropped["event_too_large"] += 1
            return False
        byte_limit = self.max_bytes if force_final else self.max_bytes - FINAL_RESERVE_BYTES
        event_limit = self.max_events if force_final else self.max_events - 1
        if self.bytes_written + len(encoded) > byte_limit:
            self.dropped["byte_limit"] += 1
            return False
        if self.events_written >= event_limit:
            self.dropped["event_limit"] += 1
            return False
        self._stream.write(encoded)
        self._stream.flush()
        self.bytes_written += len(encoded)
        self.events_written += 1
        return True

    def close(self, final: dict[str, Any]) -> None:
        final = {
            **final,
            "output": {
                "events_before_final": self.events_written,
                "bytes_before_final": self.bytes_written,
                "dropped": dict(sorted(self.dropped.items())),
            },
        }
        if not self.write(final, force_final=True):
            self.dropped["final_receipt"] += 1
        self._stream.close()


@dataclass
class ProcessIdentity:
    pid: int
    ppid: int | None
    started_at_ms: int
    executable_hash: str | None
    executable: Path | None = field(repr=False)
    nonce: str | None
    first_seen_monotonic: float
    last_seen_monotonic: float
    exited: bool = False


@dataclass
class PreviousMetrics:
    process_user: float
    process_system: float
    read_bytes: int | None
    write_bytes: int | None
    read_count: int | None
    write_count: int | None
    threads: dict[int, tuple[float, float]]
    sampled_at_monotonic: float


@dataclass
class StackCapture:
    process: subprocess.Popen[str]
    target: ProcessIdentity
    started_monotonic: float


@dataclass
class WaitChainCapture:
    process: subprocess.Popen[str]
    targets: dict[int, ProcessIdentity]
    tracked_pids: set[int]
    started_monotonic: float


@dataclass(frozen=True)
class DiagnosticReceiptFile:
    path: Path = field(repr=False)
    size: int
    modified_ns: int
    protected: bool
    session: str
    pid: int | None


def _pid_may_be_live(pid: int) -> tuple[bool, bool]:
    if psutil is None:
        return True, True
    try:
        return bool(psutil.pid_exists(pid)), False
    except (OSError, OverflowError, RuntimeError):
        return True, True


def _active_or_unknown_diagnostic_sessions(
    root: Path,
) -> tuple[set[str] | None, Counter[str]]:
    """Rescan session activity without following or exposing receipt paths."""

    active: set[str] = set()
    failures: Counter[str] = Counter()
    try:
        children = list(root.iterdir())
    except OSError as error:
        failures[_safe_code(error)] += 1
        return None, failures
    for path in children:
        match = DIAGNOSTIC_RECEIPT_NAME.fullmatch(path.name)
        if match is None:
            continue
        session = match.group("session") or match.group("rust_session")
        raw_pid = match.group("pid")
        try:
            if path.is_symlink() or not path.is_file():
                active.add(session)
                failures["retention_type_uncertain"] += 1
                continue
        except OSError as error:
            active.add(session)
            failures[_safe_code(error)] += 1
            continue
        if raw_pid is None:
            if not _rust_capture_has_terminal_receipt(path, session):
                active.add(session)
            continue
        may_be_live, state_unknown = _pid_may_be_live(int(raw_pid))
        if state_unknown:
            failures["retention_pid_state_unknown"] += 1
        if may_be_live:
            active.add(session)
    return active, failures


def _delta(current: int | float | None, previous: int | float | None) -> int | float | None:
    if current is None or previous is None or current < previous:
        return None
    return current - previous


def prune_diagnostic_receipts(
    root: Path,
    *,
    current_session: str,
    max_age_seconds: float | None,
    max_total_bytes: int | None,
    protected_paths: Iterable[Path] = (),
    protected_sessions: Iterable[str] = (),
    delete: bool = False,
    now_unix: float | None = None,
) -> dict[str, Any]:
    """Apply retention only to allowlisted files directly under diagnostics."""

    if not CAPTURE_SESSION.fullmatch(current_session):
        raise ValueError("retention current session is invalid")
    protected_session_set = {current_session}
    for session in protected_sessions:
        if not CAPTURE_SESSION.fullmatch(session):
            raise ValueError("retention protected session is invalid")
        protected_session_set.add(session)
    resolved = root.resolve(strict=True)
    if (
        not resolved.is_dir()
        or resolved.name.casefold() != WORKBENCH_DIAGNOSTICS_DIRECTORY
        or resolved.parent.name.casefold() != DIAGNOSTIC_LOGS_DIRECTORY
    ):
        raise ValueError(
            "retention root must be <data-root>/logs/llm-workbench-diagnostics"
        )
    if max_age_seconds is not None and not 60 <= max_age_seconds <= 365 * 24 * 3600:
        raise ValueError("retention max age must be within [60 seconds, 365 days]")
    if max_total_bytes is not None and not 64 * 1024 <= max_total_bytes <= 2**40:
        raise ValueError("retention max total bytes must be within [64 KiB, 1 TiB]")
    if max_age_seconds is None and max_total_bytes is None:
        raise ValueError("retention requires an age or total capacity limit")
    protected_keys = {_path_key(path) for path in protected_paths}
    raw_files: list[tuple[Path, os.stat_result, str, int | None]] = []
    unknown_aggregate_sessions: set[str] = set()
    live_pid_sessions: set[str] = set()
    failures: Counter[str] = Counter()
    try:
        children = list(resolved.iterdir())
    except OSError as error:
        return {
            "dry_run": not delete,
            "scanned_files": None,
            "eligible_files": None,
            "protected_files": None,
            "protected_session_count": None,
            "unknown_aggregate_session_count": None,
            "live_pid_session_count": None,
            "total_bytes_before": None,
            "planned_files": None,
            "removed_files": None,
            "removed_bytes": None,
            "remaining_bytes": None,
            "capacity_unmet_bytes": None,
            "failure_counts": {_safe_code(error): 1},
        }
    for path in children:
        match = DIAGNOSTIC_RECEIPT_NAME.fullmatch(path.name)
        if match is None:
            continue
        session = match.group("session") or match.group("rust_session")
        raw_pid = match.group("pid")
        try:
            metadata = path.lstat()
            if path.is_symlink() or not path.is_file():
                failures["retention_type_skipped"] += 1
                protected_session_set.add(session)
                continue
        except OSError as error:
            failures[_safe_code(error)] += 1
            protected_session_set.add(session)
            continue
        raw_files.append((path, metadata, session, int(raw_pid) if raw_pid else None))
        if (
            raw_pid is None
            and session not in protected_session_set
            and not _rust_capture_has_terminal_receipt(path, session)
        ):
            unknown_aggregate_sessions.add(session)
            protected_session_set.add(session)
    for _path, _metadata, session, pid in raw_files:
        if pid is None:
            continue
        process_may_be_live, state_unknown = _pid_may_be_live(pid)
        if state_unknown:
            failures["retention_pid_state_unknown"] += 1
        if process_may_be_live:
            live_pid_sessions.add(session)
            protected_session_set.add(session)
    files: list[DiagnosticReceiptFile] = []
    for path, metadata, session, pid in raw_files:
        files.append(
            DiagnosticReceiptFile(
                path=path,
                size=max(0, int(metadata.st_size)),
                modified_ns=int(metadata.st_mtime_ns),
                protected=(
                    session in protected_session_set
                    or _path_key(path) in protected_keys
                ),
                session=session,
                pid=pid,
            )
        )
    now_ns = int((time.time() if now_unix is None else now_unix) * 1_000_000_000)
    cutoff_ns = (
        now_ns - int(max_age_seconds * 1_000_000_000)
        if max_age_seconds is not None
        else None
    )
    planned: dict[Path, str] = {}
    for item in files:
        if not item.protected and cutoff_ns is not None and item.modified_ns < cutoff_ns:
            planned[item.path] = "age"
    total_before = sum(item.size for item in files)
    remaining_after_plan = total_before - sum(
        item.size for item in files if item.path in planned
    )
    if max_total_bytes is not None and remaining_after_plan > max_total_bytes:
        for item in sorted(files, key=lambda value: (value.modified_ns, value.path.name)):
            if item.protected or item.path in planned:
                continue
            planned[item.path] = "capacity"
            remaining_after_plan -= item.size
            if remaining_after_plan <= max_total_bytes:
                break
    removed_files = 0
    removed_bytes = 0
    if delete:
        by_path = {item.path: item for item in files}
        rechecked_sessions, recheck_failures = _active_or_unknown_diagnostic_sessions(
            resolved
        )
        failures.update(recheck_failures)
        for path in sorted(planned, key=lambda value: (by_path[value].modified_ns, value.name)):
            item = by_path[path]
            if rechecked_sessions is None or item.session in rechecked_sessions:
                failures["retention_session_active_before_delete"] += 1
                continue
            try:
                metadata = path.lstat()
                if (
                    path.is_symlink()
                    or not path.is_file()
                    or int(metadata.st_size) != item.size
                    or int(metadata.st_mtime_ns) != item.modified_ns
                ):
                    failures["retention_changed_before_delete"] += 1
                    continue
                path.unlink()
                removed_files += 1
                removed_bytes += item.size
            except OSError as error:
                failures[_safe_code(error)] += 1
    effective_removed = removed_bytes if delete else sum(
        item.size for item in files if item.path in planned
    )
    remaining_bytes = total_before - effective_removed
    return {
        "dry_run": not delete,
        "scanned_files": len(files),
        "eligible_files": sum(not item.protected for item in files),
        "protected_files": sum(item.protected for item in files),
        "protected_session_count": len(protected_session_set),
        "unknown_aggregate_session_count": len(unknown_aggregate_sessions),
        "live_pid_session_count": len(live_pid_sessions),
        "total_bytes_before": total_before,
        "planned_files": len(planned),
        "removed_files": removed_files if delete else 0,
        "removed_bytes": removed_bytes if delete else 0,
        "remaining_bytes": remaining_bytes,
        "capacity_unmet_bytes": (
            max(0, remaining_bytes - max_total_bytes)
            if max_total_bytes is not None
            else None
        ),
        "failure_counts": dict(sorted(failures.items())),
    }


def _rust_capture_has_terminal_receipt(path: Path, session: str) -> bool:
    try:
        size = path.stat().st_size
        with path.open("rb") as stream:
            stream.seek(max(0, size - MAX_RUST_JSONL_LINE_BYTES))
            tail = stream.read(MAX_RUST_JSONL_LINE_BYTES)
    except OSError:
        return False
    # A non-newline-terminated tail may be an in-flight writer. Treat it as
    # unknown rather than using an older terminal-looking record.
    if not tail.endswith(b"\n"):
        return False
    lines = tail.splitlines()
    if not lines:
        return False
    if size > len(tail):
        lines = lines[1:]
    for raw in reversed(lines):
        if not raw.strip():
            continue
        try:
            document = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            return False
        if not isinstance(document, dict):
            return False
        event = document.get("event")
        return bool(
            document.get("schema_version") == 1
            and document.get("capture_session") == session
            and isinstance(event, dict)
            and event.get("source") == "desktop"
            and event.get("phase") == "capture_finished"
        )
    return False


def _diagnostics_root_from_data_root(data_root: Path) -> Path:
    resolved_data_root = data_root.resolve(strict=True)
    if not resolved_data_root.is_dir():
        raise ValueError("runtime root must be a directory")
    diagnostics = (
        resolved_data_root
        / DIAGNOSTIC_LOGS_DIRECTORY
        / WORKBENCH_DIAGNOSTICS_DIRECTORY
    ).resolve(strict=True)
    try:
        diagnostics.relative_to(resolved_data_root)
    except ValueError as error:
        raise ValueError("diagnostics root escapes runtime root") from error
    if (
        not diagnostics.is_dir()
        or diagnostics.name.casefold() != WORKBENCH_DIAGNOSTICS_DIRECTORY
        or diagnostics.parent.name.casefold() != DIAGNOSTIC_LOGS_DIRECTORY
    ):
        raise ValueError("diagnostics root is not the fixed runtime directory")
    return diagnostics


class SafeReceiptReader:
    def __init__(self, root: Path, capture_session: str, deadline_unix_ms: int) -> None:
        if not CAPTURE_SESSION.fullmatch(capture_session):
            raise ValueError("capture_session must be 16-32 lowercase hexadecimal characters")
        self.root = root.resolve(strict=True)
        if not self.root.is_dir():
            raise ValueError("safe receipt root must be a directory")
        if (
            self.root.name.casefold() != WORKBENCH_DIAGNOSTICS_DIRECTORY
            or self.root.parent.name.casefold() != DIAGNOSTIC_LOGS_DIRECTORY
        ):
            raise ValueError(
                "safe receipt root must be "
                "<local-root>/logs/llm-workbench-diagnostics"
            )
        self.capture_session = capture_session
        self.deadline_unix_ms = deadline_unix_ms
        self._seen: dict[Path, tuple[int, int]] = {}
        self._gaps: dict[Path, tuple[int, int] | None] = {}
        self._orders: dict[Path, tuple[int, int]] = {}
        self._rust_jsonl_offset = 0
        self._rust_jsonl_seen = False
        self._rust_jsonl_disabled = False
        self._rust_jsonl_total_limit_reported = False
        self._rust_jsonl_missing_reported = False
        self._started_monotonic = time.monotonic()

    def candidates(self, identities: Iterable[ProcessIdentity]) -> list[tuple[Path, ProcessIdentity]]:
        result: list[tuple[Path, ProcessIdentity]] = []
        for identity in identities:
            name = (
                f"workbench-out-of-band-progress.{identity.pid}."
                f"{self.capture_session}.json"
            )
            result.append((self.root / name, identity))
            recovery_name = (
                f"workbench-recovery-envelope-check.{identity.pid}."
                f"{self.capture_session}.json"
            )
            result.append((self.root / recovery_name, identity))
        return result

    def read_changed(
        self, path: Path, identity: ProcessIdentity
    ) -> tuple[dict[str, Any] | None, str | None]:
        try:
            before = path.stat()
        except FileNotFoundError:
            return None, None
        signature = (before.st_mtime_ns, before.st_size)
        if self._seen.get(path) == signature or self._gaps.get(path) == signature:
            return None, None
        try:
            if not path.is_file() or before.st_size > MAX_RECEIPT_BYTES:
                raise ValueError("receipt_size_or_type_invalid")
            raw = path.read_bytes()
            after = path.stat()
            if (before.st_mtime_ns, before.st_size) != (after.st_mtime_ns, after.st_size):
                self._gaps[path] = signature
                return None, "receipt_changed_during_read"
            document = json.loads(raw.decode("utf-8"))
            projection = self._project(document, identity)
            if projection["receipt_schema"] == PROGRESS_SCHEMA:
                generation = projection.get("generation")
                sequence = projection.get("sequence")
                if not isinstance(generation, int) or not isinstance(sequence, int):
                    raise ValueError("receipt_order_invalid")
                order = (generation, sequence)
                previous_order = self._orders.get(path)
                if previous_order is not None and order <= previous_order:
                    raise ValueError("receipt_order_not_advanced")
                self._orders[path] = order
            self._seen[path] = signature
            self._gaps.pop(path, None)
            return projection, None
        except (OSError, UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
            self._gaps[path] = signature
            code = str(error) if isinstance(error, ValueError) else _safe_code(error)
            return None, code if SAFE_TOKEN.fullmatch(code) else "receipt_invalid"

    def read_rust_jsonl(
        self, identities: Iterable[ProcessIdentity]
    ) -> tuple[list[dict[str, Any]], list[str]]:
        if self._rust_jsonl_disabled:
            return [], []
        path = self.root / f"llm-workbench-{self.capture_session}.jsonl"
        try:
            metadata = path.lstat()
        except FileNotFoundError:
            if (
                not self._rust_jsonl_missing_reported
                and time.monotonic() - self._started_monotonic >= 5
            ):
                self._rust_jsonl_missing_reported = True
                return [], ["rust_jsonl_missing"]
            return [], []
        except OSError:
            return [], ["rust_jsonl_stat_failed"]
        if path.is_symlink() or not path.is_file():
            self._rust_jsonl_disabled = True
            return [], ["rust_jsonl_type_invalid"]
        self._rust_jsonl_seen = True
        if metadata.st_size < self._rust_jsonl_offset:
            self._rust_jsonl_disabled = True
            return [], ["rust_jsonl_truncated"]
        gaps: list[str] = []
        if (
            metadata.st_size > MAX_RUST_JSONL_TOTAL_BYTES
            and not self._rust_jsonl_total_limit_reported
        ):
            self._rust_jsonl_total_limit_reported = True
            gaps.append("rust_jsonl_total_limit")
        readable_end = min(metadata.st_size, MAX_RUST_JSONL_TOTAL_BYTES)
        if self._rust_jsonl_offset >= readable_end:
            if metadata.st_size > MAX_RUST_JSONL_TOTAL_BYTES:
                self._rust_jsonl_disabled = True
            return [], gaps
        identities_by_pid: dict[int, list[ProcessIdentity]] = {}
        for identity in identities:
            identities_by_pid.setdefault(identity.pid, []).append(identity)
        projections: list[dict[str, Any]] = []
        read_started = self._rust_jsonl_offset
        try:
            with path.open("rb") as stream:
                stream.seek(self._rust_jsonl_offset)
                while (
                    stream.tell() < readable_end
                    and stream.tell() - read_started < MAX_RUST_JSONL_READ_BYTES
                ):
                    line_start = stream.tell()
                    remaining = min(
                        readable_end - line_start,
                        MAX_RUST_JSONL_READ_BYTES - (line_start - read_started),
                    )
                    raw = stream.readline(min(MAX_RUST_JSONL_LINE_BYTES + 1, remaining))
                    if len(raw) > MAX_RUST_JSONL_LINE_BYTES:
                        self._rust_jsonl_offset = readable_end
                        self._rust_jsonl_disabled = True
                        gaps.append("rust_jsonl_line_too_large")
                        break
                    if not raw.endswith(b"\n"):
                        self._rust_jsonl_offset = line_start
                        break
                    self._rust_jsonl_offset = stream.tell()
                    try:
                        document = json.loads(raw.decode("utf-8"))
                        projections.append(
                            self._project_rust_jsonl(document, identities_by_pid)
                        )
                    except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
                        code = str(error) if isinstance(error, ValueError) else "rust_jsonl_invalid"
                        gaps.append(
                            code
                            if SAFE_TOKEN.fullmatch(code)
                            else "rust_jsonl_invalid"
                        )
        except OSError:
            gaps.append("rust_jsonl_read_failed")
        if (
            self._rust_jsonl_offset >= MAX_RUST_JSONL_TOTAL_BYTES
            and metadata.st_size > MAX_RUST_JSONL_TOTAL_BYTES
        ):
            self._rust_jsonl_disabled = True
        return projections, gaps

    def _project_rust_jsonl(
        self,
        document: Any,
        identities_by_pid: dict[int, list[ProcessIdentity]],
    ) -> dict[str, Any]:
        if not isinstance(document, dict) or document.get("schema_version") != 1:
            raise ValueError("rust_jsonl_schema_invalid")
        if document.get("capture_session") != self.capture_session:
            raise ValueError("rust_jsonl_session_mismatch")
        if document.get("deadline_unix_ms") != self.deadline_unix_ms:
            raise ValueError("rust_jsonl_deadline_mismatch")
        writer_pid = _bounded_int(document.get("writer_pid"), maximum=2**32 - 1)
        writer_started_at_ms = _bounded_int(
            document.get("writer_started_at_unix_ms"), minimum=0
        )
        now_unix_ms = int(time.time() * 1000)
        identities_for_pid = identities_by_pid.get(writer_pid, []) if writer_pid is not None else []
        identity = next(
            (
                candidate
                for candidate in identities_for_pid
                if writer_started_at_ms is not None
                and candidate.started_at_ms
                <= writer_started_at_ms
                <= min(candidate.started_at_ms + 30_000, now_unix_ms + 5_000)
            ),
            None,
        )
        if not identities_for_pid:
            raise ValueError("rust_jsonl_writer_untracked")
        if identity is None:
            raise ValueError("rust_jsonl_writer_start_mismatch")
        observed_at_ms = _bounded_int(document.get("observed_at_unix_ms"), minimum=0)
        if observed_at_ms is None or not (
            writer_started_at_ms
            <= observed_at_ms
            <= min(self.deadline_unix_ms + 5_000, now_unix_ms + 5_000)
        ):
            raise ValueError("rust_jsonl_time_mismatch")
        instance_ref = document.get("instance_ref")
        if not isinstance(instance_ref, str) or not re.fullmatch(
            r"[0-9a-f]{16}", instance_ref
        ):
            raise ValueError("rust_jsonl_instance_invalid")
        elapsed_ms = _bounded_int(document.get("capture_elapsed_ms"), maximum=3_605_000)
        if elapsed_ms is None:
            raise ValueError("rust_jsonl_elapsed_invalid")
        event = _project_rust_capture_event(document.get("event"))
        return {
            "event": "safe_receipt",
            "receipt_schema": RUST_CAPTURE_SCHEMA,
            "writer_pid": writer_pid,
            "writer_started_at_unix_ms": writer_started_at_ms,
            "written_at_unix_ms": observed_at_ms,
            "capture_elapsed_ms": elapsed_ms,
            **event,
        }

    def _project(self, document: Any, identity: ProcessIdentity) -> dict[str, Any]:
        if not isinstance(document, dict):
            raise ValueError("receipt_not_object")
        schema_version = document.get("schema_version")
        writer_schema = document.get("schema")
        if (
            schema_version is not None
            and writer_schema is not None
            and schema_version != writer_schema
        ):
            raise ValueError("receipt_schema_conflict")
        schema = schema_version if schema_version is not None else writer_schema
        if schema not in {PROGRESS_SCHEMA, RECOVERY_SCHEMA}:
            raise ValueError("receipt_schema_invalid")
        if document.get("capture_session") != self.capture_session:
            raise ValueError("receipt_session_mismatch")
        if document.get("writer_pid") != identity.pid:
            raise ValueError("receipt_writer_mismatch")
        writer_started_at_ms = document.get("writer_started_at_unix_ms")
        if not isinstance(writer_started_at_ms, int) or isinstance(
            writer_started_at_ms, bool
        ):
            raise ValueError("receipt_writer_start_invalid")
        now_unix_ms = int(time.time() * 1000)
        if not identity.started_at_ms <= writer_started_at_ms <= min(
            identity.started_at_ms + 30_000, now_unix_ms + 5_000
        ):
            raise ValueError("receipt_writer_start_mismatch")
        written_at_ms = _bounded_int(document.get("written_at_unix_ms"), minimum=0)
        if written_at_ms is None:
            raise ValueError("receipt_written_time_invalid")
        if not identity.started_at_ms <= written_at_ms <= min(
            self.deadline_unix_ms + 5_000, now_unix_ms + 5_000
        ):
            raise ValueError("receipt_written_time_mismatch")
        capture_deadline_ms = document.get("capture_deadline_unix_ms")
        if (
            capture_deadline_ms is not None
            and capture_deadline_ms != self.deadline_unix_ms
        ):
            raise ValueError("receipt_deadline_mismatch")
        base = {
            "event": "safe_receipt",
            "receipt_schema": schema,
            "writer_pid": identity.pid,
            "generation": _bounded_int(document.get("generation"), minimum=0),
            "sequence": _bounded_int(document.get("sequence"), minimum=0),
            "written_at_unix_ms": written_at_ms,
            "writer_started_at_unix_ms": writer_started_at_ms,
        }
        if schema == PROGRESS_SCHEMA:
            base.update(_project_progress(document, written_at_ms=written_at_ms))
        else:
            base.update(_project_recovery(document))
        return base


def _bounded_int(value: Any, *, minimum: int = 0, maximum: int = 2**63 - 1) -> int | None:
    if isinstance(value, bool) or not isinstance(value, int):
        return None
    return value if minimum <= value <= maximum else None


def _safe_token(value: Any) -> str | None:
    return value if isinstance(value, str) and SAFE_TOKEN.fullmatch(value) else None


def _project_rust_recovery_envelope(document: Any) -> dict[str, Any] | None:
    if not isinstance(document, dict):
        return None
    if document.get("schema") != RECOVERY_SCHEMA:
        raise ValueError("rust_jsonl_recovery_schema_invalid")
    stage = document.get("stage")
    if stage not in {"open-step-scan", "envelope-parse", "catalog-compare"}:
        raise ValueError("rust_jsonl_recovery_stage_invalid")
    reason = document.get("reason")
    if reason not in {
        "open-step-count-invalid",
        "envelope-parse-invalid",
        "envelope-type-mismatch",
        "execution-id-mismatch",
        "registry-digest-mismatch",
        "descriptor-missing",
        "descriptor-mismatch",
    }:
        raise ValueError("rust_jsonl_recovery_reason_invalid")
    projected: dict[str, Any] = {
        "schema": RECOVERY_SCHEMA,
        "stage": stage,
        "reason": reason,
    }
    for key in (
        "live_execution_count",
        "execution_ordinal",
        "open_prepared_step_count",
        "descriptor_count",
        "descriptor_match_count",
        "descriptor_missing_count",
        "descriptor_mismatch_count",
        "current_catalog_descriptor_count",
        "health_only_mismatch_count",
        "health_checked_at_only_mismatch_count",
        "descriptor_non_health_mismatch_count",
    ):
        value = _bounded_int(document.get(key), maximum=2**31 - 1)
        if value is not None:
            projected[key] = value
    for key in (
        "envelope_parse_valid",
        "envelope_type_valid",
        "execution_id_matches",
        "management_registry_sha256_matches",
        "registry_hash_only_unattributed",
    ):
        value = document.get(key)
        if key in document and (isinstance(value, bool) or value is None):
            projected[key] = value
    for key in (
        "failing_execution_alias",
        "durable_registry_sha256_prefix",
        "current_registry_sha256_prefix",
    ):
        value = document.get(key)
        if isinstance(value, str) and re.fullmatch(r"[0-9a-f]{16}", value):
            projected[key] = value
    return projected


def _project_rust_process_diagnostic(document: Any) -> dict[str, Any] | None:
    if not isinstance(document, dict):
        return None
    projected: dict[str, Any] = {}
    exit_code = _bounded_int(document.get("exit_code"), minimum=-(2**31), maximum=2**31 - 1)
    if exit_code is not None:
        projected["exit_code"] = exit_code
    for key in ("stderr_kind", "error_code", "stage", "sqlite_errorname", "start_component"):
        value = _safe_token(document.get(key))
        if value is not None:
            projected[key] = value
    for key in ("exception_type", "frame_owner", "frame_function"):
        value = document.get(key)
        if isinstance(value, str) and STACK_TOKEN.fullmatch(value):
            projected[key] = value
    frame_line = _bounded_int(document.get("frame_line"), maximum=10_000_000)
    if frame_line is not None:
        projected["frame_line"] = frame_line
    for key in ("errno", "winerror", "sqlite_errorcode"):
        value = _bounded_int(document.get(key), minimum=-(2**31), maximum=2**31 - 1)
        if value is not None:
            projected[key] = value
    return projected


def _project_rust_capture_event(document: Any) -> dict[str, Any]:
    if not isinstance(document, dict):
        raise ValueError("rust_jsonl_event_invalid")
    source = document.get("source")
    if source not in {"desktop", "managed_sidecar"}:
        raise ValueError("rust_jsonl_source_invalid")
    phase = document.get("phase")
    allowed_phases = {
        "desktop": {
            "request_started",
            "inner_lock_wait_started",
            "inner_lock_acquired",
            "inner_lock_released",
            "protocol_dispatch_started",
            "request_finished",
            "capture_finished",
        },
        "managed_sidecar": {
            "request_started",
            "process_checked",
            "request_written",
            "response_wait_started",
            "cancel_written",
            "host_callback_begin",
            "host_callback_end",
            "request_finished",
            "process_failure",
            "health_started",
            "health_dispatch_started",
            "health_response_wait_started",
            "health_response_received",
            "health_finished",
        },
    }
    if phase not in allowed_phases[source]:
        raise ValueError("rust_jsonl_phase_invalid")
    result: dict[str, Any] = {"capture_source": source, "capture_phase": phase}
    operation_class = document.get("operation_class")
    if operation_class is not None:
        if operation_class not in {
            "repair_control",
            "beichen_task",
            "component_task",
            "resource_task",
            "llm_task",
            "llm_run",
            "llm_control",
            "runtime_activation",
            "runtime_maintenance",
            "health",
            "other",
        }:
            raise ValueError("rust_jsonl_operation_invalid")
        result["operation_class"] = operation_class
    for key in ("request_sequence", "worker_generation", "caller_request_sequence"):
        value = _bounded_int(document.get(key))
        if value is not None:
            result[key] = value
    elapsed_ms = _bounded_int(document.get("elapsed_ms"), maximum=3_605_000)
    if elapsed_ms is not None:
        result["phase_elapsed_ms"] = elapsed_ms
    for key in ("lock_wait_ms", "hold_elapsed_ms"):
        value = _bounded_int(document.get(key), maximum=3_605_000)
        if value is not None:
            result[key] = value
    outcome = document.get("outcome")
    if outcome in {"succeeded", "failed"}:
        result["outcome"] = outcome
    error_kind = _safe_token(document.get("error_kind"))
    if error_kind is not None:
        result["error_kind"] = error_kind
    error_code = _safe_token(document.get("error_code"))
    if error_code is not None:
        result["error_code"] = error_code
    callback_type = document.get("callback_type")
    if callback_type in {"foreground", "background"}:
        result["callback_type"] = callback_type
    if phase == "capture_finished":
        writer_dropped_events = _bounded_int(document.get("writer_dropped_events"))
        if writer_dropped_events is not None:
            result["writer_dropped_events"] = writer_dropped_events
        written_events = _bounded_int(document.get("written_events"), maximum=65_535)
        if written_events is not None:
            result["written_events"] = written_events
    if phase == "process_failure":
        cause = document.get("cause")
        if cause in {"Clean", "ExitCode", "Terminated", "SpawnFailed", "HealthFailed", "Lost"}:
            result["cause"] = cause
        exit_code = _bounded_int(
            document.get("exit_code"), minimum=-(2**31), maximum=2**31 - 1
        )
        if exit_code is not None:
            result["exit_code"] = exit_code
        diagnostic_code = _safe_token(document.get("diagnostic_code"))
        if diagnostic_code is not None:
            result["diagnostic_code"] = diagnostic_code
        observed_at_ms = _bounded_int(document.get("observed_at_unix_ms"), minimum=0)
        if observed_at_ms is not None:
            result["failure_observed_at_unix_ms"] = observed_at_ms
        process_diagnostic = _project_rust_process_diagnostic(
            document.get("process_diagnostic")
        )
        if process_diagnostic is not None:
            result["process_diagnostic"] = process_diagnostic
        recovery = _project_rust_recovery_envelope(document.get("recovery_envelope"))
        if recovery is not None:
            result["recovery_envelope"] = recovery
    return result


def _project_py_spy(document: Any, *, max_total_frames: int = 512) -> dict[str, Any]:
    if isinstance(document, dict):
        raw_threads = document.get("threads")
    else:
        raw_threads = document
    if not isinstance(raw_threads, list):
        raise ValueError("profiler_result_invalid")
    threads: list[dict[str, Any]] = []
    remaining_frames = max_total_frames
    dropped_threads = max(0, len(raw_threads) - 256)
    dropped_frames = 0
    for raw_thread in raw_threads[:256]:
        if not isinstance(raw_thread, dict):
            continue
        raw_frames = raw_thread.get("frames")
        if not isinstance(raw_frames, list):
            raw_frames = []
        allowed = min(len(raw_frames), 128, remaining_frames)
        frames: list[dict[str, Any]] = []
        for raw_frame in raw_frames[:allowed]:
            if not isinstance(raw_frame, dict):
                continue
            name = raw_frame.get("name")
            filename = raw_frame.get("filename")
            basename = Path(filename).name if isinstance(filename, str) else None
            frames.append(
                {
                    "function": name if isinstance(name, str) and STACK_TOKEN.fullmatch(name) else None,
                    "file": (
                        basename
                        if isinstance(basename, str) and STACK_TOKEN.fullmatch(basename)
                        else None
                    ),
                    "line": _bounded_int(raw_frame.get("line"), maximum=10_000_000),
                }
            )
        remaining_frames -= allowed
        dropped_frames += max(0, len(raw_frames) - allowed)
        thread_id = raw_thread.get("os_thread_id")
        if thread_id is None:
            thread_id = raw_thread.get("thread_id")
        threads.append(
            {
                "tid": _bounded_int(thread_id, maximum=2**64 - 1),
                "active": raw_thread.get("active")
                if isinstance(raw_thread.get("active"), bool)
                else None,
                "owns_gil": raw_thread.get("owns_gil")
                if isinstance(raw_thread.get("owns_gil"), bool)
                else None,
                "frames": frames,
            }
        )
        if remaining_frames == 0:
            dropped_threads += max(0, min(len(raw_threads), 256) - len(threads))
            break
    return {
        "threads": threads,
        "dropped_threads": dropped_threads,
        "dropped_frames": dropped_frames,
    }


_COMPACTION_PHASES = frozenset({"preflight", "skipped", "candidate_rejected", "rewrite_skipped", "rewrite_planned",
                               "stopped", "committed"})
_COMPACTION_REASONS = frozenset({
    "open_effect_attempt", "unsettled_approval_or_effect", "other_active_turn", "no_pressure_or_target_met",
    "no_eligible_history", "oldest_eligible_source_exceeds_summary_input_budget", "replaced_history_too_small_for_checkpoint",
    "protected_input_exceeds_channel_with_minimum_checkpoint", "projected_floor_at_channel_limit", "insufficient_optional_gain",
    "no_room_for_nonempty_shrinking_checkpoint", "nonfinal_or_tool_response", "invalid_summary_text",
    "invalid_checkpoint_identity", "summary_byte_limit", "summary_not_smaller_than_replaced_history", "invalid_summary_encoding",
    "assembled_size", "body_not_smaller_than_replaced_history", "no_shorter_nonempty_candidate",
    "model_authority_changed", "cancelled", "no_usable_checkpoint",
})
_COMPACTION_BUDGETS = (
    "initial_before_tokens", "before_tokens", "fixed_floor_tokens", "projected_floor_tokens", "after_tokens",
    "retain_percent", "requested_target_tokens", "target_tokens", "input_limit_tokens", "ceiling_tokens",
    "minimum_after_tokens", "summary_size_hint_bytes", "candidate_summary_bytes", "candidate_after_tokens",
    "source_body_bytes", "target_body_bytes",
)


def _project_compaction_admission(raw: Any, *, phase: Any, plan_ordinal: Any) -> dict[str, Any] | None:
    if (not isinstance(raw, dict) or phase not in _COMPACTION_PHASES or raw.get("phase") != phase
            or _bounded_int(raw.get("plan_ordinal"), minimum=1, maximum=8) != plan_ordinal or plan_ordinal is None):
        return None
    reason = raw.get("reason")
    projected = {
        "phase": phase,
        "plan_ordinal": plan_ordinal,
        "attempt": _bounded_int(raw.get("attempt"), minimum=1, maximum=2),
        "reason": reason if isinstance(reason, str) and reason in _COMPACTION_REASONS else None,
    }
    for key in _COMPACTION_BUDGETS:
        projected[key] = _bounded_int(raw.get(key), maximum=2**31 - 1)
    for key in ("ceiling_exceeded", "no_net_gain", "candidate_well_formed", "body_target_met"):
        projected[key] = raw.get(key) if type(raw.get(key)) is bool else None
    return projected


def _project_progress(
    document: dict[str, Any], *, written_at_ms: int | None = None
) -> dict[str, Any]:
    counts: dict[str, int] = {}
    raw_counts = document.get("active_state_counts")
    if isinstance(raw_counts, dict):
        for key, value in sorted(raw_counts.items()):
            token = _safe_token(key)
            count = _bounded_int(value, maximum=1_000_000)
            if token is not None and count is not None and len(counts) < 32:
                counts[token] = count
    transitions: list[dict[str, Any]] = []
    raw_transitions = document.get("transitions")
    if isinstance(raw_transitions, list):
        for raw in raw_transitions[-16:]:
            if not isinstance(raw, dict):
                continue
            progress = raw.get("progress")
            if not isinstance(progress, dict):
                progress = {}
            occurred_at_ms = _bounded_int(raw.get("occurred_at_unix_ms"), minimum=0)
            observed_age_ms = None
            if (
                written_at_ms is not None
                and occurred_at_ms is not None
                and occurred_at_ms <= written_at_ms
            ):
                observed_age_ms = min(written_at_ms - occurred_at_ms, 3_600_000)
            transition = {
                # `state`, `phase`, and `cycle_no` retain compatibility with the
                # original observer fixture. The remaining names are emitted by
                # the production Python progress writer.
                "state": _safe_token(raw.get("state")),
                "stage": _safe_token(raw.get("stage")),
                "phase": _safe_token(raw.get("phase")),
                "outcome": _safe_token(raw.get("outcome")),
                "cycle_no": _bounded_int(raw.get("cycle_no"), maximum=1_000_000_000),
                "cycle_ordinal": _bounded_int(
                    raw.get("cycle_ordinal"), maximum=1_000_000_000
                ),
                "controller_yield": _safe_token(raw.get("controller_yield")),
                "cycle_phase": _safe_token(progress.get("cycle_phase")),
                "latest_controller_yield": _safe_token(
                    progress.get("latest_controller_yield")
                ),
                "monotonic_age_ms": (
                    observed_age_ms
                    if observed_age_ms is not None
                    else _bounded_int(
                        raw.get("monotonic_age_ms"), maximum=3_600_000
                    )
                ),
            }
            if transition["stage"] == "interactive.compaction":
                alias = raw.get("execution_alias")
                compaction = _project_compaction_admission(progress.get("compaction_admission"),
                    phase=transition["outcome"], plan_ordinal=transition["cycle_ordinal"])
                if compaction is not None and isinstance(alias, str) and re.fullmatch(r"[0-9a-f]{16}", alias):
                    transition["compaction_admission"] = compaction
                    transition["execution_alias"] = alias
            transitions.append({k: v for k, v in transition.items() if v is not None})
    return {
        "active_state_counts": counts,
        "transition_tail": transitions,
        "producer_dropped_event_count": _bounded_int(
            document.get("dropped_event_count"), maximum=2**31 - 1
        ),
        "producer_queue_overflow_count": _bounded_int(
            document.get("queue_overflow_count"), maximum=2**31 - 1
        ),
        "producer_write_failure_count": _bounded_int(
            document.get("write_failure_count"), maximum=2**31 - 1
        ),
    }


def _project_recovery(document: dict[str, Any]) -> dict[str, Any]:
    predicates: dict[str, bool] = {}
    raw_predicates = document.get("predicates")
    if isinstance(raw_predicates, dict):
        for key, value in sorted(raw_predicates.items()):
            token = _safe_token(key)
            if token is not None and isinstance(value, bool) and len(predicates) < 64:
                predicates[token] = value
    counts: dict[str, int] = {}
    raw_counts = document.get("counts")
    if isinstance(raw_counts, dict):
        for key, value in sorted(raw_counts.items()):
            token = _safe_token(key)
            count = _bounded_int(value, maximum=1_000_000)
            if token is not None and count is not None and len(counts) < 64:
                counts[token] = count
    return {"predicates": predicates, "counts": counts}


class WindowsProcessObserver:
    def __init__(
        self,
        *,
        pid: int,
        executable: Path,
        root: Path,
        started_at_ms: int,
        duration: float,
        interval: float,
        output: Path,
        stop_file: Path,
        max_bytes: int,
        max_events: int,
        max_event_bytes: int,
        max_processes: int,
        max_threads: int,
        exit_grace: float,
        wait_chain_interval: float | None,
        wait_chain_timeout: float,
        safe_receipt_root: Path | None,
        capture_session: str | None,
        deadline_unix_ms: int | None = None,
        python_stack_targets: tuple[str, ...] = (),
        python_stack_delay: float = 10.0,
        python_stack_interval: float = 60.0,
        python_stack_timeout: float = 45.0,
        python_stack_max_captures: int = 2,
        max_process_samples_per_tick: int = 8,
        process_sample_budget_ms: int = 250,
        wait_chain_batch_size: int = 16,
        retention_receipt: dict[str, Any] | None = None,
    ) -> None:
        if psutil is None:
            raise RuntimeError("psutil_unavailable")
        if duration <= 0 or duration > MAX_OBSERVER_DURATION_SECONDS:
            raise ValueError(
                f"duration must be within (0, {MAX_OBSERVER_DURATION_SECONDS}]"
            )
        if interval < 0.05 or interval > 60:
            raise ValueError("interval must be within [0.05, 60]")
        if exit_grace < 0 or exit_grace > 60:
            raise ValueError("exit_grace must be within [0, 60]")
        if max_processes < 1 or max_processes > 512:
            raise ValueError("max_processes must be within [1, 512]")
        if max_threads < 1 or max_threads > 2048:
            raise ValueError("max_threads must be within [1, 2048]")
        if stop_file.exists():
            raise ValueError("stop file already exists")
        if (safe_receipt_root is None) != (capture_session is None):
            raise ValueError("safe receipt root and capture session must be supplied together")
        now_unix_ms = int(time.time() * 1000)
        if deadline_unix_ms is not None:
            if not now_unix_ms < deadline_unix_ms <= now_unix_ms + (
                MAX_OBSERVER_DURATION_SECONDS * 1000
            ):
                raise ValueError(
                    "deadline_unix_ms must be future and within "
                    f"{MAX_OBSERVER_DURATION_SECONDS} seconds"
                )
        if safe_receipt_root is not None and deadline_unix_ms is None:
            raise ValueError("safe receipt consumption requires the unified absolute deadline")
        invalid_stack_targets = set(python_stack_targets) - PYTHON_STACK_TARGETS
        if invalid_stack_targets:
            raise ValueError("python stack target is not in the diagnostic allowlist")
        if python_stack_delay < 0 or python_stack_delay > 3600:
            raise ValueError("python_stack_delay must be within [0, 3600]")
        if python_stack_interval < 30 or python_stack_interval > 600:
            raise ValueError("python_stack_interval must be within [30, 600]")
        if python_stack_timeout < 5 or python_stack_timeout > 60:
            raise ValueError("python_stack_timeout must be within [5, 60]")
        if python_stack_max_captures < 1 or python_stack_max_captures > 4:
            raise ValueError("python_stack_max_captures must be within [1, 4]")
        if not 1 <= max_process_samples_per_tick <= max_processes:
            raise ValueError(
                "max_process_samples_per_tick must be within [1, max_processes]"
            )
        if not 10 <= process_sample_budget_ms <= 5_000:
            raise ValueError("process_sample_budget_ms must be within [10, 5000]")
        if not 1 <= wait_chain_batch_size <= min(max_threads, 64):
            raise ValueError(
                "wait_chain_batch_size must be within [1, min(max_threads, 64)]"
            )
        self.pid = pid
        self.expected_executable = executable.resolve(strict=True)
        self.root = root.resolve(strict=True)
        self.started_at_ms = started_at_ms
        self.duration = duration
        self.deadline_unix_ms = deadline_unix_ms
        self.interval = interval
        self.stop_file = stop_file
        self.max_processes = max_processes
        self.max_threads = max_threads
        self.max_process_samples_per_tick = max_process_samples_per_tick
        self.process_sample_budget = process_sample_budget_ms / 1000
        self.sample_cursor = 0
        self.exit_grace = exit_grace
        self.wait_chain_interval = wait_chain_interval
        self.wait_chain_timeout = wait_chain_timeout
        self.writer = BoundedJsonl(
            output,
            max_bytes=max_bytes,
            max_events=max_events,
            max_event_bytes=max_event_bytes,
        )
        if safe_receipt_root is not None and capture_session is not None:
            assert deadline_unix_ms is not None
            self.receipts = SafeReceiptReader(
                safe_receipt_root, capture_session, deadline_unix_ms
            )
        else:
            self.receipts = None
        self.tracked: dict[tuple[int, int], ProcessIdentity] = {}
        self.active_by_pid: dict[int, tuple[int, int]] = {}
        self.previous: dict[tuple[int, int], PreviousMetrics] = {}
        self.exited_image_hashes: Counter[str] = Counter()
        self.root_key: tuple[int, int] | None = None
        self.root_exit_monotonic: float | None = None
        self.last_sample_monotonic: float | None = None
        self.next_wait_chain = 0.0
        self.wait_chain_batch_size = wait_chain_batch_size
        self.wait_chain_process_cursor = 0
        self.wait_chain_capture: WaitChainCapture | None = None
        self.python_stack_targets = {item.casefold() for item in python_stack_targets}
        self.python_stack_delay = python_stack_delay
        self.python_stack_interval = python_stack_interval
        self.python_stack_timeout = python_stack_timeout
        self.python_stack_max_captures = python_stack_max_captures
        self.py_spy_path = _vendored_py_spy() if python_stack_targets else None
        self.stack_capture: StackCapture | None = None
        self.stack_capture_counts: Counter[tuple[int, int]] = Counter()
        self.stack_next_allowed: dict[tuple[int, int], float] = {}
        self.stack_capture_total = 0
        self.next_stack_capture = float("inf")
        self.retention_receipt = retention_receipt

    def _bind_root(self) -> ProcessIdentity:
        process = psutil.Process(self.pid)
        actual_start = _start_ms(process)
        if actual_start != self.started_at_ms:
            raise ValueError("root process start time mismatch")
        actual_executable = Path(process.exe()).resolve(strict=True)
        if not _same_file(actual_executable, self.expected_executable):
            raise ValueError("root process executable mismatch")
        try:
            common = os.path.commonpath([_path_key(actual_executable), _path_key(self.root)])
        except ValueError as error:
            raise ValueError("root process executable is outside the expected root") from error
        if common != _path_key(self.root):
            raise ValueError("root process executable is outside the expected root")
        now = time.monotonic()
        identity = ProcessIdentity(
            pid=self.pid,
            ppid=process.ppid(),
            started_at_ms=actual_start,
            executable_hash=_path_hash(actual_executable),
            executable=actual_executable,
            nonce=_instance_nonce(self.pid, actual_start, actual_executable),
            first_seen_monotonic=now,
            last_seen_monotonic=now,
        )
        key = (identity.pid, identity.started_at_ms)
        self.tracked[key] = identity
        self.active_by_pid[identity.pid] = key
        self.root_key = key
        return identity

    def run(self) -> str:
        reason = "deadline"
        started = time.monotonic()
        try:
            root = self._bind_root()
            duration_deadline = started + self.duration
            if self.deadline_unix_ms is not None:
                absolute_remaining = max(
                    0.0,
                    (self.deadline_unix_ms - int(time.time() * 1000)) / 1000,
                )
                deadline = min(duration_deadline, started + absolute_remaining)
            else:
                deadline = duration_deadline
            if self.python_stack_targets:
                self.next_stack_capture = started + self.python_stack_delay
            self.writer.write(
                {
                    "event": "observer_started",
                    "root_pid": root.pid,
                    "root_started_at_unix_ms": root.started_at_ms,
                    "root_executable_hash": root.executable_hash,
                    "expected_root_hash": _path_hash(self.root),
                    "deadline_unix_ms": int(
                        time.time() * 1000 + max(0.0, deadline - started) * 1000
                    ),
                    "interval_ms": int(self.interval * 1000),
                    "limits": {
                        "max_bytes": self.writer.max_bytes,
                        "max_events": self.writer.max_events,
                        "max_event_bytes": self.writer.max_event_bytes,
                        "max_processes": self.max_processes,
                        "max_process_samples_per_tick": (
                            self.max_process_samples_per_tick
                        ),
                        "process_sample_budget_ms": int(
                            self.process_sample_budget * 1000
                        ),
                        "max_threads_per_process": self.max_threads,
                        "wait_chain_batch_size": self.wait_chain_batch_size,
                    },
                    "capabilities": {
                        "metrics": True,
                        "thread_cpu": True,
                        "wait_chain": bool(self.wait_chain_interval) and os.name == "nt",
                        "native_stacks": bool(self.python_stack_targets),
                        "stderr": "unavailable_not_stream_owner",
                    },
                }
            )
            if self.retention_receipt is not None:
                self.writer.write(
                    {"event": "diagnostic_retention", **self.retention_receipt}
                )
            while True:
                now = time.monotonic()
                if self.stop_file.exists():
                    reason = "stop_file"
                    break
                if now >= deadline:
                    break
                self._sample(now)
                if self.root_exit_monotonic is not None:
                    active = [item for item in self.tracked.values() if not item.exited]
                    if not active or now - self.root_exit_monotonic >= self.exit_grace:
                        reason = "root_exit"
                        break
                time.sleep(min(self.interval, max(0.0, deadline - time.monotonic())))
            return reason
        except BaseException as error:
            reason = "observer_error"
            self.writer.write(
                {"event": "observer_error", "code": _safe_code(error)},
            )
            raise
        finally:
            self._stop_wait_chain_capture("observer_stopped")
            self._stop_stack_capture("observer_stopped")
            self.writer.close(
                {
                    "event": "observer_stopped",
                    "reason": reason,
                    "elapsed_ms": int((time.monotonic() - started) * 1000),
                    "tracked_processes": len(self.tracked),
                    "active_processes": sum(
                        1 for identity in self.tracked.values() if not identity.exited
                    ),
                    "python_stack_captures": self.stack_capture_total,
                }
            )

    def _sample(self, now: float) -> None:
        if self.last_sample_monotonic is not None:
            elapsed = now - self.last_sample_monotonic
            if elapsed > max(self.interval * 2.5, self.interval + 0.25):
                self.writer.write(
                    {
                        "event": "sampling_gap",
                        "elapsed_ms": int(elapsed * 1000),
                        "expected_ms": int(self.interval * 1000),
                    }
                )
        self.last_sample_monotonic = now
        self._discover(now)
        live: list[tuple[ProcessIdentity, Any]] = []
        for key, identity in list(self.tracked.items()):
            if identity.exited:
                continue
            try:
                process = psutil.Process(identity.pid)
                if _start_ms(process) != identity.started_at_ms:
                    self._mark_exit(key, identity, "pid_reused")
                    continue
                identity.last_seen_monotonic = now
                live.append((identity, process))
            except (psutil.NoSuchProcess, psutil.ZombieProcess):
                self._mark_exit(key, identity, "exited")
            except psutil.AccessDenied:
                self.writer.write(
                    {
                        "event": "process_gap",
                        "pid": identity.pid,
                        "started_at_unix_ms": identity.started_at_ms,
                        "code": "access_denied",
                    }
                )
        self._sample_metric_batch(now, live)
        if self.receipts is not None:
            receipt_identities = (
                identity
                for identity in self.tracked.values()
                if not identity.exited
                or now - identity.last_seen_monotonic <= self.exit_grace
            )
            for path, identity in self.receipts.candidates(receipt_identities):
                projection, gap = self.receipts.read_changed(path, identity)
                if projection is not None:
                    self.writer.write(projection)
                elif gap is not None:
                    self.writer.write(
                        {
                            "event": "safe_receipt_gap",
                            "writer_pid": identity.pid,
                            "code": gap,
                        }
                    )
            rust_projections, rust_gaps = self.receipts.read_rust_jsonl(
                self.tracked.values()
            )
            for projection in rust_projections:
                self.writer.write(projection)
            for gap in rust_gaps:
                self.writer.write(
                    {
                        "event": "safe_receipt_gap",
                        "receipt_schema": RUST_CAPTURE_SCHEMA,
                        "code": gap,
                    }
                )
        self._poll_or_start_wait_chain_capture(now, live)
        self._poll_or_start_stack_capture(now, live)

    def _sample_metric_batch(
        self, now: float, live: list[tuple[ProcessIdentity, Any]]
    ) -> None:
        live_by_key = {
            (identity.pid, identity.started_at_ms): (identity, process)
            for identity, process in live
        }
        root = live_by_key.get(self.root_key) if self.root_key is not None else None
        children = [
            pair
            for key, pair in sorted(live_by_key.items())
            if key != self.root_key
        ]
        selected: list[tuple[ProcessIdentity, Any]] = []
        if root is not None:
            selected.append(root)
        child_slots = max(0, self.max_process_samples_per_tick - len(selected))
        ordered_children: list[tuple[ProcessIdentity, Any]] = []
        if children:
            start = self.sample_cursor % len(children)
            ordered_children = children[start:] + children[:start]
            selected.extend(ordered_children[:child_slots])
        sampling_started = time.monotonic()
        sampled = 0
        sampled_children = 0
        for identity, process in selected:
            if sampled and time.monotonic() - sampling_started >= self.process_sample_budget:
                break
            self._sample_process(identity, process, now)
            sampled += 1
            if (identity.pid, identity.started_at_ms) != self.root_key:
                sampled_children += 1
        elapsed_ms = int((time.monotonic() - sampling_started) * 1000)
        if children:
            advance = sampled_children
            if advance == 0 and len(live) > sampled:
                advance = 1
            self.sample_cursor = (self.sample_cursor + advance) % len(children)
        deferred = max(0, len(live) - sampled)
        if deferred or elapsed_ms > int(self.process_sample_budget * 1000):
            reasons = []
            if len(live) > self.max_process_samples_per_tick:
                reasons.append("tick_count_budget")
            if elapsed_ms >= int(self.process_sample_budget * 1000):
                reasons.append("tick_time_budget")
            self.writer.write(
                {
                    "event": "sampling_deferred",
                    "live_processes": len(live),
                    "sampled_processes": sampled,
                    "deferred_processes": deferred,
                    "elapsed_ms": elapsed_ms,
                    "reasons": reasons,
                }
            )

    def _poll_or_start_stack_capture(
        self, now: float, live: list[tuple[ProcessIdentity, Any]]
    ) -> None:
        active = self.stack_capture
        if active is not None:
            if active.target.exited:
                self._stop_stack_capture("target_exited", now=now)
                return
            if active.process.poll() is not None:
                stdout, _ = active.process.communicate()
                self.stack_capture = None
                key = (active.target.pid, active.target.started_at_ms)
                self.stack_next_allowed[key] = now + self.python_stack_interval
                if active.process.returncode != 0:
                    self._write_stack_gap(active.target, "profiler_exit_nonzero")
                    return
                if len(stdout.encode("utf-8")) > 2 * 1024 * 1024:
                    self._write_stack_gap(active.target, "profiler_output_too_large")
                    return
                try:
                    projection = _project_py_spy(json.loads(stdout))
                except (json.JSONDecodeError, ValueError):
                    self._write_stack_gap(active.target, "profiler_result_invalid")
                    return
                self.writer.write(
                    {
                        "event": "python_stack_sample",
                        "pid": active.target.pid,
                        "started_at_unix_ms": active.target.started_at_ms,
                        **projection,
                    }
                )
                return
            if now - active.started_monotonic >= self.python_stack_timeout:
                self._stop_stack_capture("profiler_timeout", now=now)
            return
        if (
            self.py_spy_path is None
            or now < self.next_stack_capture
            or self.stack_capture_total >= self.python_stack_max_captures
        ):
            return
        target = self._select_stack_target(now, live)
        if target is None:
            return
        command = [
            str(self.py_spy_path),
            "dump",
            "--json",
            "--nonblocking",
            "--pid",
            str(target.pid),
        ]
        creation_flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
        try:
            process = subprocess.Popen(
                command,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                encoding="utf-8",
                creationflags=creation_flags,
            )
        except OSError as error:
            self._write_stack_gap(target, _safe_code(error))
            self.stack_next_allowed[(target.pid, target.started_at_ms)] = (
                now + self.python_stack_interval
            )
            return
        self.stack_capture = StackCapture(
            process=process, target=target, started_monotonic=now
        )
        self.stack_capture_counts[(target.pid, target.started_at_ms)] += 1
        self.stack_capture_total += 1

    def _select_stack_target(
        self, now: float, live: list[tuple[ProcessIdentity, Any]]
    ) -> ProcessIdentity | None:
        candidates = [
            identity
            for identity, _ in live
            if identity.executable is not None
            and identity.executable.name.casefold() in self.python_stack_targets
            and now
            >= self.stack_next_allowed.get(
                (identity.pid, identity.started_at_ms), float("-inf")
            )
        ]
        if not candidates:
            return None
        return min(
            candidates,
            key=lambda item: (
                0
                if item.executable is not None
                and item.executable.name.casefold() == "llm-workbench-sidecar.exe"
                else 1,
                self.stack_capture_counts[(item.pid, item.started_at_ms)],
                -item.first_seen_monotonic,
                item.pid,
            ),
        )

    def _write_stack_gap(self, target: ProcessIdentity, code: str) -> None:
        self.writer.write(
            {
                "event": "python_stack_gap",
                "pid": target.pid,
                "started_at_unix_ms": target.started_at_ms,
                "code": code,
            }
        )

    def _stop_stack_capture(self, code: str, *, now: float | None = None) -> None:
        active = self.stack_capture
        if active is None:
            return
        self.stack_capture = None
        try:
            active.process.kill()
            active.process.communicate(timeout=5)
        except (OSError, subprocess.TimeoutExpired):
            pass
        stopped_at = time.monotonic() if now is None else now
        self.stack_next_allowed[(active.target.pid, active.target.started_at_ms)] = (
            stopped_at + self.python_stack_interval
        )
        self._write_stack_gap(active.target, code)

    def _discover(self, now: float) -> None:
        # Toolhelp returns only PID/parent identity. Expensive process handles are
        # opened solely for candidates whose parent is already tracked.
        pending = {
            pid: (ppid, 0) for pid, ppid in _pid_parent_snapshot().items()
        }
        added = True
        while added and len(self.active_by_pid) < self.max_processes:
            added = False
            for pid, (ppid, started_at_ms) in list(pending.items()):
                if pid in self.active_by_pid:
                    pending.pop(pid, None)
                    continue
                if ppid not in self.active_by_pid:
                    continue
                if len(self.active_by_pid) >= self.max_processes:
                    break
                parent_key = self.active_by_pid[ppid]
                parent = self.tracked[parent_key]
                try:
                    process = psutil.Process(pid)
                    started_at_ms = _start_ms(process)
                    if started_at_ms < parent.started_at_ms:
                        pending.pop(pid, None)
                        continue
                    executable = Path(process.exe()).resolve(strict=True)
                    executable_hash = _path_hash(executable)
                    nonce = _instance_nonce(pid, started_at_ms, executable)
                except psutil.AccessDenied:
                    executable = None
                    executable_hash = None
                    nonce = None
                except (psutil.NoSuchProcess, psutil.ZombieProcess, OSError):
                    pending.pop(pid, None)
                    continue
                identity = ProcessIdentity(
                    pid=pid,
                    ppid=ppid,
                    started_at_ms=started_at_ms,
                    executable_hash=executable_hash,
                    executable=executable,
                    nonce=nonce,
                    first_seen_monotonic=now,
                    last_seen_monotonic=now,
                )
                key = (pid, started_at_ms)
                self.tracked[key] = identity
                self.active_by_pid[pid] = key
                restart = bool(
                    executable_hash and self.exited_image_hashes[executable_hash] > 0
                )
                self.writer.write(
                    {
                        "event": "process_restart" if restart else "process_birth",
                        "pid": pid,
                        "ppid": ppid,
                        "started_at_unix_ms": started_at_ms,
                        "executable_hash": executable_hash,
                    }
                )
                pending.pop(pid, None)
                added = True
        capped_candidates = (
            sum(
                1
                for pid, (ppid, _) in pending.items()
                if pid not in self.active_by_pid and ppid in self.active_by_pid
            )
            if len(self.active_by_pid) >= self.max_processes
            else 0
        )
        if capped_candidates:
            self.writer.dropped["process_tracking_cap"] += capped_candidates

    def _mark_exit(
        self, key: tuple[int, int], identity: ProcessIdentity, disposition: str
    ) -> None:
        identity.exited = True
        if self.active_by_pid.get(identity.pid) == key:
            self.active_by_pid.pop(identity.pid, None)
        if identity.executable_hash:
            self.exited_image_hashes[identity.executable_hash] += 1
        exit_code: int | None = None
        try:
            value = psutil.Process(identity.pid).wait(timeout=0)
            if isinstance(value, int):
                exit_code = value
        except (psutil.Error, OSError):
            pass
        self.writer.write(
            {
                "event": "process_exit",
                "pid": identity.pid,
                "started_at_unix_ms": identity.started_at_ms,
                "disposition": disposition,
                "exit_code": exit_code,
            }
        )
        if key == self.root_key and self.root_exit_monotonic is None:
            self.root_exit_monotonic = time.monotonic()

    def _sample_process(
        self, identity: ProcessIdentity, process: Any, sampled_at_monotonic: float
    ) -> None:
        key = (identity.pid, identity.started_at_ms)
        errors: set[str] = set()
        try:
            with process.oneshot():
                cpu = process.cpu_times()
                memory = process.memory_info()
                thread_rows = process.threads()
                try:
                    handles = process.num_handles()
                except (AttributeError, psutil.Error, OSError) as error:
                    handles = None
                    errors.add(_safe_code(error))
                try:
                    io = process.io_counters()
                except (AttributeError, psutil.Error, OSError) as error:
                    io = None
                    errors.add(_safe_code(error))
        except (psutil.Error, OSError) as error:
            self.writer.write(
                {
                    "event": "process_gap",
                    "pid": identity.pid,
                    "started_at_unix_ms": identity.started_at_ms,
                    "code": _safe_code(error),
                }
            )
            return
        thread_rows = sorted(thread_rows, key=lambda row: row.id)
        dropped_threads = max(0, len(thread_rows) - self.max_threads)
        selected_threads = thread_rows[: self.max_threads]
        current_threads = {
            int(row.id): (float(row.user_time), float(row.system_time))
            for row in selected_threads
        }
        previous = self.previous.get(key)
        thread_projection = []
        for tid, (user_time, system_time) in current_threads.items():
            old = previous.threads.get(tid) if previous else None
            thread_projection.append(
                {
                    "tid": tid,
                    "user_cpu_ms": int(user_time * 1000),
                    "system_cpu_ms": int(system_time * 1000),
                    "user_cpu_delta_ms": (
                        int(max(0.0, user_time - old[0]) * 1000) if old else None
                    ),
                    "system_cpu_delta_ms": (
                        int(max(0.0, system_time - old[1]) * 1000) if old else None
                    ),
                }
            )
        read_bytes = int(io.read_bytes) if io is not None else None
        write_bytes = int(io.write_bytes) if io is not None else None
        read_count = int(io.read_count) if io is not None else None
        write_count = int(io.write_count) if io is not None else None
        private_bytes = getattr(memory, "private", None)
        self.writer.write(
            {
                "event": "process_sample",
                "pid": identity.pid,
                "started_at_unix_ms": identity.started_at_ms,
                "sample_elapsed_ms": (
                    int(max(0.0, sampled_at_monotonic - previous.sampled_at_monotonic) * 1000)
                    if previous
                    else None
                ),
                "cpu": {
                    "user_ms": int(float(cpu.user) * 1000),
                    "system_ms": int(float(cpu.system) * 1000),
                    "user_delta_ms": (
                        int(max(0.0, float(cpu.user) - previous.process_user) * 1000)
                        if previous
                        else None
                    ),
                    "system_delta_ms": (
                        int(max(0.0, float(cpu.system) - previous.process_system) * 1000)
                        if previous
                        else None
                    ),
                },
                "memory": {
                    "rss_bytes": int(memory.rss),
                    "private_bytes": int(private_bytes) if private_bytes is not None else None,
                },
                "handle_count": int(handles) if handles is not None else None,
                "thread_count": len(thread_rows),
                "threads": thread_projection,
                "dropped_threads": dropped_threads,
                "io": {
                    "read_bytes": read_bytes,
                    "write_bytes": write_bytes,
                    "read_count": read_count,
                    "write_count": write_count,
                    "read_bytes_delta": _delta(
                        read_bytes, previous.read_bytes if previous else None
                    ),
                    "write_bytes_delta": _delta(
                        write_bytes, previous.write_bytes if previous else None
                    ),
                    "read_count_delta": _delta(
                        read_count, previous.read_count if previous else None
                    ),
                    "write_count_delta": _delta(
                        write_count, previous.write_count if previous else None
                    ),
                },
                "gaps": sorted(errors),
            }
        )
        if dropped_threads:
            self.writer.dropped["thread_sample_cap"] += dropped_threads
        self.previous[key] = PreviousMetrics(
            process_user=float(cpu.user),
            process_system=float(cpu.system),
            read_bytes=read_bytes,
            write_bytes=write_bytes,
            read_count=read_count,
            write_count=write_count,
            threads=current_threads,
            sampled_at_monotonic=sampled_at_monotonic,
        )

    def _poll_or_start_wait_chain_capture(
        self, now: float, live: list[tuple[ProcessIdentity, Any]]
    ) -> None:
        active = self.wait_chain_capture
        if active is not None:
            if active.process.poll() is not None:
                self._finish_wait_chain_capture(active, terminal_gap=None)
                return
            if now - active.started_monotonic >= self.wait_chain_timeout:
                self._stop_wait_chain_capture("helper_timeout")
            return
        if (
            self.wait_chain_interval is None
            or os.name != "nt"
            or now < self.next_wait_chain
        ):
            return
        self.next_wait_chain = now + self.wait_chain_interval
        targets = self._select_wait_chain_targets(live)
        if not targets:
            self.writer.write(
                {
                    "event": "wait_chain_gap",
                    "code": "no_cached_threads",
                    "requested_threads": 0,
                    "completed_threads": 0,
                }
            )
            return
        command = [
            sys.executable,
            str(Path(__file__).resolve()),
            "--wct-helper-jsonl",
            ",".join(str(item) for item in targets),
        ]
        creation_flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
        try:
            process = subprocess.Popen(
                command,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                encoding="utf-8",
                creationflags=creation_flags,
            )
        except OSError as error:
            self.writer.write(
                {
                    "event": "wait_chain_gap",
                    "code": _safe_code(error),
                    "requested_threads": len(targets),
                    "completed_threads": 0,
                }
            )
            return
        self.wait_chain_capture = WaitChainCapture(
            process=process,
            targets=targets,
            tracked_pids={identity.pid for identity, _ in live},
            started_monotonic=now,
        )

    def _select_wait_chain_targets(
        self, live: list[tuple[ProcessIdentity, Any]]
    ) -> dict[int, ProcessIdentity]:
        rows: list[tuple[ProcessIdentity, list[int]]] = []
        for identity, _ in sorted(
            live, key=lambda item: (item[0].started_at_ms, item[0].pid)
        ):
            previous = self.previous.get((identity.pid, identity.started_at_ms))
            if previous is not None and previous.threads:
                rows.append((identity, sorted(previous.threads)))
        if not rows:
            return {}
        start = self.wait_chain_process_cursor % len(rows)
        rows = rows[start:] + rows[:start]
        self.wait_chain_process_cursor = (self.wait_chain_process_cursor + 1) % len(rows)
        selected: dict[int, ProcessIdentity] = {}
        ordinal = 0
        while len(selected) < self.wait_chain_batch_size:
            added = False
            for identity, thread_ids in rows:
                if ordinal < len(thread_ids):
                    selected[thread_ids[ordinal]] = identity
                    added = True
                    if len(selected) >= self.wait_chain_batch_size:
                        break
            if not added:
                break
            ordinal += 1
        return selected

    def _finish_wait_chain_capture(
        self, active: WaitChainCapture, *, terminal_gap: str | None
    ) -> None:
        if self.wait_chain_capture is active:
            self.wait_chain_capture = None
        try:
            stdout, _ = active.process.communicate(timeout=1)
        except (OSError, subprocess.TimeoutExpired):
            stdout = ""
            terminal_gap = terminal_gap or "helper_collect_failed"
        if len(stdout.encode("utf-8")) > 256 * 1024:
            stdout = ""
            terminal_gap = "helper_output_too_large"
        chains, thread_gaps, parser_gaps = _project_wait_chain_jsonl(
            stdout,
            targets=active.targets,
            tracked_pids=active.tracked_pids,
        )
        for gap in thread_gaps:
            self.writer.write({"event": "wait_chain_gap", **gap})
        completed_threads = len(chains) + len(thread_gaps)
        if not stdout and terminal_gap is None:
            terminal_gap = "helper_empty_output"
        if chains or thread_gaps or parser_gaps:
            self.writer.write(
                {
                    "event": "wait_chain_sample",
                    "chains": chains,
                    "requested_threads": len(active.targets),
                    "completed_threads": completed_threads,
                    "partial": bool(
                        terminal_gap
                        or parser_gaps
                        or completed_threads < len(active.targets)
                    ),
                    "gaps": sorted(parser_gaps),
                }
            )
        if active.process.returncode not in {None, 0}:
            terminal_gap = terminal_gap or "helper_failed"
        if terminal_gap is not None:
            self.writer.write(
                {
                    "event": "wait_chain_gap",
                    "code": terminal_gap,
                    "requested_threads": len(active.targets),
                    "completed_threads": completed_threads,
                }
            )

    def _stop_wait_chain_capture(self, code: str) -> None:
        active = self.wait_chain_capture
        if active is None:
            return
        try:
            active.process.kill()
        except OSError:
            pass
        self._finish_wait_chain_capture(active, terminal_gap=code)


def _project_wait_chain_jsonl(
    stdout: str,
    *,
    targets: dict[int, ProcessIdentity],
    tracked_pids: set[int],
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], set[str]]:
    chains: list[dict[str, Any]] = []
    thread_gaps: list[dict[str, Any]] = []
    parser_gaps: set[str] = set()
    completed: set[int] = set()
    lines = stdout.splitlines(keepends=True)
    for raw_line in lines:
        if not raw_line.endswith(("\n", "\r")):
            parser_gaps.add("helper_partial_line")
            continue
        if len(raw_line.encode("utf-8")) > 64 * 1024:
            parser_gaps.add("helper_line_too_large")
            continue
        try:
            document = json.loads(raw_line)
        except json.JSONDecodeError:
            parser_gaps.add("helper_invalid_json")
            continue
        if not isinstance(document, dict):
            parser_gaps.add("helper_invalid_record")
            continue
        kind = document.get("kind")
        thread_id = _bounded_int(document.get("thread_id"), maximum=2**32 - 1)
        target = targets.get(thread_id) if thread_id is not None else None
        if kind == "gap" and target is None:
            code = _safe_token(document.get("code"))
            parser_gaps.add(code or "helper_unbound_gap")
            continue
        if target is None or thread_id in completed:
            parser_gaps.add("helper_untracked_or_duplicate_thread")
            continue
        completed.add(thread_id)
        if kind == "gap":
            thread_gaps.append(
                {
                    "pid": target.pid,
                    "started_at_unix_ms": target.started_at_ms,
                    "thread_id": thread_id,
                    "code": _safe_token(document.get("code"))
                    or "thread_query_failed",
                }
            )
            continue
        chain = document.get("chain")
        if kind != "chain" or not isinstance(chain, dict):
            parser_gaps.add("helper_invalid_record")
            continue
        projected_nodes: list[dict[str, Any]] = []
        raw_nodes = chain.get("nodes")
        for node in raw_nodes if isinstance(raw_nodes, list) else []:
            if not isinstance(node, dict):
                continue
            blocker_pid = _bounded_int(node.get("process_id"), maximum=2**32 - 1)
            blocker_is_tracked = blocker_pid in tracked_pids
            status = _bounded_int(node.get("object_status"), maximum=64)
            projected_nodes.append(
                {
                    "object_type": _bounded_int(node.get("object_type"), maximum=64),
                    "object_status": status,
                    "thread_id": (
                        _bounded_int(node.get("thread_id"), maximum=2**32 - 1)
                        if blocker_is_tracked
                        else None
                    ),
                    "process_id": blocker_pid if blocker_is_tracked else None,
                    "external_blocker": bool(
                        blocker_pid is not None
                        and blocker_pid != 0
                        and not blocker_is_tracked
                    ),
                    "wait_time_ms": (
                        _bounded_int(node.get("wait_time_ms"), maximum=2**32 - 1)
                        if status == 3
                        else None
                    ),
                    "context_switches": _bounded_int(
                        node.get("context_switches"), maximum=2**32 - 1
                    ),
                }
            )
        chains.append(
            {
                "thread_id": thread_id,
                "owner_pid": target.pid,
                "owner_started_at_unix_ms": target.started_at_ms,
                "cycle": chain.get("cycle") is True,
                "nodes": projected_nodes[:16],
            }
        )
    return chains, thread_gaps, parser_gaps


def _same_file(left: Path, right: Path) -> bool:
    try:
        return os.path.samefile(left, right)
    except OSError:
        return _path_key(left) == _path_key(right)


def _wct_helper(thread_ids: list[int], *, jsonl: bool = False) -> int:
    def emit(record: dict[str, Any]) -> None:
        print(json.dumps(record, separators=(",", ":")), flush=True)

    if os.name != "nt":
        if jsonl:
            emit({"kind": "gap", "code": "platform_unsupported"})
        else:
            print(json.dumps({"chains": [], "gaps": ["platform_unsupported"]}))
        return 0
    from ctypes import wintypes

    advapi = ctypes.WinDLL("advapi32", use_last_error=True)
    WCT_MAX_NODE_COUNT = 16
    WCT_OBJNAME_LENGTH = 128

    class LockObject(ctypes.Structure):
        _fields_ = [
            ("ObjectName", wintypes.WCHAR * WCT_OBJNAME_LENGTH),
            ("Timeout", ctypes.c_int64),
            ("Alertable", wintypes.BOOL),
        ]

    class ThreadObject(ctypes.Structure):
        _fields_ = [
            ("ProcessId", wintypes.DWORD),
            ("ThreadId", wintypes.DWORD),
            ("WaitTime", wintypes.DWORD),
            ("ContextSwitches", wintypes.DWORD),
        ]

    class ObjectUnion(ctypes.Union):
        _fields_ = [("LockObject", LockObject), ("ThreadObject", ThreadObject)]

    class WaitChainNode(ctypes.Structure):
        _anonymous_ = ("Object",)
        _fields_ = [
            ("ObjectType", ctypes.c_int),
            ("ObjectStatus", ctypes.c_int),
            ("Object", ObjectUnion),
        ]

    advapi.OpenThreadWaitChainSession.argtypes = [wintypes.DWORD, ctypes.c_void_p]
    advapi.OpenThreadWaitChainSession.restype = wintypes.HANDLE
    advapi.GetThreadWaitChain.argtypes = [
        wintypes.HANDLE,
        ctypes.c_void_p,
        wintypes.DWORD,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
        ctypes.POINTER(WaitChainNode),
        ctypes.POINTER(wintypes.BOOL),
    ]
    advapi.GetThreadWaitChain.restype = wintypes.BOOL
    advapi.CloseThreadWaitChainSession.argtypes = [wintypes.HANDLE]
    session = advapi.OpenThreadWaitChainSession(0, None)
    if not session:
        if jsonl:
            emit({"kind": "gap", "code": "session_open_failed"})
        else:
            print(json.dumps({"chains": [], "gaps": ["session_open_failed"]}))
        return 0
    chains: list[dict[str, Any]] = []
    gaps: list[str] = []
    try:
        for tid in thread_ids[:2048]:
            count = wintypes.DWORD(WCT_MAX_NODE_COUNT)
            cycle = wintypes.BOOL(False)
            nodes = (WaitChainNode * WCT_MAX_NODE_COUNT)()
            ok = advapi.GetThreadWaitChain(
                session, None, 1, tid, ctypes.byref(count), nodes, ctypes.byref(cycle)
            )
            if not ok:
                code = f"thread_query_error_{ctypes.get_last_error()}"
                if jsonl:
                    emit({"kind": "gap", "thread_id": tid, "code": code})
                else:
                    gaps.append(code)
                continue
            projected = []
            for index in range(min(count.value, WCT_MAX_NODE_COUNT)):
                node = nodes[index]
                row: dict[str, Any] = {
                    "object_type": int(node.ObjectType),
                    "object_status": int(node.ObjectStatus),
                }
                if node.ObjectType == 8:
                    row.update(
                        {
                            "process_id": int(node.ThreadObject.ProcessId),
                            "thread_id": int(node.ThreadObject.ThreadId),
                            "wait_time_ms": int(node.ThreadObject.WaitTime),
                            "context_switches": int(node.ThreadObject.ContextSwitches),
                        }
                    )
                projected.append(row)
            chain = {
                "thread_id": tid,
                "cycle": bool(cycle.value),
                "nodes": projected,
            }
            if jsonl:
                emit({"kind": "chain", "thread_id": tid, "chain": chain})
            else:
                chains.append(chain)
    finally:
        advapi.CloseThreadWaitChainSession(session)
    if not jsonl:
        print(json.dumps({"chains": chains, "gaps": gaps}, separators=(",", ":")))
    return 0


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Bounded, read-only observer for one exact Windows process tree."
    )
    parser.add_argument("--pid", type=int)
    parser.add_argument("--exe", type=Path)
    parser.add_argument("--root", type=Path)
    parser.add_argument("--start-time-ms", type=int)
    parser.add_argument("--duration", type=float)
    parser.add_argument("--deadline-unix-ms", type=int)
    parser.add_argument("--interval", type=float, default=0.5)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--stop-file", type=Path)
    parser.add_argument("--max-bytes", type=int, default=32 * 1024 * 1024)
    parser.add_argument("--max-events", type=int, default=100_000)
    parser.add_argument("--max-event-bytes", type=int, default=64 * 1024)
    parser.add_argument("--max-processes", type=int, default=64)
    parser.add_argument("--max-process-samples-per-tick", type=int, default=8)
    parser.add_argument("--process-sample-budget-ms", type=int, default=250)
    parser.add_argument("--max-threads", type=int, default=512)
    parser.add_argument("--exit-grace", type=float, default=2.0)
    parser.add_argument("--wait-chain-interval", type=float)
    parser.add_argument("--wait-chain-timeout", type=float, default=2.0)
    parser.add_argument("--wait-chain-batch-size", type=int, default=16)
    parser.add_argument(
        "--runtime-root",
        type=Path,
        help=(
            "Yichen data root containing logs/llm-workbench-diagnostics; for a standard "
            "isolated launch pass <LocalRoot>/data."
        ),
    )
    parser.add_argument("--capture-session")
    parser.add_argument(
        "--python-stack-target",
        action="append",
        choices=sorted(PYTHON_STACK_TARGETS),
        default=[],
        help="Approved frozen Python executable basename; may be repeated.",
    )
    parser.add_argument("--python-stack-delay", type=float, default=10.0)
    parser.add_argument("--python-stack-interval", type=float, default=60.0)
    parser.add_argument("--python-stack-timeout", type=float, default=45.0)
    parser.add_argument("--python-stack-max-captures", type=int, default=2)
    parser.add_argument(
        "--retention-max-age-hours",
        type=float,
        help=(
            "At observer startup, remove only allowlisted old receipt files directly "
            "under logs/llm-workbench-diagnostics. Disabled unless supplied."
        ),
    )
    parser.add_argument(
        "--retention-max-total-bytes",
        type=int,
        help=(
            "At observer startup, bound total allowlisted receipt bytes under the "
            "fixed diagnostics root. The current capture session is protected."
        ),
    )
    parser.add_argument("--retention-dry-run", action="store_true")
    parser.add_argument("--wct-helper", help=argparse.SUPPRESS)
    parser.add_argument("--wct-helper-jsonl", help=argparse.SUPPRESS)
    return parser


def main(argv: list[str] | None = None) -> int:
    args = _parser().parse_args(argv)
    if args.wct_helper is not None:
        try:
            thread_ids = [int(item) for item in args.wct_helper.split(",") if item]
        except ValueError:
            return 2
        return _wct_helper(thread_ids)
    if args.wct_helper_jsonl is not None:
        try:
            thread_ids = [
                int(item) for item in args.wct_helper_jsonl.split(",") if item
            ]
        except ValueError:
            return 2
        return _wct_helper(thread_ids, jsonl=True)
    required = {
        "pid": args.pid,
        "exe": args.exe,
        "root": args.root,
        "start_time_ms": args.start_time_ms,
        "duration": args.duration,
        "output": args.output,
        "stop_file": args.stop_file,
    }
    missing = [key for key, value in required.items() if value is None]
    if missing:
        raise SystemExit(f"missing required arguments: {', '.join(missing)}")
    safe_receipt_root = (
        _diagnostics_root_from_data_root(args.runtime_root)
        if args.runtime_root is not None
        else None
    )
    retention_requested = (
        args.retention_max_age_hours is not None
        or args.retention_max_total_bytes is not None
        or args.retention_dry_run
    )
    retention_receipt = None
    if retention_requested:
        if safe_receipt_root is None or args.capture_session is None:
            raise SystemExit(
                "retention requires --runtime-root and --capture-session"
            )
        retention_receipt = prune_diagnostic_receipts(
            safe_receipt_root,
            current_session=args.capture_session,
            max_age_seconds=(
                args.retention_max_age_hours * 3600
                if args.retention_max_age_hours is not None
                else None
            ),
            max_total_bytes=args.retention_max_total_bytes,
            protected_paths=(args.output, args.stop_file),
            delete=not args.retention_dry_run,
        )
    observer = WindowsProcessObserver(
        pid=args.pid,
        executable=args.exe,
        root=args.root,
        started_at_ms=args.start_time_ms,
        duration=args.duration,
        interval=args.interval,
        output=args.output,
        stop_file=args.stop_file,
        max_bytes=args.max_bytes,
        max_events=args.max_events,
        max_event_bytes=args.max_event_bytes,
        max_processes=args.max_processes,
        max_process_samples_per_tick=args.max_process_samples_per_tick,
        process_sample_budget_ms=args.process_sample_budget_ms,
        max_threads=args.max_threads,
        exit_grace=args.exit_grace,
        wait_chain_interval=args.wait_chain_interval,
        wait_chain_timeout=args.wait_chain_timeout,
        wait_chain_batch_size=args.wait_chain_batch_size,
        safe_receipt_root=safe_receipt_root,
        capture_session=args.capture_session,
        deadline_unix_ms=args.deadline_unix_ms,
        python_stack_targets=tuple(args.python_stack_target),
        python_stack_delay=args.python_stack_delay,
        python_stack_interval=args.python_stack_interval,
        python_stack_timeout=args.python_stack_timeout,
        python_stack_max_captures=args.python_stack_max_captures,
        retention_receipt=retention_receipt,
    )
    observer.run()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
