from __future__ import annotations

import json
from collections import OrderedDict
from collections.abc import Callable, Mapping
from pathlib import Path
import sys
import threading
import time
from typing import get_args

from pydantic import BaseModel

from .contracts import WorkbenchV2Contract, canonical_json_bytes
from .request_failure_diagnostics import (
    _exception_chain,
    safe_exception_diagnostic,
)
from .standard_port_contracts import (
    WorkerFailureIssueType,
    WorkerFailureLocationField,
)


WORKER_FAILURE_DIAGNOSTIC_CAPACITY = 8
WORKER_FAILURE_DIAGNOSTIC_TTL_MS = 10 * 60 * 1_000
WORKER_FAILURE_PRIMARY_STAGE = "driver.worker.primary"
WORKER_FAILURE_CLOSURE_STAGE = "driver.worker.closure"

_FIRST_PARTY_MODULE_PREFIX = "core.yichen_llm_workbench.v2"
_FIRST_PARTY_SOURCE_ROOT = Path(__file__).resolve().parent
_WORKER_FAILURE_STAGES = frozenset(
    {WORKER_FAILURE_PRIMARY_STAGE, WORKER_FAILURE_CLOSURE_STAGE}
)
_WORKER_EXCEPTION_TYPES = frozenset(
    {
        "AssertionError",
        "OSError",
        "RuntimeError",
        "TimeoutError",
        "TypeError",
        "UnknownError",
        "ValidationError",
        "ValueError",
    }
)
_WORKER_EXCEPTION_ALIASES = (
    (AssertionError, "AssertionError"),
    (TimeoutError, "TimeoutError"),
    (OSError, "OSError"),
    (RuntimeError, "RuntimeError"),
    (TypeError, "TypeError"),
    (ValueError, "ValueError"),
)
_WORKER_VALIDATION_FIELDS = frozenset(get_args(WorkerFailureLocationField)) - {
    "field"
}
_WORKER_VALIDATION_TYPES = frozenset(get_args(WorkerFailureIssueType)) - {
    "validation_error"
}
_FENCE_BOOL_FIELDS = (
    "head_mismatch",
    "generation_mismatch",
    "identity_mismatch",
    "deadline_expired",
    "deadline_mismatch",
    "session_state_invalid",
)
_FENCE_INT_FIELDS = (
    "expected_sequence",
    "current_sequence",
    "expected_generation",
    "current_generation",
    "observed_at_unix_ms",
    "deadline_unix_ms",
    "expected_deadline_unix_ms",
)


def _unix_ms() -> int:
    return time.time_ns() // 1_000_000


def _monotonic_ms() -> int:
    return time.monotonic_ns() // 1_000_000


def _loaded_first_party_validation_models() -> dict[str, type[BaseModel]]:
    """Return non-ambiguous loaded contract types, never arbitrary model titles."""

    try:
        pending = list(WorkbenchV2Contract.__subclasses__())
        seen: set[type[BaseModel]] = set()
        matches: dict[str, type[BaseModel]] = {}
        ambiguous: set[str] = set()
        while pending and len(seen) < 4096:
            candidate = pending.pop()
            if candidate in seen:
                continue
            seen.add(candidate)
            pending.extend(candidate.__subclasses__())
            owner = getattr(candidate, "__module__", None)
            name = getattr(candidate, "__name__", None)
            if not (
                isinstance(owner, str)
                and (
                    owner == _FIRST_PARTY_MODULE_PREFIX
                    or owner.startswith(_FIRST_PARTY_MODULE_PREFIX + ".")
                )
                and isinstance(name, str)
                and 1 <= len(name) <= 128
                and name.isascii()
                and name.replace("_", "a").isalnum()
            ):
                continue
            existing = matches.get(name)
            if existing is not None and existing is not candidate:
                ambiguous.add(name)
                continue
            matches[name] = candidate
        for name in ambiguous:
            matches.pop(name, None)
        return matches
    except Exception:
        return {}


def _safe_fence_rejection(error: BaseException) -> dict[str, object] | None:
    for cause in _exception_chain(error):
        try:
            raw = getattr(cause, "_fence_rejection", None)
        except Exception:
            continue
        if type(raw) is not dict:
            continue
        projected: dict[str, object] = {}
        for field in _FENCE_BOOL_FIELDS:
            value = raw.get(field)
            if type(value) is bool or (value is None and field in raw):
                projected[field] = value
        for field in _FENCE_INT_FIELDS:
            value = raw.get(field)
            if (
                (type(value) is int and 0 <= value <= 9_007_199_254_740_991)
                or (value is None and field in raw)
            ):
                projected[field] = value
        if projected:
            return projected
    return None


