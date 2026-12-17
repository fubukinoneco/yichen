from __future__ import annotations

import json
import os
import re
import stat
import time
from pathlib import Path
from typing import Callable

from .contracts import canonical_json_bytes, canonical_sha256


_INSTANCE_REF_PATTERN = re.compile(r"^[a-z0-9][a-z0-9._:-]{7,127}$")
_KERNEL_DIRECTORY = "v2_kernel"
_DISCARD_DIRECTORY = "v2_discarded_runtime"
_INSTANCE_MARKER = "v2_runtime_instance.json"
_PASSIVE_HISTORY_DIRECTORIES = ("business-history", "current-artifacts", "final_ledger")
_TRANSACTION_PATTERN = re.compile(r"^discard-[0-9]+-[0-9a-f]{12}(?:-[0-9]+)?$")
_CLEANUP_MAX_ENTRIES = 512
_CLEANUP_MAX_ELAPSED_MS = 50
_MAX_MANIFEST_BYTES = 4 * 1024


def validate_runtime_instance_ref(value: str) -> str:
    if not isinstance(value, str) or _INSTANCE_REF_PATTERN.fullmatch(value) is None:
        raise ValueError("Workbench runtime instance ref is invalid")
    return value


def _monotonic_seconds() -> float:
    return time.monotonic()


def _atomic_write(path: Path, payload: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f".{path.name}.{os.getpid()}.{time.time_ns()}.tmp")
    try:
        with temporary.open("xb") as handle:
            handle.write(payload)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    finally:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass


def _entry_kind(path: Path) -> str:
    """Classify without following links or Windows reparse points."""

    try:
        details = path.lstat()
    except FileNotFoundError:
        return "missing"
    attributes = getattr(details, "st_file_attributes", 0)
    reparse_attribute = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
    if path.is_symlink() or bool(attributes & reparse_attribute):
        return "redirected"
    if stat.S_ISDIR(details.st_mode):
        return "directory"
    if stat.S_ISREG(details.st_mode):
        return "file"
    return "other"


def _unlink_redirect(path: Path) -> None:
    try:
        path.unlink()
    except IsADirectoryError:
        path.rmdir()
    except PermissionError:
        # Windows directory junctions usually require rmdir rather than unlink.
        path.rmdir()


class _CleanupBudget:
    def __init__(
        self,
        *,
        max_entries: int,
        max_elapsed_ms: int,
        monotonic_clock: Callable[[], float],
    ) -> None:
        if max_entries < 1 or max_elapsed_ms < 1:
            raise ValueError("Workbench discard cleanup budget is invalid")
        self._remaining_entries = max_entries
        self._clock = monotonic_clock
        self._deadline = monotonic_clock() + (max_elapsed_ms / 1_000)

    def claim(self) -> bool:
        if self._remaining_entries < 1 or self._clock() >= self._deadline:
            return False
        self._remaining_entries -= 1
        return True

    def time_available(self) -> bool:
        return self._clock() < self._deadline


def _safe_remove_entry(path: Path, *, budget: _CleanupBudget) -> bool:
    if not budget.claim():
        return False
    kind = _entry_kind(path)
    if kind == "missing":
        return True
    if kind == "redirected":
        _unlink_redirect(path)
        return True
    if kind == "directory":
        for child in path.iterdir():
            if not _safe_remove_entry(child, budget=budget):
                return False
        if not budget.time_available():
            return False
        path.rmdir()
        return True
    path.unlink()
    return True


def _safe_discard_root(root: Path) -> Path:
    preferred = root / _DISCARD_DIRECTORY
    kind = _entry_kind(preferred)
    if kind in {"missing", "directory"}:
        preferred.mkdir(parents=True, exist_ok=True)
        return preferred

    # A stable fallback prevents an attacker-controlled redirect at the preferred
    # name from being followed and lets the next process finish prior cleanup.
    suffix = canonical_sha256(str(root))[:12]
    fallback = root / f"{_DISCARD_DIRECTORY}-safe-{suffix}"
    fallback_kind = _entry_kind(fallback)
    if fallback_kind not in {"missing", "directory"}:
        raise RuntimeError("Workbench managed discard roots are unsafe")
    fallback.mkdir(parents=True, exist_ok=True)
    return fallback


def _transaction_paths(discard_root: Path, transaction_id: str) -> tuple[Path, Path]:
    return (
        discard_root / f"{transaction_id}.json",
        discard_root / f"{transaction_id}.payload",
    )


