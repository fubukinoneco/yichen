"""Single-slot, owner-bound lifecycle for programmatic Computer Use."""

from __future__ import annotations

import asyncio
import re
import threading
import time
import uuid
from collections.abc import Callable
from dataclasses import dataclass, field
from typing import Any, Protocol

from ...contracts import canonical_json_hash
from .backend import JobFailure, JobFence
from .contract import Grant, JobPlan, LoopbackTarget


MAX_LEASE_SECONDS = 600
MAX_RECEIPTS = 16
MAX_ADMISSIONS = 128
MAX_QUARANTINED_ROUTES = 128
_PENDING = frozenset({"accepted", "running", "cancelling"})
_STOP_STATES = {"cancelled": "cancelled", "deadline_exceeded": "timed_out", "authorization_revoked": "revoked"}


class HeadlessBackend(Protocol):
    async def run(self, target: LoopbackTarget, plan: JobPlan, fence: JobFence) -> None: ...


@dataclass(slots=True)
class _Job:
    job_id: str
    grant: Grant
    deadline: float
    is_current: Callable[[], bool]
    cancel: threading.Event = field(default_factory=threading.Event)
    lock: Any = field(default_factory=threading.Lock)
    state: str = "accepted"
    reason: str | None = None
    cleanup: str = "pending"
    write_dispatched: bool = False
    readback: str | None = None
    observations: list[dict[str, Any]] = field(default_factory=list)

    def stopped(self) -> str | None:
        if self.cancel.is_set():
            return "cancelled"
        now = time.monotonic()
        if now >= self.grant.expires_at or not _current(self.is_current):
            return "authorization_revoked"
        if now >= self.deadline:
            return "deadline_exceeded"
        return None

    def check(self) -> None:
        if (reason := self.stopped()) is not None:
            raise JobFailure(reason)

    def begin_submit(self) -> None:
        self.check()
        with self.lock:
            # Serialize the dispatch commitment with an explicit cancellation.
            if self.cancel.is_set():
                raise JobFailure("cancelled")
            if self.write_dispatched:
                raise JobFailure("submit_already_dispatched")
            self.write_dispatched = True

    def observe(self, step: int, text: str, truncated: bool) -> None:
        self.check()
        with self.lock:
            self.observations.append({"step": step, "text": text, "truncated": truncated})

    def verified(self, text: str) -> None:
        self.check()
        with self.lock:
            if not self.write_dispatched:
                raise JobFailure("submit_not_dispatched")
            self.readback = text

    def receipt(self) -> dict[str, Any]:
        with self.lock:
            return {
                "job_id": self.job_id,
                "state": self.state,
                "reason": self.reason,
                "cleanup": self.cleanup,
                "effect": (
                    "verified" if self.readback is not None else
                    "unknown" if self.write_dispatched else "not_dispatched"
                ),
                "observations": [dict(item) for item in self.observations] if self.state not in _PENDING else [],
                "readback": self.readback if self.state not in _PENDING else None,
            }


def _current(check: Callable[[], bool]) -> bool:
    try:
        return check() is True
    except Exception:
        return False


def _rejected(reason: str) -> dict[str, Any]:
    return {"state": "rejected", "reason": reason}


def _write_route(target: LoopbackTarget) -> tuple[int, str | None]:
    return target.port, target.submit_path


@dataclass(frozen=True, slots=True)
class _Admission:
    grant: Grant
    plan_hash: str
    job_id: str


