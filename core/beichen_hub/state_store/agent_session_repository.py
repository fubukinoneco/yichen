from __future__ import annotations

import hashlib
import zlib

from uuid import uuid4

from ..agent.session_repository import AgentSessionLease
from ..contracts import AgentSession, EventId, RunId, utc_now
from ..errors import (
    HUB_AGENT_SESSION_CONFLICT,
    HUB_AGENT_SESSION_NOT_FOUND,
    HubRuntimeError,
)
from ..xingshi_graph.codec import PayloadCodec
from ..xingshi_graph.sqlite_database import SQLiteDatabase


class SQLiteAgentSessionRepository:
    def __init__(
        self,
        database: SQLiteDatabase,
        codec: PayloadCodec,
    ) -> None:
        self._database = database
        self._codec = codec

    def seed_handoff(self, session: AgentSession) -> AgentSession:
        if session.handoff_source_run_id is None:
            raise ValueError("a handoff seed requires its source run")
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM agent_sessions WHERE run_id = ?",
                (session.run_id,),
            ).fetchone()
            if row is None:
                self._insert(connection, session, None, None)
                return session
            existing = self._decode(row)
            if (
                existing.root_event_id == session.root_event_id
                and existing.handoff_source_run_id == session.handoff_source_run_id
            ):
                return existing
            raise HubRuntimeError(
                HUB_AGENT_SESSION_CONFLICT,
                "The target agent session already has a different history.",
            )

    def clear_stale_leases(self) -> None:
        with self._database.transaction() as connection:
            connection.execute(
                """
                UPDATE agent_sessions
                SET lease_id = NULL, lease_generation = NULL
                WHERE lease_id IS NOT NULL
                """
            )

    def acquire(
        self,
        *,
        run_id: RunId,
        root_event_id: EventId,
        generation: int,
    ) -> AgentSessionLease:
        lease_id = uuid4().hex
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM agent_sessions WHERE run_id = ?",
                (run_id,),
            ).fetchone()
            if row is None:
                session = AgentSession(
                    run_id=run_id,
                    root_event_id=root_event_id,
                    last_generation=generation,
                )
                self._insert(
                    connection,
                    session,
                    lease_id,
                    generation,
                )
            else:
                session = self._decode(row)
                if session.root_event_id != root_event_id:
                    raise HubRuntimeError(
                        HUB_AGENT_SESSION_CONFLICT,
                        "The agent session root event did not match the run.",
                    )
                if session.last_generation > generation:
                    raise HubRuntimeError(
                        HUB_AGENT_SESSION_CONFLICT,
                        "A newer runtime generation owns the agent session.",
                    )
                if row["lease_id"] is not None:
                    raise HubRuntimeError(
                        HUB_AGENT_SESSION_CONFLICT,
                        "The agent session is already leased.",
                        retryable=True,
                    )
                session = AgentSession.model_validate(
                    session.model_copy(
                        update={
                            "revision": session.revision + 1,
                            "last_generation": generation,
                            "updated_at": utc_now(),
                        }
                    )
                )
                self._update(
                    connection,
                    session,
                    lease_id,
                    generation,
                    cleanup_eligible=False,
                )
        return AgentSessionLease(
            run_id=run_id,
            lease_id=lease_id,
            generation=generation,
            session=session,
        )

    def save(
        self,
        lease: AgentSessionLease,
        session: AgentSession,
    ) -> AgentSession:
        with self._database.transaction() as connection:
            self._require_lease(connection, lease)
            if (
                session.run_id != lease.run_id
                or session.revision != lease.session.revision
            ):
                raise HubRuntimeError(
                    HUB_AGENT_SESSION_CONFLICT,
                    "The agent session revision no longer matches its lease.",
                )
            saved = AgentSession.model_validate(
                session.model_copy(
                    update={
                        "revision": session.revision + 1,
                        "last_generation": lease.generation,
                        "updated_at": utc_now(),
                    }
                )
            )
            self._update(
                connection,
                saved,
                lease.lease_id,
                lease.generation,
                cleanup_eligible=False,
            )
            lease.session = saved
            return saved

    def release(self, lease: AgentSessionLease) -> None:
        with self._database.transaction() as connection:
            connection.execute(
                """
                UPDATE agent_sessions
                SET lease_id = NULL, lease_generation = NULL
                WHERE run_id = ? AND lease_id = ? AND lease_generation = ?
                """,
                (lease.run_id, lease.lease_id, lease.generation),
            )

    def delete(self, lease: AgentSessionLease) -> None:
        with self._database.transaction() as connection:
            self._require_lease(connection, lease)
            connection.execute(
                "DELETE FROM agent_sessions WHERE run_id = ?",
                (lease.run_id,),
            )

    def mark_cleanup_if_unleased(self, run_id: RunId) -> bool:
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM agent_sessions WHERE run_id = ?",
                (run_id,),
            ).fetchone()
            if row is None:
                return True
            if row["lease_id"] is not None:
                return False
            session = self._decode(row)
            if session.model_result_recovery_required or session.pending_formal_delivery:
                return False
            cursor = connection.execute(
                "DELETE FROM agent_sessions WHERE run_id = ? AND lease_id IS NULL",
                (run_id,),
            )
            return cursor.rowcount == 1

    def formal_artifact_recovery_metadata(self, run_id: RunId, *, maximum_payload_bytes: int = 32 * 1024 * 1024) -> dict:
        """Project one exact session; never inspect its transcript or ledgers."""
        row = self._database.read_one("SELECT * FROM agent_sessions WHERE run_id=?", (run_id,))
        if row is None:
            return {"exists": False, "payload_bytes": 0}
        if row["lease_id"] is not None:
            return {"exists": True, "leased": True, "payload_bytes": 0}
        declared = int(row["payload_bytes"])
        if not 0 <= declared <= maximum_payload_bytes:
            raise ValueError("formal artifact session projection exceeds its background budget")
        raw = bytes(row["payload"])
        if row["payload_codec"] == "json+zlib":
            decoder = zlib.decompressobj()
            raw = decoder.decompress(raw, declared + 1)
            if not decoder.eof or decoder.unused_data:
                raise ValueError("formal artifact session payload is incomplete or oversized")
        elif row["payload_codec"] != "json":
            raise ValueError("formal artifact session payload codec is unknown")
        if len(raw) != declared or hashlib.sha256(raw).hexdigest() != row["payload_sha256"]:
            raise ValueError("formal artifact session payload identity is damaged")
        # The existing schema stores these fields inside a compressed session.
        # Decode that one row, but do not instantiate response/message models.
        payload = self._codec.decode(codec="json", payload=raw, sha256=row["payload_sha256"])
        if not isinstance(payload, dict) or payload.get("run_id") != run_id:
            raise ValueError("formal artifact session belongs to another run")
        deliveries = payload.get("pending_tool_result_deliveries", [])
        recovery = payload.get("model_result_recovery_required", False)
        checkpoint = payload.get("formal_material_checkpoint_required", False)
        pending = payload.get("pending")
        if (not isinstance(deliveries, list) or not isinstance(recovery, bool)
                or not isinstance(checkpoint, bool) or (pending is not None and not isinstance(pending, dict))):
            raise ValueError("formal artifact session recovery metadata is invalid")
        return {"exists": True, "leased": False, "pending": pending is not None,
                "pending_tool_deliveries": bool(deliveries), "model_result_recovery_required": recovery,
                "formal_material_checkpoint_required": checkpoint,
                "pending_formal_delivery": payload.get("formal_seal_ready_invocation_id") is not None,
                "payload_bytes": declared, "revision": int(row["revision"])}

    def get(self, run_id: RunId) -> AgentSession:
        row = self._database.read_one(
            "SELECT * FROM agent_sessions WHERE run_id = ?",
            (run_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_AGENT_SESSION_NOT_FOUND,
                "The agent session was not found.",
            )
        return self._decode(row)

    def _insert(
        self,
        connection,
        session: AgentSession,
        lease_id: str | None,
        generation: int | None,
    ) -> None:
        encoded = self._codec.encode(session.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO agent_sessions(
                run_id, revision, last_generation, lease_id,
                lease_generation, cleanup_eligible, payload_codec,
                payload, payload_sha256, payload_bytes, updated_at
            ) VALUES(?, ?, ?, ?, ?, 0, ?, ?, ?, ?, ?)
            """,
            (
                session.run_id,
                session.revision,
                session.last_generation,
                lease_id,
                generation,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                session.updated_at.isoformat(),
            ),
        )

    def _update(
        self,
        connection,
        session: AgentSession,
        lease_id: str,
        generation: int,
        *,
        cleanup_eligible: bool,
    ) -> None:
        encoded = self._codec.encode(session.model_dump(mode="json"))
        connection.execute(
            """
            UPDATE agent_sessions SET
                revision = ?, last_generation = ?, lease_id = ?,
                lease_generation = ?, cleanup_eligible = ?,
                payload_codec = ?, payload = ?, payload_sha256 = ?,
                payload_bytes = ?, updated_at = ?
            WHERE run_id = ?
            """,
            (
                session.revision,
                session.last_generation,
                lease_id,
                generation,
                int(cleanup_eligible),
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                session.updated_at.isoformat(),
                session.run_id,
            ),
        )

    def _decode(self, row) -> AgentSession:
        return AgentSession.model_validate(
            self._codec.decode(
                codec=str(row["payload_codec"]),
                payload=bytes(row["payload"]),
                sha256=str(row["payload_sha256"]),
            )
        )

    @staticmethod
    def _require_lease(connection, lease: AgentSessionLease):
        row = connection.execute(
            "SELECT revision, lease_id, lease_generation FROM agent_sessions WHERE run_id = ?",
            (lease.run_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_AGENT_SESSION_NOT_FOUND,
                "The agent session was not found.",
            )
        if (
            row["lease_id"] != lease.lease_id
            or row["lease_generation"] != lease.generation
            or int(row["revision"]) != lease.session.revision
        ):
            raise HubRuntimeError(
                HUB_AGENT_SESSION_CONFLICT,
                "The agent session lease is stale.",
            )
        return row