def _isolate_old_kernel(kernel_root: Path, payload: Path, *, old_kind: str) -> None:
    if old_kind != "directory":
        # Move the redirect itself out of the active path without traversing it.
        os.replace(kernel_root, payload)
        return
    # History stays in place, including across interruption between individual
    # moves. Only the startup lock owner can publish a clean runtime marker.
    payload.mkdir()
    owner_names = {os.path.normcase(name) for name in _PASSIVE_HISTORY_DIRECTORIES}
    for child in tuple(kernel_root.iterdir()):
        if os.path.normcase(child.name) in owner_names and _entry_kind(child) == "directory":
            continue
        os.replace(child, payload / child.name)


def _next_transaction(discard_root: Path, *, now_unix_ms: int, instance_ref: str) -> str:
    stem = f"discard-{now_unix_ms}-{canonical_sha256(instance_ref)[:12]}"
    ordinal = 0
    while True:
        transaction_id = stem if ordinal == 0 else f"{stem}-{ordinal}"
        manifest, payload = _transaction_paths(discard_root, transaction_id)
        if _entry_kind(manifest) == "missing" and _entry_kind(payload) == "missing":
            return transaction_id
        ordinal += 1


def _read_transaction_manifest(path: Path, *, discard_root: Path) -> dict[str, object] | None:
    if path.parent != discard_root or _entry_kind(path) != "file":
        return None
    match = re.fullmatch(r"(.+)\.json", path.name)
    if match is None or _TRANSACTION_PATTERN.fullmatch(match.group(1)) is None:
        return None
    try:
        with path.open("rb") as handle:
            raw = handle.read(_MAX_MANIFEST_BYTES + 1)
        if len(raw) > _MAX_MANIFEST_BYTES:
            return None
        payload = json.loads(raw)
    except (OSError, ValueError):
        return None
    if not isinstance(payload, dict):
        return None
    transaction_id = match.group(1)
    if (
        payload.get("schema_version") != "workbench-runtime-discard.v1"
        or payload.get("transaction_id") != transaction_id
        or payload.get("payload_name") != f"{transaction_id}.payload"
        or type(payload.get("created_at_unix_ms")) is not int
        or payload["created_at_unix_ms"] < 0
    ):
        return None
    return payload


def _cleanup_managed_transactions(
    discard_root: Path,
    *,
    max_entries: int,
    max_elapsed_ms: int,
    monotonic_clock: Callable[[], float],
) -> tuple[bool, str | None, int]:
    """Clean owned discard entries without deleting ambiguous old history."""

    budget = _CleanupBudget(
        max_entries=max_entries,
        max_elapsed_ms=max_elapsed_ms,
        monotonic_clock=monotonic_clock,
    )
    cleanup_complete = True
    error_kind: str | None = None
    retained = 0
    entries = iter(discard_root.iterdir())
    while True:
        try:
            manifest = next(entries)
        except StopIteration:
            break
        except OSError as error:
            cleanup_complete = False
            error_kind = type(error).__name__
            retained = max(retained, 1)
            break
        if not budget.claim():
            cleanup_complete = False
            error_kind = "CleanupBudgetExceeded"
            retained = max(retained, 1)
            break
        if not manifest.name.startswith("discard-") or not manifest.name.endswith(
            ".json"
        ):
            continue
        record = _read_transaction_manifest(manifest, discard_root=discard_root)
        if record is None:
            continue
        transaction_id = str(record["transaction_id"])
        expected_manifest, payload = _transaction_paths(discard_root, transaction_id)
        if expected_manifest != manifest:
            continue
        try:
            if _entry_kind(payload) == "directory" and any(
                _entry_kind(payload / name) == "directory" for name in _PASSIVE_HISTORY_DIRECTORIES
            ):
                # Older code moved the whole kernel. A leftover of that move can
                # hold the only copy of history, or conflict with a newer one.
                # Leave it isolated rather than deleting or merging either copy.
                cleanup_complete = False
                error_kind = error_kind or "RetainedHistoryReviewRequired"
                retained += 1
                continue
            if not _safe_remove_entry(payload, budget=budget):
                cleanup_complete = False
                error_kind = "CleanupBudgetExceeded"
                retained += 1
                break
            if not budget.claim():
                cleanup_complete = False
                error_kind = "CleanupBudgetExceeded"
                retained += 1
                break
            manifest.unlink()
        except OSError as error:
            cleanup_complete = False
            error_kind = type(error).__name__
            retained += 1
    return cleanup_complete, error_kind, retained


def _write_instance_marker(
    marker_path: Path,
    *,
    instance_ref: str,
    started_at_unix_ms: int,
    cleanup_complete: bool,
    cleanup_error_kind: str | None,
    observed_cleanup_gap_count: int,
) -> None:
    _atomic_write(
        marker_path,
        canonical_json_bytes(
            {
                "schema_version": "workbench-runtime-instance.v2",
                "runtime_instance_ref": instance_ref,
                "started_at_unix_ms": started_at_unix_ms,
                "discard_cleanup_complete": cleanup_complete,
                "discard_cleanup_error_kind": cleanup_error_kind,
                "observed_discard_cleanup_gap_count": observed_cleanup_gap_count,
            }
        ),
    )


