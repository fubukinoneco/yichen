from __future__ import annotations

import threading
from dataclasses import dataclass
from typing import Protocol
from uuid import uuid4

from ..contracts import AgentSession, EventId, RunId, utc_now
from ..errors import (
    HUB_AGENT_SESSION_CONFLICT,
    HUB_AGENT_SESSION_NOT_FOUND,
    HubRuntimeError,
)


@dataclass(slots=True)
class AgentSessionLease:
    run_id: RunId
    lease_id: str
    generation: int
    session: AgentSession


class AgentSessionRepository(Protocol):
    def seed_handoff(self, session: AgentSession) -> AgentSession:
        ...

    def acquire(
        self,
        *,
        run_id: RunId,
        root_event_id: EventId,
        generation: int,
    ) -> AgentSessionLease:
        ...

    def save(
        self,
        lease: AgentSessionLease,
        session: AgentSession,
    ) -> AgentSession:
        ...

    def release(self, lease: AgentSessionLease) -> None:
        ...

    def delete(self, lease: AgentSessionLease) -> None:
        ...

    def mark_cleanup_if_unleased(self, run_id: RunId) -> bool:
        ...

    def get(self, run_id: RunId) -> AgentSession:
        ...


@dataclass(slots=True)
class _SessionRecord:
    session: AgentSession
    lease_id: str | None = None
    lease_generation: int | None = None


class InMemoryAgentSessionRepository:
    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._records: dict[RunId, _SessionRecord] = {}

    def seed_handoff(self, session: AgentSession) -> AgentSession:
        if session.handoff_source_run_id is None:
            raise ValueError("a handoff seed requires its source run")
        with self._lock:
            existing = self._records.get(session.run_id)
            if existing is None:
                self._records[session.run_id] = _SessionRecord(session=session)
                return session
            if (
                existing.session.root_event_id == session.root_event_id
                and existing.session.handoff_source_run_id
                == session.handoff_source_run_id
            ):
                return existing.session
            raise HubRuntimeError(
                HUB_AGENT_SESSION_CONFLICT,
                "The target agent session already has a different history.",
            )

    def acquire(
        self,
        *,
        run_id: RunId,
        root_event_id: EventId,
        generation: int,
    ) -> AgentSessionLease:
        lease_id = uuid4().hex
        with self._lock:
            record = self._records.get(run_id)
            if record is None:
                session = AgentSession(
                    run_id=run_id,
                    root_event_id=root_event_id,
                    last_generation=generation,
                )
                record = _SessionRecord(session=session)
                self._records[run_id] = record
            else:
                if record.session.root_event_id != root_event_id:
                    raise HubRuntimeError(
                        HUB_AGENT_SESSION_CONFLICT,
                        "The agent session root event did not match the run.",
                    )
                if record.session.last_generation > generation:
                    raise HubRuntimeError(
                        HUB_AGENT_SESSION_CONFLICT,
                        "A newer runtime generation owns the agent session.",
                    )
                if (
                    record.lease_id is not None
                    and record.lease_generation == generation
                ):
                    raise HubRuntimeError(
                        HUB_AGENT_SESSION_CONFLICT,
                        "The agent session is already leased.",
                        retryable=True,
                    )
                session = record.session.model_copy(
                    update={
                        "revision": record.session.revision + 1,
                        "last_generation": generation,
                        "updated_at": utc_now(),
                    }
                )
                record.session = AgentSession.model_validate(session)
            record.lease_id = lease_id
            record.lease_generation = generation
            return AgentSessionLease(
                run_id=run_id,
                lease_id=lease_id,
                generation=generation,
                session=record.session,
            )

    def save(
        self,
        lease: AgentSessionLease,
        session: AgentSession,
    ) -> AgentSession:
        with self._lock:
            record = self._require_lease(lease)
            if session.run_id != lease.run_id:
                raise HubRuntimeError(
                    HUB_AGENT_SESSION_CONFLICT,
                    "The saved agent session belonged to another run.",
                )
            if session.revision != lease.session.revision:
                raise HubRuntimeError(
                    HUB_AGENT_SESSION_CONFLICT,
                    "The agent session revision no longer matches its lease.",
                )
            saved = session.model_copy(
                update={
                    "revision": session.revision + 1,
                    "last_generation": lease.generation,
                    "updated_at": utc_now(),
                }
            )
            record.session = AgentSession.model_validate(saved)
            lease.session = record.session
            return record.session

    def release(self, lease: AgentSessionLease) -> None:
        with self._lock:
            record = self._records.get(lease.run_id)
            if (
                record is not None
                and record.lease_id == lease.lease_id
                and record.lease_generation == lease.generation
            ):
                record.lease_id = None
                record.lease_generation = None

    def delete(self, lease: AgentSessionLease) -> None:
        with self._lock:
            self._require_lease(lease)
            self._records.pop(lease.run_id, None)

    def mark_cleanup_if_unleased(self, run_id: RunId) -> bool:
        with self._lock:
            record = self._records.get(run_id)
            if record is None:
                return True
            if record.lease_id is not None:
                return False
            if record.session.model_result_recovery_required or record.session.pending_formal_delivery:
                return False
            self._records.pop(run_id, None)
            return True

    def get(self, run_id: RunId) -> AgentSession:
        with self._lock:
            record = self._records.get(run_id)
            if record is None:
                raise HubRuntimeError(
                    HUB_AGENT_SESSION_NOT_FOUND,
                    "The agent session was not found.",
                )
            return record.session

    def _require_lease(
        self,
        lease: AgentSessionLease,
    ) -> _SessionRecord:
        record = self._records.get(lease.run_id)
        if record is None:
            raise HubRuntimeError(
                HUB_AGENT_SESSION_NOT_FOUND,
                "The agent session was not found.",
            )
        if (
            record.lease_id != lease.lease_id
            or record.lease_generation != lease.generation
            or record.session.revision != lease.session.revision
        ):
            raise HubRuntimeError(
                HUB_AGENT_SESSION_CONFLICT,
                "The agent session lease is stale.",
            )
        return record
