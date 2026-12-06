"""Bounded test-only timing metadata; never a disclosure or execution authority."""
from __future__ import annotations

import json
import re
import threading
import time
from datetime import timezone
from pathlib import Path

from core.beichen_hub.contracts import utc_now
from core.beichen_hub.xingshi_migration.capabilities import MIGRATION_NATIVE_OPERATIONS


_TOOLS = frozenset(f"xingshi_migration_{name.rsplit('.', 1)[-1]}" for name in MIGRATION_NATIVE_OPERATIONS)
_STAGES = frozenset({
    "definition_freeze_begin", "definition_freeze_end", "describe_begin", "describe_end",
    "invocation_freeze_begin", "invocation_freeze_end", "execute_begin", "execute_end", "tool_failed",
})
_CODE = re.compile(r"(?:[a-z0-9_]+(?:\.[a-z0-9_]+)+|[A-Z0-9_]+(?:-[A-Z0-9_]+)+)")


def _failure_code(error: Exception) -> str | None:
    try:
        code = getattr(error, "code", None)
    except Exception:
        return None
    return code if isinstance(code, str) and len(code) <= 128 and _CODE.fullmatch(code) else None


class FixtureMigrationProgress:
    def __init__(self, path: Path) -> None:
        self._path = path
        self._lock = threading.Lock()
        self._started = time.monotonic()
        self._calls = 0
        self._scalar_calls = 0
        self._batch_calls = 0
        self._definition_checks = 0
        self._qualification_ms = 0.0
        self._last_qualification: dict | None = None
        self._records: list[dict] = []

    def observe_disclosure(self, disclosure):
        def observed(*, capability_id, run_id, root_event):
            if capability_id not in MIGRATION_NATIVE_OPERATIONS:
                return disclosure(capability_id=capability_id, run_id=run_id, root_event=root_event)
            started = time.monotonic()
            result, failure = None, None
            try:
                result = disclosure(capability_id=capability_id, run_id=run_id, root_event=root_event)
                return result
            except Exception as error:
                failure = _failure_code(error)
                raise
            finally:
                elapsed_ms = (time.monotonic() - started) * 1000
                with self._lock:
                    self._calls += 1
                    self._scalar_calls += 1
                    self._definition_checks += 1
                    self._qualification_ms += elapsed_ms
                    self._last_qualification = {
                        "capability_id": capability_id, "utc": utc_now().astimezone(timezone.utc).isoformat(),
                        "elapsed_ms": round(elapsed_ms, 3), "allowed": result is True,
                        "failure_code": failure,
                    }
        original_set = getattr(disclosure, "qualified_definitions", None)
        if callable(original_set):
            def observed_set(*, capability_ids, run_id, root_event):
                selected = tuple(dict.fromkeys(name for name in capability_ids if name in MIGRATION_NATIVE_OPERATIONS))
                if not selected:
                    return original_set(capability_ids=capability_ids, run_id=run_id, root_event=root_event)
                started = time.monotonic()
                result, failure = None, None
                try:
                    result = original_set(capability_ids=capability_ids, run_id=run_id, root_event=root_event)
                    return result
                except Exception as error:
                    failure = _failure_code(error)
                    raise
                finally:
                    elapsed_ms = (time.monotonic() - started) * 1000
                    with self._lock:
                        self._calls += 1
                        self._batch_calls += 1
                        self._definition_checks += len(selected)
                        self._qualification_ms += elapsed_ms
                        self._last_qualification = {
                            "capability_ids": selected, "utc": utc_now().astimezone(timezone.utc).isoformat(),
                            "elapsed_ms": round(elapsed_ms, 3), "allowed_count": len(result.intersection(selected)) if isinstance(result, frozenset) else 0,
                            "failure_code": failure,
                        }
            observed.qualified_definitions = observed_set
        return observed

    def qualification_snapshot(self) -> dict:
        with self._lock:
            return {"qualification_calls":self._calls, "scalar_qualification_calls":self._scalar_calls,
                    "batch_qualification_calls":self._batch_calls, "definition_checks":self._definition_checks,
                    "qualification_ms":round(self._qualification_ms, 3)}

    def record(self, tool: str, stage: str, *, cancelled: bool, error: Exception | None = None) -> None:
        if tool not in _TOOLS or stage not in _STAGES or not isinstance(cancelled, bool):
            raise ValueError("fixture progress metadata is not fixed")
        with self._lock:
            self._records.append({
                "tool": tool, "stage": stage, "utc": utc_now().astimezone(timezone.utc).isoformat(), "cancelled": cancelled,
                "elapsed_ms": round((time.monotonic() - self._started) * 1000, 3),
                "qualification_calls": self._calls, "qualification_ms": round(self._qualification_ms, 3),
                "scalar_qualification_calls": self._scalar_calls, "batch_qualification_calls": self._batch_calls,
                "definition_checks": self._definition_checks,
                "last_qualification": self._last_qualification,
                "failure_code": _failure_code(error) if error is not None else None,
            })
            self._records = self._records[-128:]
            try:
                self._path.write_text(json.dumps(self._records, sort_keys=True), encoding="ascii")
            except OSError:
                pass