def _marker_matches(path: Path, instance_ref: str) -> bool:
    if _entry_kind(path) != "file":
        return False
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return False
    return bool(
        isinstance(payload, dict)
        and payload.get("schema_version") == "workbench-runtime-instance.v2"
        and payload.get("runtime_instance_ref") == instance_ref
    )


def begin_clean_runtime_instance(
    data_root: Path | str,
    *,
    runtime_instance_ref: str,
    now_unix_ms: int | None = None,
    _fault_injector: Callable[[str], None] | None = None,
    _cleanup_entry_budget: int | None = None,
    _cleanup_deadline_ms: int | None = None,
    _monotonic_clock: Callable[[], float] | None = None,
) -> tuple[()]:
    """Start an empty executor, preserving only the existing passive owner leaves.

    Configuration stored outside ``v2_kernel`` is deliberately untouched. Old
    executable task stores are never interpreted or resumed. The history and
    artifact owners keep their normal readback, scope and retention rules.
    """

    instance_ref = validate_runtime_instance_ref(runtime_instance_ref)
    started_at = time.time_ns() // 1_000_000 if now_unix_ms is None else now_unix_ms
    if type(started_at) is not int or started_at < 0:
        raise ValueError("Workbench runtime start time is invalid")
    root = Path(data_root).resolve()
    root.mkdir(parents=True, exist_ok=True)
    marker_path = root / _INSTANCE_MARKER
    kernel_root = root / _KERNEL_DIRECTORY
    discard_root = _safe_discard_root(root)
    fault = _fault_injector or (lambda _stage: None)
    cleanup_entry_budget = (
        _CLEANUP_MAX_ENTRIES
        if _cleanup_entry_budget is None
        else _cleanup_entry_budget
    )
    cleanup_deadline_ms = (
        _CLEANUP_MAX_ELAPSED_MS
        if _cleanup_deadline_ms is None
        else _cleanup_deadline_ms
    )
    monotonic_clock = (
        _monotonic_seconds if _monotonic_clock is None else _monotonic_clock
    )

    cleanup_complete, cleanup_error_kind, retained_count = (
        _cleanup_managed_transactions(
            discard_root,
            max_entries=cleanup_entry_budget,
            max_elapsed_ms=cleanup_deadline_ms,
            monotonic_clock=monotonic_clock,
        )
    )

    if _marker_matches(marker_path, instance_ref) and _entry_kind(kernel_root) == "directory":
        _write_instance_marker(
            marker_path,
            instance_ref=instance_ref,
            started_at_unix_ms=started_at,
            cleanup_complete=cleanup_complete,
            cleanup_error_kind=cleanup_error_kind,
            observed_cleanup_gap_count=retained_count,
        )
        return ()

    old_kind = _entry_kind(kernel_root)
    created_transaction = old_kind != "missing"
    if old_kind != "missing":
        transaction_id = _next_transaction(
            discard_root,
            now_unix_ms=started_at,
            instance_ref=instance_ref,
        )
        manifest_path, payload_path = _transaction_paths(discard_root, transaction_id)
        _atomic_write(
            manifest_path,
            canonical_json_bytes(
                {
                    "schema_version": "workbench-runtime-discard.v1",
                    "transaction_id": transaction_id,
                    "payload_name": payload_path.name,
                    "created_at_unix_ms": started_at,
                }
            ),
        )
        fault("discard_manifest_committed")
        _isolate_old_kernel(kernel_root, payload_path, old_kind=old_kind)
        fault("old_kernel_isolated")

    kernel_root.mkdir(parents=True, exist_ok=True)
    fault("clean_kernel_created")
    _write_instance_marker(
        marker_path,
        instance_ref=instance_ref,
        started_at_unix_ms=started_at,
        cleanup_complete=cleanup_complete and not created_transaction,
        cleanup_error_kind=cleanup_error_kind,
        observed_cleanup_gap_count=retained_count + int(created_transaction),
    )
    fault("instance_marker_committed")

    final_cleanup_complete, final_cleanup_error, final_retained = (
        _cleanup_managed_transactions(
            discard_root,
            max_entries=cleanup_entry_budget,
            max_elapsed_ms=cleanup_deadline_ms,
            monotonic_clock=monotonic_clock,
        )
    )
    _write_instance_marker(
        marker_path,
        instance_ref=instance_ref,
        started_at_unix_ms=started_at,
        cleanup_complete=final_cleanup_complete,
        cleanup_error_kind=final_cleanup_error,
        observed_cleanup_gap_count=final_retained,
    )
    return ()


__all__ = ["begin_clean_runtime_instance", "validate_runtime_instance_ref"]
