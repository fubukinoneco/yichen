from __future__ import annotations

import json
import re
import threading
import time
from dataclasses import dataclass
from types import MappingProxyType
from typing import Callable, Literal, Mapping


_LOWER_HEX_64 = re.compile(r"^[0-9a-f]{64}$")
_NAMESPACE = re.compile(r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$")
_COMPONENT = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$")
_DETAIL_KEY = re.compile(r"^[a-z][a-z0-9_]{0,63}$")

EffectsGateState = Literal["closed", "open", "cancelled"]
ProgressDetailValue = str | int | bool | None


class BootstrapEffectsGateError(RuntimeError):
    pass


@dataclass(frozen=True, slots=True)
class BootstrapEffectsSnapshot:
    state: EffectsGateState
    worker_generation: int
    receipt_sha256: str | None
    shared_services_ready: bool = False


class BootstrapEffectsGate:
    def __init__(self, worker_generation: int) -> None:
        if (
            not isinstance(worker_generation, int)
            or isinstance(worker_generation, bool)
            or not (0 < worker_generation < 2**64)
        ):
            raise ValueError("worker_generation must be a positive u64")
        self._worker_generation = worker_generation
        self._condition = threading.Condition()
        self._state: EffectsGateState = "closed"
        self._receipt_sha256: str | None = None
        self._shared_services_ready = False

    def require_closed(self) -> None:
        with self._condition:
            if self._state != "closed":
                raise BootstrapEffectsGateError("beichen.effects_gate_not_closed")

    def require_open(self) -> None:
        with self._condition:
            if self._state != "open":
                raise BootstrapEffectsGateError("beichen.effects_gate_closed")

    def grant(self, receipt_sha256: str) -> None:
        if not isinstance(receipt_sha256, str) or _LOWER_HEX_64.fullmatch(
            receipt_sha256
        ) is None:
            raise BootstrapEffectsGateError("beichen.effects_grant_invalid")
        with self._condition:
            if self._state == "cancelled":
                raise BootstrapEffectsGateError("beichen.effects_gate_cancelled")
            if self._state == "open":
                if self._receipt_sha256 == receipt_sha256:
                    return
                raise BootstrapEffectsGateError("beichen.effects_grant_conflict")
            self._receipt_sha256 = receipt_sha256
            self._state = "open"
            self._condition.notify_all()

    def publish_shared_services_ready(self) -> None:
        # Only the normal runtime publishes this after shared services start.
        with self._condition:
            if self._state != "open":
                raise BootstrapEffectsGateError("beichen.effects_gate_closed")
            self._shared_services_ready = True

    def cancel(self) -> None:
        with self._condition:
            if self._state == "cancelled":
                return
            self._state = "cancelled"
            self._shared_services_ready = False
            self._condition.notify_all()

    def wait_until_open_or_cancelled(
        self,
        timeout: float | None = None,
    ) -> Literal["open", "cancelled"] | None:
        if timeout is not None and timeout < 0:
            raise ValueError("timeout must be non-negative")
        with self._condition:
            if self._state == "closed":
                self._condition.wait_for(
                    lambda: self._state != "closed",
                    timeout=timeout,
                )
            return self._state if self._state != "closed" else None

    def snapshot(self) -> BootstrapEffectsSnapshot:
        with self._condition:
            return BootstrapEffectsSnapshot(
                state=self._state,
                worker_generation=self._worker_generation,
                receipt_sha256=self._receipt_sha256,
                shared_services_ready=self._shared_services_ready,
            )


@dataclass(frozen=True, slots=True)
class BootstrapProgressSnapshot:
    stage: str
    component: str | None
    detail: Mapping[str, ProgressDetailValue]
    sequence: int
    last_causal_progress_at_unix_ms: int
    last_causal_progress_monotonic: float


class BootstrapProgressSink:
    def __init__(
        self,
        *,
        initial_stage: str = "bootstrap.construct",
        monotonic: Callable[[], float] = time.monotonic,
        wall_time: Callable[[], float] = time.time,
    ) -> None:
        self._validate_update(initial_stage, None, None)
        self._monotonic = monotonic
        self._wall_time = wall_time
        self._lock = threading.Lock()
        now_monotonic = monotonic()
        now_wall = int(wall_time() * 1000)
        self._snapshot = BootstrapProgressSnapshot(
            stage=initial_stage,
            component=None,
            detail=MappingProxyType({}),
            sequence=0,
            last_causal_progress_at_unix_ms=now_wall,
            last_causal_progress_monotonic=now_monotonic,
        )

    def advance(
        self,
        stage: str,
        component: str | None = None,
        detail: Mapping[str, ProgressDetailValue] | None = None,
    ) -> BootstrapProgressSnapshot:
        sanitized_detail = self._validate_update(stage, component, detail)
        with self._lock:
            self._snapshot = BootstrapProgressSnapshot(
                stage=stage,
                component=component,
                detail=MappingProxyType(sanitized_detail),
                sequence=self._snapshot.sequence + 1,
                last_causal_progress_at_unix_ms=int(self._wall_time() * 1000),
                last_causal_progress_monotonic=self._monotonic(),
            )
            return self._snapshot

    def snapshot(self) -> BootstrapProgressSnapshot:
        with self._lock:
            return self._snapshot

    def seconds_since_last_progress(self) -> float:
        with self._lock:
            return max(
                0.0,
                self._monotonic()
                - self._snapshot.last_causal_progress_monotonic,
            )

    @staticmethod
    def _validate_update(
        stage: str,
        component: str | None,
        detail: Mapping[str, ProgressDetailValue] | None,
    ) -> dict[str, ProgressDetailValue]:
        if not isinstance(stage, str) or _NAMESPACE.fullmatch(stage) is None:
            raise ValueError("stage must be a stable namespace")
        if component is not None and (
            not isinstance(component, str) or _COMPONENT.fullmatch(component) is None
        ):
            raise ValueError("component is invalid")
        if detail is None:
            return {}
        if not isinstance(detail, Mapping) or len(detail) > 16:
            raise ValueError("progress detail is invalid")
        sanitized: dict[str, ProgressDetailValue] = {}
        for key, value in detail.items():
            if not isinstance(key, str) or _DETAIL_KEY.fullmatch(key) is None:
                raise ValueError("progress detail key is invalid")
            if isinstance(value, str):
                if len(value) > 256:
                    raise ValueError("progress detail value is too long")
            elif value is not None and not isinstance(value, (int, bool)):
                raise ValueError("progress detail value is invalid")
            sanitized[key] = value
        encoded = json.dumps(sanitized, ensure_ascii=True, separators=(",", ":"))
        if len(encoded.encode("utf-8")) > 2048:
            raise ValueError("progress detail is too large")
        return sanitized