class ComputerUseProgrammaticService:
    def __init__(self, backend: HeadlessBackend) -> None:
        self._backend = backend
        self._lock = threading.Lock()
        self._jobs: dict[str, _Job] = {}
        self._admissions: dict[str, _Admission] = {}
        self._quarantined: set[tuple[int, str | None]] = set()
        self._active: tuple[_Job, threading.Thread] | None = None
        self._accepting = True
        self._cleanup_unconfirmed = False

    def start(
        self, grant: Grant, plan: JobPlan, *, operation_id: str, is_current: Callable[[], bool],
    ) -> dict[str, Any]:
        now = time.monotonic()
        if not now < grant.expires_at <= now + MAX_LEASE_SECONDS or not _current(is_current):
            return _rejected("authorization_required")
        if re.fullmatch(r"exec_[0-9a-f]{32}", operation_id) is None:
            return _rejected("execution_binding_required")
        if (reason := grant.target.policy_error(plan)) is not None:
            return _rejected(reason)
        plan_hash = canonical_json_hash(plan.model_dump(mode="json"))
        with self._lock:
            if not self._accepting:
                return _rejected("runtime_unavailable")
            for key, admission in tuple(self._admissions.items()):
                if admission.grant.expires_at <= now:
                    self._admissions.pop(key)
            existing = self._admissions.get(operation_id)
            if existing is not None:
                if existing.grant != grant or existing.plan_hash != plan_hash:
                    return _rejected("execution_conflict")
                job = self._jobs.get(existing.job_id)
                return job.receipt() if job is not None else _rejected("job_unavailable")
            if self._active is not None:
                return _rejected("runtime_busy")
            if len(self._admissions) >= MAX_ADMISSIONS:
                return _rejected("admission_capacity")
            if plan.verify is not None and (
                _write_route(grant.target) in self._quarantined or len(self._quarantined) >= MAX_QUARANTINED_ROUTES
            ):
                return _rejected("unreconciled_effect")
            job = _Job(uuid.uuid4().hex, grant, now + plan.timeout_seconds, is_current)
            thread = threading.Thread(target=self._run, args=(job, plan), name="beichen-programmatic-cu", daemon=True)
            try:
                thread.start()
            except RuntimeError:
                return _rejected("runtime_unavailable")
            self._active = (job, thread)
            self._jobs[job.job_id] = job
            self._admissions[operation_id] = _Admission(grant, plan_hash, job.job_id)
            if len(self._jobs) > MAX_RECEIPTS:
                self._jobs.pop(next(iter(self._jobs)))
        return {"job_id": job.job_id, "state": "accepted", "effect": "not_dispatched"}

    def _find(self, grant: Grant, job_id: str, is_current: Callable[[], bool]) -> _Job | None:
        if time.monotonic() >= grant.expires_at or not _current(is_current):
            return None
        with self._lock:
            job = self._jobs.get(job_id)
            return job if job is not None and job.grant == grant else None

    def status(self, grant: Grant, job_id: str, *, is_current: Callable[[], bool]) -> dict[str, Any]:
        job = self._find(grant, job_id, is_current)
        return job.receipt() if job is not None else _rejected("job_unavailable")

    def cancel(self, grant: Grant, job_id: str, *, is_current: Callable[[], bool]) -> dict[str, Any]:
        job = self._find(grant, job_id, is_current)
        if job is None:
            return _rejected("job_unavailable")
        self._cancel(job)
        return job.receipt()

    @staticmethod
    def _cancel(job: _Job) -> None:
        with job.lock:
            if job.state in _PENDING:
                job.cancel.set()
                job.state = "cancelling"

    def close(self) -> bool:
        """Stops admissions, requests cancellation, and waits only for this job."""
        with self._lock:
            self._accepting = False
            active = self._active
            cleanup_unconfirmed = self._cleanup_unconfirmed
        if active is None:
            return not cleanup_unconfirmed
        job, thread = active
        self._cancel(job)
        thread.join(timeout=5)
        return not thread.is_alive() and job.cleanup != "unconfirmed"

    @staticmethod
    async def _watch(job: _Job) -> str:
        while (reason := job.stopped()) is None:
            await asyncio.sleep(0.1)
        return reason

    async def _run_async(self, job: _Job, plan: JobPlan) -> str | None:
        job.check()
        action = asyncio.create_task(self._backend.run(job.grant.target, plan, job))
        watcher = asyncio.create_task(self._watch(job))
        try:
            await asyncio.wait({action, watcher}, return_when=asyncio.FIRST_COMPLETED)
            if watcher.done() and not action.done():
                action.cancel()
                try:
                    await action
                except asyncio.CancelledError:
                    pass
                return watcher.result()
            await action
            return watcher.result() if watcher.done() else job.stopped()
        finally:
            watcher.cancel()
            await asyncio.gather(watcher, return_exceptions=True)

    def _run(self, job: _Job, plan: JobPlan) -> None:
        with job.lock:
            if job.state == "accepted":
                job.state = "running"
        try:
            reason = asyncio.run(self._run_async(job, plan))
        except JobFailure as exc:
            reason = str(exc)
        except Exception:
            reason = "backend_failed"
        with self._lock, job.lock:
            job.reason = reason
            job.state = "completed" if reason is None else _STOP_STATES.get(reason, "failed")
            job.cleanup = "unconfirmed" if reason == "browser_cleanup_unconfirmed" else "closed"
            if job.write_dispatched and job.readback is None:
                self._quarantined.add(_write_route(job.grant.target))
            if job.cleanup == "unconfirmed":
                self._accepting = False
                self._cleanup_unconfirmed = True
            job.is_current = lambda: False
            self._active = None