def _safe_os_coordinates(error: BaseException) -> tuple[int | None, int | None]:
    for cause in _exception_chain(error):
        if not isinstance(cause, OSError):
            continue
        values: list[int | None] = []
        for field in ("errno", "winerror"):
            try:
                value = getattr(cause, field, None)
            except Exception:
                value = None
            values.append(
                value if type(value) is int and -2_147_483_648 <= value <= 2_147_483_647
                else None
            )
        return values[0], values[1]
    return None, None


class RuntimeWorkerFailureDiagnostics:
    """Bounded, process-local coordinates for terminal worker failures."""

    def __init__(
        self,
        *,
        wall_clock: Callable[[], int] = _unix_ms,
        monotonic_clock: Callable[[], int] = _monotonic_ms,
        serializer: Callable[[object], bytes] = canonical_json_bytes,
    ) -> None:
        self._wall_clock = wall_clock
        self._monotonic_clock = monotonic_clock
        self._serializer = serializer
        self._entries: OrderedDict[
            tuple[str, str], tuple[int, dict[str, object]]
        ] = OrderedDict()
        self._lock = threading.Lock()

    def record(
        self,
        *,
        execution_id: str,
        stage: str,
        error: BaseException,
    ) -> None:
        try:
            if (
                not isinstance(execution_id, str)
                or not 1 <= len(execution_id) <= 512
                or stage not in _WORKER_FAILURE_STAGES
                or not isinstance(error, BaseException)
            ):
                return
            occurred_at = self._wall_clock()
            observed_at = self._monotonic_clock()
            if (
                type(occurred_at) is not int
                or not 0 <= occurred_at <= 9_007_199_254_740_991
                or type(observed_at) is not int
                or observed_at < 0
            ):
                return
            diagnostic = safe_exception_diagnostic(
                error,
                validation_models=_loaded_first_party_validation_models(),
                allowed_exception_types=_WORKER_EXCEPTION_TYPES,
                exception_type_aliases=_WORKER_EXCEPTION_ALIASES,
                first_party_module_prefix=_FIRST_PARTY_MODULE_PREFIX,
                first_party_source_root=_FIRST_PARTY_SOURCE_ROOT,
                allow_packaged_source_suffix=bool(getattr(sys, "frozen", False)),
                allowed_location_fields=_WORKER_VALIDATION_FIELDS,
                allowed_issue_types=_WORKER_VALIDATION_TYPES,
                max_location_index=4096,
                max_location_parts=12,
            )
            errno, winerror = _safe_os_coordinates(error)
            entry: dict[str, object] = {
                "stage": stage,
                "occurred_at_unix_ms": occurred_at,
                **diagnostic,
                "fence_rejection": _safe_fence_rejection(error),
                "errno": errno,
                "winerror": winerror,
            }
            encoded = self._serializer(entry)
            if not isinstance(encoded, bytes):
                return
            normalized = json.loads(encoded)
            if not isinstance(normalized, dict):
                return
            key = (execution_id, stage)
            with self._lock:
                self._prune_locked(observed_at)
                if key in self._entries:
                    return
                while len(self._entries) >= WORKER_FAILURE_DIAGNOSTIC_CAPACITY:
                    self._entries.popitem(last=False)
                self._entries[key] = (
                    observed_at + WORKER_FAILURE_DIAGNOSTIC_TTL_MS,
                    normalized,
                )
        except Exception:
            return

    def recent_for_execution(
        self,
        execution_id: str,
    ) -> tuple[Mapping[str, object], ...] | None:
        try:
            if not isinstance(execution_id, str) or not 1 <= len(execution_id) <= 512:
                return None
            now = self._monotonic_clock()
            if type(now) is not int or now < 0:
                return None
            with self._lock:
                self._prune_locked(now)
                selected = tuple(
                    entry
                    for (retained_execution_id, _stage), (_deadline, entry)
                    in self._entries.items()
                    if retained_execution_id == execution_id
                )
            copies: list[Mapping[str, object]] = []
            for entry in selected:
                encoded = self._serializer(entry)
                if not isinstance(encoded, bytes):
                    return None
                copied = json.loads(encoded)
                if not isinstance(copied, dict):
                    return None
                copies.append(copied)
            return tuple(copies)
        except Exception:
            return None

    def _prune_locked(self, now: int) -> None:
        for key, (expires_at, _entry) in tuple(self._entries.items()):
            if now >= expires_at:
                self._entries.pop(key, None)


__all__ = [
    "RuntimeWorkerFailureDiagnostics",
    "WORKER_FAILURE_CLOSURE_STAGE",
    "WORKER_FAILURE_DIAGNOSTIC_CAPACITY",
    "WORKER_FAILURE_DIAGNOSTIC_TTL_MS",
    "WORKER_FAILURE_PRIMARY_STAGE",
]
