from __future__ import annotations

import sqlite3
from collections.abc import Callable
from datetime import datetime
from uuid import uuid4

from ..contracts import (
    LedgerDestroyReceipt,
    LedgerLifecycleOperation,
    LedgerLifecycleOutbox,
    LedgerLifecycleOutboxStatus,
    LedgerReadyReceipt,
    LogicalWorkThreadChildWork,
    LogicalWorkThreadChildWorkKind,
    LogicalWorkThreadChildWorkStatus,
    LogicalWorkThreadRecord,
    LogicalWorkThreadRef,
    LogicalWorkThreadStatus,
    LogicalWorkThreadTerminalAuthorization,
    LogicalWorkThreadTerminalProof,
    LogicalWorkThreadTerminalKind,
    RunId,
    new_logical_work_thread_id,
    utc_now,
)
from ..errors import (
    HUB_STATE_DATABASE_FAILED,
    HUB_WORK_THREAD_NOT_FOUND,
    HUB_WORK_THREAD_RELEASE_DENIED,
    HUB_WORK_THREAD_STATE_CONFLICT,
    HubRuntimeError,
)
from ..xingshi_graph.sqlite_database import SQLiteDatabase


_TERMINAL_RUN_STATUSES = ("completed", "failed", "cancelled", "timed_out")


class SQLiteLogicalWorkThreadRepository:
    """Durable M01 thread identity, Run links, and M02 ledger command outbox."""

    def __init__(self, database: SQLiteDatabase) -> None:
        self._database = database

    @property
    def started(self) -> bool:
        return self._database.started

    def ensure_bound(self, run_id: RunId) -> LogicalWorkThreadRecord:
        with self._database.transaction() as connection:
            return self._ensure_bound_in_transaction(connection, run_id)

    def queued_handoff_paths(self) -> set[str]:
        rows = self._database.read_all(
            """
            SELECT DISTINCT runs.scheduling_key
            FROM logical_work_thread_runs AS link
            JOIN runs ON runs.run_id = link.run_id
            WHERE link.binding_kind = 'same_path_handoff' AND runs.status = 'queued'
            """
        )
        return {str(row["scheduling_key"]) for row in rows}

    def get_for_run(self, run_id: RunId) -> LogicalWorkThreadRecord:
        row = self._database.read_one(
            """
            SELECT thread.*
            FROM logical_work_thread_runs AS link
            JOIN logical_work_threads AS thread
              ON thread.thread_id = link.thread_id
             AND thread.thread_generation = link.thread_generation
            WHERE link.run_id = ?
            """,
            (run_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_NOT_FOUND,
                "The run is not bound to a logical work thread.",
                details={"run_id": run_id},
            )
        return self._decode_thread(row)

    def get(self, ref: LogicalWorkThreadRef) -> LogicalWorkThreadRecord:
        row = self._database.read_one(
            """
            SELECT * FROM logical_work_threads
            WHERE thread_id = ? AND thread_generation = ?
            """,
            (ref.thread_id, ref.generation),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_NOT_FOUND,
                "The logical work thread was not found.",
                details=ref.model_dump(mode="json"),
            )
        return self._decode_thread(row)

    def create_ledger_command(
        self,
        ref: LogicalWorkThreadRef,
    ) -> LedgerLifecycleOutbox:
        with self._database.transaction() as connection:
            thread = self._get_in_transaction(connection, ref)
            if thread.status != LogicalWorkThreadStatus.THREAD_CREATING:
                if thread.ledger_ready_receipt_id is not None:
                    return self._get_outbox_in_transaction(
                        connection,
                        ref,
                        LedgerLifecycleOperation.CREATE,
                    )
                raise self._state_error(
                    thread,
                    "A create command is valid only while the thread is creating.",
                )
            return self._ensure_outbox_in_transaction(
                connection,
                thread,
                LedgerLifecycleOperation.CREATE,
            )

    def mark_active(
        self,
        ref: LogicalWorkThreadRef,
    ) -> LogicalWorkThreadRecord:
        with self._database.transaction() as connection:
            thread = self._get_in_transaction(connection, ref)
            if thread.status == LogicalWorkThreadStatus.ACTIVE:
                return thread
            if thread.status not in {
                LogicalWorkThreadStatus.READY,
                LogicalWorkThreadStatus.PARKED,
            }:
                raise self._state_error(
                    thread,
                    "A model run may start only after the ledger is ready.",
                )
            return self._update_thread_in_transaction(
                connection,
                thread,
                status=LogicalWorkThreadStatus.ACTIVE,
            )

    def park_for_run(self, run_id: RunId) -> LogicalWorkThreadRecord | None:
        with self._database.transaction() as connection:
            thread = self._get_for_run_in_transaction(connection, run_id)
            if thread is None or thread.status != LogicalWorkThreadStatus.ACTIVE:
                return thread
            return self._update_thread_in_transaction(
                connection,
                thread,
                status=LogicalWorkThreadStatus.PARKED,
            )

    def park_if_all_bound_runs_terminal(
        self,
        run_id: RunId,
    ) -> LogicalWorkThreadRecord | None:
        with self._database.transaction() as connection:
            thread = self._get_for_run_in_transaction(connection, run_id)
            if thread is None or thread.status != LogicalWorkThreadStatus.ACTIVE:
                return thread
            if not self._all_bound_runs_terminal_in_transaction(connection, thread.ref):
                return thread
            return self._update_thread_in_transaction(
                connection,
                thread,
                status=LogicalWorkThreadStatus.PARKED,
            )

    def authorize_terminal_outcome(
        self,
        *,
        source_run_id: RunId,
        terminal_kind: LogicalWorkThreadTerminalKind,
        handoff_target_run_id: RunId | None = None,
    ) -> LogicalWorkThreadTerminalAuthorization:
        """Record the host-owned durable fact required before proof issuance.

        Callers never provide a receipt, proof id, or handoff acceptance string.
        Those immutable values are generated while the source and target facts
        are observed in this transaction, then a later method derives the proof
        from this stored authorization only.
        """

        with self._database.transaction() as connection:
            thread = self._get_for_run_in_transaction(connection, source_run_id)
            if thread is None:
                raise HubRuntimeError(
                    HUB_WORK_THREAD_NOT_FOUND,
                    "The source Run has no logical work thread.",
                    details={"run_id": source_run_id},
                )
            if thread.status in {
                LogicalWorkThreadStatus.CLOSING,
                LogicalWorkThreadStatus.RELEASED,
            } or thread.release_requested:
                raise self._state_error(
                    thread,
                    "A release-fenced, closing, or released thread cannot receive a terminal authorization.",
                )
            source = self._get_authorization_source_in_transaction(
                connection,
                ref=thread.ref,
                source_run_id=source_run_id,
            )
            source_status = str(source["status"])
            source_revision = int(source["revision"])
            # The Run repository durably records the cancellation transition.
            # This repository intentionally does not accept a caller-supplied
            # explanation as proof material; the generated audit label merely
            # identifies the durable fact that authorized this outcome.
            cancellation_reason = (
                "durable_run_cancelled"
                if terminal_kind
                == LogicalWorkThreadTerminalKind.AUTHORIZED_CANCELLATION
                else None
            )
            self._validate_authorization_source_status(
                source_status=source_status,
                terminal_kind=terminal_kind,
                source_run_id=source_run_id,
            )

            existing_row = connection.execute(
                """
                SELECT * FROM logical_work_thread_terminal_authorizations
                WHERE thread_id = ? AND thread_generation = ?
                  AND source_run_id = ? AND terminal_kind = ?
                """,
                (
                    thread.ref.thread_id,
                    thread.ref.generation,
                    source_run_id,
                    terminal_kind.value,
                ),
            ).fetchone()

            target = None
            target_run_id = None
            if terminal_kind == LogicalWorkThreadTerminalKind.HANDOFF_COMPLETED:
                if handoff_target_run_id is None:
                    raise HubRuntimeError(
                        HUB_WORK_THREAD_RELEASE_DENIED,
                        "A handoff terminal authorization requires a target Run.",
                        details={"source_run_id": source_run_id},
                    )
                target_run_id = handoff_target_run_id
                target = self._get_for_run_in_transaction(connection, target_run_id)
                if target is None:
                    raise HubRuntimeError(
                        HUB_WORK_THREAD_NOT_FOUND,
                        "The handoff target Run has no logical work thread.",
                        details={"target_run_id": target_run_id},
                    )
                self._validate_handoff_target_in_transaction(
                    connection,
                    source_ref=thread.ref,
                    target=target,
                    target_run_id=target_run_id,
                )
            elif handoff_target_run_id is not None:
                raise ValueError(
                    "only a handoff terminal authorization may carry target_run_id"
                )

            if existing_row is not None:
                existing = self._decode_terminal_authorization(existing_row)
                self._validate_authorization_matches_facts(
                    existing,
                    source_status=source_status,
                    source_revision=source_revision,
                    cancellation_reason=cancellation_reason,
                    target=target,
                    target_run_id=target_run_id,
                )
                return existing

            authorization_id = f"lwta_{uuid4().hex}"
            authorization = LogicalWorkThreadTerminalAuthorization(
                authorization_id=authorization_id,
                ref=thread.ref,
                source_run_id=source_run_id,
                source_run_status=source_status,
                source_run_revision=source_revision,
                terminal_kind=terminal_kind,
                host_receipt_id=f"lwthost:{authorization_id}",
                cancellation_reason=(
                    cancellation_reason
                    if terminal_kind
                    == LogicalWorkThreadTerminalKind.AUTHORIZED_CANCELLATION
                    else None
                ),
                handoff_target_ref=(None if target is None else target.ref),
                handoff_target_run_id=target_run_id,
                handoff_target_ledger_ready_receipt_id=(
                    None if target is None else target.ledger_ready_receipt_id
                ),
                handoff_acceptance_receipt_id=(
                    None
                    if target is None
                    else f"lwthandoff:{authorization_id}:{target.ref.thread_id}:{target.ref.generation}"
                ),
                proof_id=None,
            )
            connection.execute(
                """
                INSERT INTO logical_work_thread_terminal_authorizations(
                    authorization_id, thread_id, thread_generation, source_run_id,
                    source_run_status, source_run_revision, terminal_kind,
                    host_receipt_id, cancellation_reason, handoff_target_thread_id,
                    handoff_target_generation, handoff_target_run_id,
                    handoff_target_ledger_ready_receipt_id,
                    handoff_acceptance_receipt_id, proof_id, issued_at, consumed_at
                ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, NULL)
                """,
                self._terminal_authorization_parameters(authorization),
            )
            return authorization

    def issue_terminal_proof_from_authorization(
        self,
        authorization_id: str,
    ) -> LogicalWorkThreadTerminalProof:
        """Derive one proof from an immutable, durable host authorization."""

        with self._database.transaction() as connection:
            authorization = self._get_terminal_authorization_in_transaction(
                connection,
                authorization_id,
            )
            if authorization.proof_id is not None:
                return self._get_terminal_proof_in_transaction(
                    connection,
                    authorization.proof_id,
                )
            thread = self._get_in_transaction(connection, authorization.ref)
            if thread.status in {
                LogicalWorkThreadStatus.CLOSING,
                LogicalWorkThreadStatus.RELEASED,
            } or thread.release_requested:
                raise self._state_error(
                    thread,
                    "A release-fenced, closing, or released thread cannot receive a terminal proof.",
                )
            self._validate_terminal_authorization_in_transaction(
                connection,
                authorization,
            )
            proof = LogicalWorkThreadTerminalProof(
                proof_id=f"lwtp_{uuid4().hex}",
                ref=authorization.ref,
                source_run_id=authorization.source_run_id,
                terminal_kind=authorization.terminal_kind,
                host_receipt_id=authorization.host_receipt_id,
                handoff_target_ref=authorization.handoff_target_ref,
                handoff_acceptance_receipt_id=(
                    authorization.handoff_acceptance_receipt_id
                ),
            )
            connection.execute(
                """
                INSERT INTO logical_work_thread_terminal_proofs(
                    proof_id, thread_id, thread_generation, source_run_id,
                    terminal_kind, host_receipt_id, handoff_target_thread_id,
                    handoff_target_generation, handoff_acceptance_receipt_id,
                    release_requested_at, issued_at
                ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?)
                """,
                self._terminal_proof_parameters(proof),
            )
            now = utc_now()
            cursor = connection.execute(
                """
                UPDATE logical_work_thread_terminal_authorizations
                SET proof_id = ?, consumed_at = ?
                WHERE authorization_id = ? AND proof_id IS NULL
                """,
                (proof.proof_id, now.isoformat(), authorization.authorization_id),
            )
            if cursor.rowcount != 1:
                raise HubRuntimeError(
                    HUB_WORK_THREAD_STATE_CONFLICT,
                    "The terminal authorization changed while its proof was issued.",
                    retryable=True,
                    details={"authorization_id": authorization.authorization_id},
                )
            return proof

    def stage_release_request(
        self,
        proof_id: str,
    ) -> tuple[LogicalWorkThreadRecord, LogicalWorkThreadTerminalProof]:
        """Persist release intent without installing the admission fence."""

        with self._database.transaction() as connection:
            proof = self._get_terminal_proof_in_transaction(connection, proof_id)
            thread = self._get_in_transaction(connection, proof.ref)
            if thread.status == LogicalWorkThreadStatus.RELEASED:
                raise HubRuntimeError(
                    HUB_WORK_THREAD_RELEASE_DENIED,
                    "The logical work thread has already been released.",
                    details=thread.ref.model_dump(mode="json"),
                )
            existing = self._pending_terminal_proof_in_transaction(
                connection,
                thread.ref,
            )
            if existing is not None:
                if existing.proof_id != proof.proof_id:
                    raise HubRuntimeError(
                        HUB_WORK_THREAD_STATE_CONFLICT,
                        "A different terminal proof already owns this release request.",
                        details={
                            **thread.ref.model_dump(mode="json"),
                            "existing_proof_id": existing.proof_id,
                            "proof_id": proof.proof_id,
                        },
                    )
                return thread, proof
            if thread.status not in {
                LogicalWorkThreadStatus.READY,
                LogicalWorkThreadStatus.PARKED,
            }:
                raise self._state_error(
                    thread,
                    "Only an idle ledger-ready thread may request release.",
                )
            self._validate_terminal_proof_in_transaction(connection, proof)
            connection.execute(
                """
                UPDATE logical_work_thread_terminal_proofs
                SET release_requested_at = ?
                WHERE proof_id = ? AND release_requested_at IS NULL
                """,
                (utc_now().isoformat(), proof.proof_id),
            )
            return thread, proof

    def pending_release_proof_for_run(
        self,
        run_id: RunId,
    ) -> LogicalWorkThreadTerminalProof | None:
        row = self._database.read_one(
            """
            SELECT proof.*
            FROM logical_work_thread_runs AS link
            JOIN logical_work_thread_terminal_proofs AS proof
              ON proof.thread_id = link.thread_id
             AND proof.thread_generation = link.thread_generation
            WHERE link.run_id = ?
              AND proof.release_requested_at IS NOT NULL
            """,
            (run_id,),
        )
        return None if row is None else self._decode_terminal_proof(row)

    def pending_release_proof(
        self,
        ref: LogicalWorkThreadRef,
    ) -> LogicalWorkThreadTerminalProof | None:
        row = self._database.read_one(
            """
            SELECT * FROM logical_work_thread_terminal_proofs
            WHERE thread_id = ? AND thread_generation = ?
              AND release_requested_at IS NOT NULL
            """,
            (ref.thread_id, ref.generation),
        )
        return None if row is None else self._decode_terminal_proof(row)

    def pending_release_intents_for_open_threads(
        self,
    ) -> tuple[LogicalWorkThreadTerminalProof, ...]:
        """Read deferred release intents without scanning released history."""

        proofs: list[LogicalWorkThreadTerminalProof] = []
        for status in (
            LogicalWorkThreadStatus.THREAD_CREATING,
            LogicalWorkThreadStatus.READY,
            LogicalWorkThreadStatus.ACTIVE,
            LogicalWorkThreadStatus.PARKED,
            LogicalWorkThreadStatus.CLOSING,
        ):
            rows = self._database.read_all(
                """
                SELECT proof.*
                FROM logical_work_threads AS thread
                    INDEXED BY idx_logical_work_threads_state
                CROSS JOIN logical_work_thread_terminal_proofs AS proof
                    INDEXED BY idx_logical_work_thread_terminal_proofs_release
                WHERE thread.state = ?
                  AND proof.thread_id = thread.thread_id
                  AND proof.thread_generation = thread.thread_generation
                  AND proof.release_requested_at IS NOT NULL
                ORDER BY thread.updated_at, thread.thread_id
                """,
                (status.value,),
            )
            proofs.extend(self._decode_terminal_proof(row) for row in rows)
        return tuple(proofs)

    def bound_run_ids(self, ref: LogicalWorkThreadRef) -> tuple[RunId, ...]:
        with self._database.transaction() as connection:
            return self._bound_run_ids_in_transaction(connection, ref)

    def all_bound_runs_terminal(self, ref: LogicalWorkThreadRef) -> bool:
        with self._database.transaction() as connection:
            return self._all_bound_runs_terminal_in_transaction(connection, ref)

    def register_workbench_callback_child(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> LogicalWorkThreadChildWork:
        """Durably fence a host Workbench callback before it is dispatched."""

        if not callback_id:
            raise ValueError("callback_id must not be empty")
        with self._database.transaction() as connection:
            return self.register_workbench_callback_in_transaction(
                connection,
                owner_run_id=owner_run_id,
                callback_id=callback_id,
            )

    def register_workbench_callback_in_transaction(
        self,
        connection: sqlite3.Connection,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> LogicalWorkThreadChildWork:
        """Register callback ownership inside a caller-owned transaction."""

        if not callback_id:
            raise ValueError("callback_id must not be empty")
        thread = self._require_open_child_owner_in_transaction(
            connection,
            owner_run_id,
        )
        return self._register_child_work_in_transaction(
            connection,
            ref=thread.ref,
            owner_run_id=owner_run_id,
            kind=LogicalWorkThreadChildWorkKind.WORKBENCH_CALLBACK,
            child_key=callback_id,
            managed_run_id=None,
        )

    def mark_workbench_callback_active(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> LogicalWorkThreadChildWork:
        with self._database.transaction() as connection:
            child = self._get_child_work_by_owner_key_in_transaction(
                connection,
                owner_run_id=owner_run_id,
                kind=LogicalWorkThreadChildWorkKind.WORKBENCH_CALLBACK,
                child_key=callback_id,
            )
            if child is None:
                raise HubRuntimeError(
                    HUB_WORK_THREAD_RELEASE_DENIED,
                    "A Workbench callback must be durably registered before activation.",
                    details={"owner_run_id": owner_run_id, "callback_id": callback_id},
                )
            if child.status == LogicalWorkThreadChildWorkStatus.TERMINAL:
                return child
            if child.status == LogicalWorkThreadChildWorkStatus.ACTIVE:
                return child
            return self._update_child_work_in_transaction(
                connection,
                child,
                status=LogicalWorkThreadChildWorkStatus.ACTIVE,
            )

    def settle_workbench_callback(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> tuple[RunId, ...]:
        """Mark one accepted terminal callback as no longer release-blocking.

        A callback from before this durable registry existed has no corresponding
        row and is already terminal at ingress; it is deliberately ignored rather
        than inventing an ownership link after the fact.
        """

        with self._database.transaction() as connection:
            return self.settle_workbench_callback_in_transaction(
                connection,
                owner_run_id=owner_run_id,
                callback_id=callback_id,
            )

    def settle_workbench_callback_in_transaction(
        self,
        connection: sqlite3.Connection,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> tuple[RunId, ...]:
        """Settle callback ownership inside a caller-owned transaction."""

        child = self._get_child_work_by_owner_key_in_transaction(
            connection,
            owner_run_id=owner_run_id,
            kind=LogicalWorkThreadChildWorkKind.WORKBENCH_CALLBACK,
            child_key=callback_id,
        )
        if child is None:
            return ()
        if child.status != LogicalWorkThreadChildWorkStatus.TERMINAL:
            self._update_child_work_in_transaction(
                connection,
                child,
                status=LogicalWorkThreadChildWorkStatus.TERMINAL,
            )
        return (child.owner_run_id,)

    def register_managed_child_run(
        self,
        *,
        owner_run_id: RunId,
        child_run_id: RunId,
    ) -> LogicalWorkThreadChildWork:
        """Persist a managed child Run association before it can execute."""

        if owner_run_id == child_run_id:
            raise ValueError("a Run cannot be registered as its own child")
        with self._database.transaction() as connection:
            thread = self._require_open_child_owner_in_transaction(
                connection,
                owner_run_id,
            )
            child_run = connection.execute(
                "SELECT status FROM runs WHERE run_id = ?",
                (child_run_id,),
            ).fetchone()
            if child_run is None:
                raise HubRuntimeError(
                    HUB_WORK_THREAD_NOT_FOUND,
                    "The managed child Run was not found.",
                    details={"child_run_id": child_run_id},
                )
            return self._register_child_work_in_transaction(
                connection,
                ref=thread.ref,
                owner_run_id=owner_run_id,
                kind=LogicalWorkThreadChildWorkKind.MANAGED_RUN,
                child_key=child_run_id,
                managed_run_id=child_run_id,
                initial_status=(
                    LogicalWorkThreadChildWorkStatus.TERMINAL
                    if str(child_run["status"]) in _TERMINAL_RUN_STATUSES
                    else LogicalWorkThreadChildWorkStatus.REGISTERED
                ),
            )

    def settle_managed_child_run_if_terminal(
        self,
        child_run_id: RunId,
    ) -> tuple[RunId, ...]:
        """Reconcile registered child ownership from the durable Run terminal state."""

        with self._database.transaction() as connection:
            run = connection.execute(
                "SELECT status FROM runs WHERE run_id = ?",
                (child_run_id,),
            ).fetchone()
            if run is None or str(run["status"]) not in _TERMINAL_RUN_STATUSES:
                return ()
            rows = connection.execute(
                """
                SELECT * FROM logical_work_thread_child_work
                WHERE managed_run_id = ? AND state != ?
                ORDER BY child_work_id
                """,
                (child_run_id, LogicalWorkThreadChildWorkStatus.TERMINAL.value),
            ).fetchall()
            owner_run_ids: list[RunId] = []
            for row in rows:
                child = self._decode_child_work(row)
                self._update_child_work_in_transaction(
                    connection,
                    child,
                    status=LogicalWorkThreadChildWorkStatus.TERMINAL,
                )
                owner_run_ids.append(child.owner_run_id)
            return tuple(sorted(set(owner_run_ids)))

    def child_work_blockers(
        self,
        ref: LogicalWorkThreadRef,
        bound_run_ids: tuple[RunId, ...],
    ) -> tuple[str, ...]:
        """Return durable child-work blockers and reconcile terminal child Runs.

        The application always wires this repository-backed port.  Therefore a
        process restart cannot turn an already registered callback or managed
        child Run into an invisible, in-memory-only release gap.
        """

        bound = set(bound_run_ids)
        with self._database.transaction() as connection:
            return self._child_work_blockers_in_transaction(
                connection,
                ref,
                bound,
            )

    def list_child_work(
        self,
        ref: LogicalWorkThreadRef,
    ) -> tuple[LogicalWorkThreadChildWork, ...]:
        rows = self._database.read_all(
            """
            SELECT * FROM logical_work_thread_child_work
            WHERE thread_id = ? AND thread_generation = ?
            ORDER BY registered_at, child_work_id
            """,
            (ref.thread_id, ref.generation),
        )
        return tuple(self._decode_child_work(row) for row in rows)

    def begin_closing(
        self,
        ref: LogicalWorkThreadRef,
        *,
        expected_ledger_revision: int,
        terminal_proof_id: str,
        release_blocker_checker: Callable[
            [sqlite3.Connection, LogicalWorkThreadRef, tuple[RunId, ...]],
            tuple[str, ...],
        ],
    ) -> LedgerLifecycleOutbox:
        if expected_ledger_revision < 0:
            raise ValueError("expected_ledger_revision must be non-negative")
        with self._database.transaction() as connection:
            thread = self._get_in_transaction(connection, ref)
            proof = self._get_terminal_proof_in_transaction(
                connection,
                terminal_proof_id,
            )
            if proof.ref != ref:
                raise HubRuntimeError(
                    HUB_WORK_THREAD_STATE_CONFLICT,
                    "A terminal proof belongs to a different logical work thread.",
                    details={"proof_id": terminal_proof_id},
                )
            if thread.status == LogicalWorkThreadStatus.RELEASED:
                raise HubRuntimeError(
                    HUB_WORK_THREAD_RELEASE_DENIED,
                    "The logical work thread has already been released.",
                    details=ref.model_dump(mode="json"),
                )
            if thread.status != LogicalWorkThreadStatus.CLOSING:
                if thread.status not in {
                    LogicalWorkThreadStatus.READY,
                    LogicalWorkThreadStatus.PARKED,
                }:
                    raise self._state_error(
                        thread,
                        "Only an idle ledger-ready thread may begin closing.",
                    )
                if thread.ledger_ready_receipt_id is None:
                    raise HubRuntimeError(
                        HUB_WORK_THREAD_RELEASE_DENIED,
                        "A thread cannot close before its ledger creation receipt.",
                        details=ref.model_dump(mode="json"),
                    )
                if (
                    thread.ledger_ready_revision is None
                    or expected_ledger_revision < thread.ledger_ready_revision
                ):
                    raise HubRuntimeError(
                        HUB_WORK_THREAD_RELEASE_DENIED,
                        "The destroy command cannot use a revision older than the ledger-ready receipt.",
                        details={
                            **ref.model_dump(mode="json"),
                            "expected_ledger_revision": expected_ledger_revision,
                            "ledger_ready_revision": thread.ledger_ready_revision,
                        },
                    )
                if not self._all_bound_runs_terminal_in_transaction(connection, ref):
                    raise HubRuntimeError(
                        HUB_WORK_THREAD_RELEASE_DENIED,
                        "A thread cannot release while a bound Run is still active.",
                        retryable=True,
                        details=ref.model_dump(mode="json"),
                    )
                bound_run_ids = self._bound_run_ids_in_transaction(connection, ref)
                child_blockers = self._child_work_blockers_in_transaction(
                    connection,
                    ref,
                    bound_run_ids,
                )
                if child_blockers:
                    raise HubRuntimeError(
                        HUB_WORK_THREAD_RELEASE_DENIED,
                        "A thread cannot close while durable child work is outstanding.",
                        retryable=True,
                        details={
                            **ref.model_dump(mode="json"),
                            "blockers": list(child_blockers),
                        },
                    )
                effect_blockers = release_blocker_checker(
                    connection,
                    ref,
                    tuple(sorted(bound_run_ids)),
                )
                if effect_blockers:
                    raise HubRuntimeError(
                        HUB_WORK_THREAD_RELEASE_DENIED,
                        "A thread cannot close while responses or effects are outstanding.",
                        retryable=True,
                        details={
                            **ref.model_dump(mode="json"),
                            "blockers": list(effect_blockers),
                        },
                    )
                pending = self._pending_terminal_proof_in_transaction(connection, ref)
                if pending is None or pending.proof_id != proof.proof_id:
                    raise HubRuntimeError(
                        HUB_WORK_THREAD_RELEASE_DENIED,
                        "The terminal proof has not been durably staged for release.",
                        details={**ref.model_dump(mode="json"), "proof_id": proof.proof_id},
                    )
                self._validate_terminal_proof_in_transaction(connection, proof)
                thread = self._update_thread_in_transaction(
                    connection,
                    thread,
                    status=LogicalWorkThreadStatus.CLOSING,
                    release_requested=True,
                    closing_fence=f"lwtf_{uuid4().hex}",
                )
            if thread.closing_fence is None:
                raise self._state_error(
                    thread,
                    "A closing thread must retain its immutable destruction fence.",
                )
            return self._ensure_outbox_in_transaction(
                connection,
                thread,
                LedgerLifecycleOperation.DESTROY,
                expected_ledger_revision=expected_ledger_revision,
                fencing_token=thread.closing_fence,
                terminal_kind=proof.terminal_kind,
                terminal_proof_id=proof.proof_id,
                terminal_proof_receipt_id=proof.host_receipt_id,
                terminal_proof_source_run_id=proof.source_run_id,
            )

    def acknowledge_ready(
        self,
        receipt: LedgerReadyReceipt,
    ) -> LogicalWorkThreadRecord:
        with self._database.transaction() as connection:
            thread = self._get_in_transaction(connection, receipt.ref)
            outbox = self._get_outbox_by_id_in_transaction(
                connection,
                receipt.outbox_id,
            )
            self._validate_outbox_receipt(
                outbox,
                receipt.ref,
                LedgerLifecycleOperation.CREATE,
                receipt.receipt_id,
            )
            if thread.ledger_ready_receipt_id == receipt.receipt_id:
                return thread
            if thread.status == LogicalWorkThreadStatus.READY:
                raise self._state_error(
                    thread,
                    "The thread already has a different ledger creation receipt.",
                )
            if thread.status != LogicalWorkThreadStatus.THREAD_CREATING:
                raise self._state_error(
                    thread,
                    "A ledger creation receipt is stale for this thread.",
                )
            self._acknowledge_outbox_in_transaction(connection, outbox, receipt.receipt_id)
            return self._update_thread_in_transaction(
                connection,
                thread,
                status=LogicalWorkThreadStatus.READY,
                creation_pending=False,
                ledger_ready_receipt_id=receipt.receipt_id,
                ledger_ready_revision=receipt.ledger_revision,
            )

    def acknowledge_destroy(
        self,
        receipt: LedgerDestroyReceipt,
    ) -> LogicalWorkThreadRecord:
        if not receipt.ledger_empty:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "M02 may acknowledge destruction only after the ledger is empty.",
                details=receipt.ref.model_dump(mode="json"),
            )
        with self._database.transaction() as connection:
            thread = self._get_in_transaction(connection, receipt.ref)
            outbox = self._get_outbox_by_id_in_transaction(
                connection,
                receipt.outbox_id,
            )
            proof = self._get_terminal_proof_in_transaction(
                connection,
                receipt.terminal_proof_id,
            )
            self._validate_outbox_receipt(
                outbox,
                receipt.ref,
                LedgerLifecycleOperation.DESTROY,
                receipt.receipt_id,
            )
            if (
                thread.closing_fence is None
                or outbox.expected_ledger_revision is None
                or outbox.fencing_token != thread.closing_fence
                or receipt.fencing_token != thread.closing_fence
                or outbox.terminal_kind != receipt.terminal_kind
                or outbox.terminal_proof_id != receipt.terminal_proof_id
                or outbox.terminal_proof_receipt_id
                != receipt.terminal_proof_receipt_id
                or outbox.terminal_proof_source_run_id
                != receipt.terminal_proof_source_run_id
                or proof.ref != receipt.ref
                or proof.terminal_kind != receipt.terminal_kind
                or proof.host_receipt_id != receipt.terminal_proof_receipt_id
                or proof.source_run_id != receipt.terminal_proof_source_run_id
                or receipt.ledger_revision != outbox.expected_ledger_revision + 1
            ):
                raise HubRuntimeError(
                    HUB_WORK_THREAD_STATE_CONFLICT,
                    "The ledger destruction receipt did not fully match the closing command.",
                    details={
                        "outbox_id": outbox.outbox_id,
                        "expected_ledger_revision": outbox.expected_ledger_revision,
                        "receipt_ledger_revision": receipt.ledger_revision,
                    },
                )
            if thread.status == LogicalWorkThreadStatus.RELEASED:
                if thread.ledger_destroy_receipt_id == receipt.receipt_id:
                    return thread
                raise self._state_error(
                    thread,
                    "The thread already has a different ledger destruction receipt.",
                )
            if thread.status != LogicalWorkThreadStatus.CLOSING:
                raise self._state_error(
                    thread,
                    "A ledger destruction receipt is stale for this thread.",
                )
            self._acknowledge_outbox_in_transaction(connection, outbox, receipt.receipt_id)
            return self._update_thread_in_transaction(
                connection,
                thread,
                status=LogicalWorkThreadStatus.RELEASED,
                creation_pending=False,
                ledger_destroy_receipt_id=receipt.receipt_id,
                ledger_destroy_revision=receipt.ledger_revision,
                release_reason=f"{receipt.terminal_kind.value}_ledger_destroyed",
            )

    def inherit_same_path(
        self,
        *,
        source_run_id: RunId,
        target_run_id: RunId,
    ) -> LogicalWorkThreadRecord:
        with self._database.transaction() as connection:
            source = self._get_for_run_in_transaction(connection, source_run_id)
            if source is None:
                raise HubRuntimeError(
                    HUB_WORK_THREAD_NOT_FOUND,
                    "The source Run has no logical work thread.",
                    details={"run_id": source_run_id},
                )
            if source.status in {
                LogicalWorkThreadStatus.CLOSING,
                LogicalWorkThreadStatus.RELEASED,
            } or source.release_requested:
                raise self._state_error(
                    source,
                    "A release-fenced, closing, or released thread cannot be handed off.",
                )
            target = self._ensure_bound_in_transaction(connection, target_run_id)
            if target.ref == source.ref:
                return source
            if (
                target.status != LogicalWorkThreadStatus.THREAD_CREATING
                or not target.creation_pending
                or target.ledger_ready_receipt_id is not None
                or self._has_any_outbox_in_transaction(connection, target.ref)
            ):
                raise self._state_error(
                    target,
                    "Only an unstarted provisional thread may be superseded by a handoff.",
                )
            self._update_thread_in_transaction(
                connection,
                target,
                status=LogicalWorkThreadStatus.RELEASED,
                creation_pending=False,
                release_reason="same_path_handoff_superseded_before_ledger_creation",
            )
            connection.execute(
                """
                UPDATE logical_work_thread_runs
                SET thread_id = ?, thread_generation = ?, binding_kind = ?, bound_at = ?
                WHERE run_id = ?
                """,
                (
                    source.ref.thread_id,
                    source.ref.generation,
                    "same_path_handoff",
                    utc_now().isoformat(),
                    target_run_id,
                ),
            )
            return source

    def recover_after_crash(self) -> tuple[LogicalWorkThreadRecord, ...]:
        with self._database.transaction() as connection:
            rows = connection.execute(
                """
                SELECT * FROM logical_work_threads
                WHERE state = ?
                ORDER BY created_at, thread_id
                """,
                (LogicalWorkThreadStatus.ACTIVE.value,),
            ).fetchall()
            parked = []
            for row in rows:
                parked.append(
                    self._update_thread_in_transaction(
                        connection,
                        self._decode_thread(row),
                        status=LogicalWorkThreadStatus.PARKED,
                    )
                )
            return tuple(parked)

    def pending_outbox(self) -> tuple[LedgerLifecycleOutbox, ...]:
        rows = self._database.read_all(
            """
            SELECT * FROM logical_work_thread_outbox
            WHERE status = ?
            ORDER BY created_at, outbox_id
            """,
            (LedgerLifecycleOutboxStatus.PENDING.value,),
        )
        return tuple(self._decode_outbox(row) for row in rows)

    def record_delivery_attempt(
        self,
        outbox_id: str,
        *,
        error: str | None,
    ) -> LedgerLifecycleOutbox:
        with self._database.transaction() as connection:
            outbox = self._get_outbox_by_id_in_transaction(connection, outbox_id)
            if outbox.status != LedgerLifecycleOutboxStatus.PENDING:
                return outbox
            updated_at = utc_now()
            connection.execute(
                """
                UPDATE logical_work_thread_outbox
                SET delivery_attempt_count = ?, last_delivery_error = ?, updated_at = ?
                WHERE outbox_id = ?
                """,
                (
                    outbox.delivery_attempt_count + 1,
                    error[:1024] if error else None,
                    updated_at.isoformat(),
                    outbox_id,
                ),
            )
            return self._get_outbox_by_id_in_transaction(connection, outbox_id)

    def status_counts(self) -> dict[str, int]:
        rows = self._database.read_all(
            """
            SELECT state, COUNT(*) AS count
            FROM logical_work_threads
            GROUP BY state
            """
        )
        counts = {status.value: 0 for status in LogicalWorkThreadStatus}
        for row in rows:
            counts[str(row["state"])] = int(row["count"])
        return counts

    def _get_authorization_source_in_transaction(
        self,
        connection: sqlite3.Connection,
        *,
        ref: LogicalWorkThreadRef,
        source_run_id: RunId,
    ) -> sqlite3.Row:
        row = connection.execute(
            """
            SELECT runs.run_id, runs.status, runs.revision
            FROM logical_work_thread_runs AS link
            JOIN runs ON runs.run_id = link.run_id
            WHERE link.thread_id = ?
              AND link.thread_generation = ?
              AND link.run_id = ?
            """,
            (ref.thread_id, ref.generation, source_run_id),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "A terminal authorization source Run must be bound to its logical work thread.",
                details={
                    **ref.model_dump(mode="json"),
                    "source_run_id": source_run_id,
                },
            )
        return row

    @staticmethod
    def _validate_authorization_source_status(
        *,
        source_status: str,
        terminal_kind: LogicalWorkThreadTerminalKind,
        source_run_id: RunId,
    ) -> None:
        expected_statuses = {
            LogicalWorkThreadTerminalKind.GOAL_COMPLETED: {"completed"},
            LogicalWorkThreadTerminalKind.AUTHORIZED_CANCELLATION: {"cancelled"},
            LogicalWorkThreadTerminalKind.HANDOFF_COMPLETED: set(
                _TERMINAL_RUN_STATUSES
            ),
        }[terminal_kind]
        if source_status not in expected_statuses:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "The durable source Run state does not authorize this terminal outcome.",
                details={
                    "source_run_id": source_run_id,
                    "source_status": source_status,
                    "terminal_kind": terminal_kind.value,
                },
            )

    def _validate_handoff_target_in_transaction(
        self,
        connection: sqlite3.Connection,
        *,
        source_ref: LogicalWorkThreadRef,
        target: LogicalWorkThreadRecord,
        target_run_id: RunId,
    ) -> None:
        del connection
        if target.ref == source_ref:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "A terminal handoff must target a different logical work thread.",
                details={
                    **source_ref.model_dump(mode="json"),
                    "target_run_id": target_run_id,
                },
            )
        if (
            target.status
            not in {
                LogicalWorkThreadStatus.READY,
                LogicalWorkThreadStatus.ACTIVE,
            }
            or target.release_requested
            or target.ledger_ready_receipt_id is None
        ):
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "A handoff target must be an open ledger-ready or active work thread.",
                retryable=True,
                details={
                    "target_run_id": target_run_id,
                    "target_status": target.status.value,
                },
            )

    def _validate_authorization_matches_facts(
        self,
        authorization: LogicalWorkThreadTerminalAuthorization,
        *,
        source_status: str,
        source_revision: int,
        cancellation_reason: str | None,
        target: LogicalWorkThreadRecord | None,
        target_run_id: RunId | None,
    ) -> None:
        if (
            authorization.source_run_status != source_status
            or authorization.source_run_revision != source_revision
            or authorization.cancellation_reason != cancellation_reason
            or authorization.handoff_target_ref
            != (None if target is None else target.ref)
            or authorization.handoff_target_run_id != target_run_id
            or authorization.handoff_target_ledger_ready_receipt_id
            != (None if target is None else target.ledger_ready_receipt_id)
        ):
            raise HubRuntimeError(
                HUB_WORK_THREAD_STATE_CONFLICT,
                "A terminal authorization no longer matches its durable host facts.",
                details={"authorization_id": authorization.authorization_id},
            )

    def _get_terminal_authorization_in_transaction(
        self,
        connection: sqlite3.Connection,
        authorization_id: str,
    ) -> LogicalWorkThreadTerminalAuthorization:
        row = connection.execute(
            """
            SELECT * FROM logical_work_thread_terminal_authorizations
            WHERE authorization_id = ?
            """,
            (authorization_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "The terminal proof has no durable host authorization.",
                details={"authorization_id": authorization_id},
            )
        return self._decode_terminal_authorization(row)

    def _validate_terminal_authorization_in_transaction(
        self,
        connection: sqlite3.Connection,
        authorization: LogicalWorkThreadTerminalAuthorization,
    ) -> None:
        source = self._get_authorization_source_in_transaction(
            connection,
            ref=authorization.ref,
            source_run_id=authorization.source_run_id,
        )
        source_status = str(source["status"])
        source_revision = int(source["revision"])
        self._validate_authorization_source_status(
            source_status=source_status,
            terminal_kind=authorization.terminal_kind,
            source_run_id=authorization.source_run_id,
        )
        if (
            source_status != authorization.source_run_status
            or source_revision != authorization.source_run_revision
        ):
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "The source Run changed after terminal authorization was recorded.",
                details={
                    "authorization_id": authorization.authorization_id,
                    "source_run_id": authorization.source_run_id,
                },
            )
        if authorization.terminal_kind != LogicalWorkThreadTerminalKind.HANDOFF_COMPLETED:
            return
        if (
            authorization.handoff_target_ref is None
            or authorization.handoff_target_run_id is None
            or authorization.handoff_target_ledger_ready_receipt_id is None
        ):
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "The handoff authorization is missing its durable target facts.",
                details={"authorization_id": authorization.authorization_id},
            )
        target = self._get_for_run_in_transaction(
            connection,
            authorization.handoff_target_run_id,
        )
        if target is None or target.ref != authorization.handoff_target_ref:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "The handoff target Run no longer resolves to the authorized work thread.",
                details={"authorization_id": authorization.authorization_id},
            )
        self._validate_handoff_target_in_transaction(
            connection,
            source_ref=authorization.ref,
            target=target,
            target_run_id=authorization.handoff_target_run_id,
        )
        if (
            target.ledger_ready_receipt_id
            != authorization.handoff_target_ledger_ready_receipt_id
        ):
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "The handoff target ledger receipt changed after authorization.",
                details={"authorization_id": authorization.authorization_id},
            )

    def _require_open_child_owner_in_transaction(
        self,
        connection: sqlite3.Connection,
        owner_run_id: RunId,
    ) -> LogicalWorkThreadRecord:
        thread = self._get_for_run_in_transaction(connection, owner_run_id)
        if thread is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_NOT_FOUND,
                "The child-work owner Run has no logical work thread.",
                details={"owner_run_id": owner_run_id},
            )
        if (
            thread.status
            in {LogicalWorkThreadStatus.CLOSING, LogicalWorkThreadStatus.RELEASED}
            or thread.release_requested
        ):
            raise self._state_error(
                thread,
                "A release-fenced, closing, or released work thread cannot gain child work.",
            )
        return thread

    def _register_child_work_in_transaction(
        self,
        connection: sqlite3.Connection,
        *,
        ref: LogicalWorkThreadRef,
        owner_run_id: RunId,
        kind: LogicalWorkThreadChildWorkKind,
        child_key: str,
        managed_run_id: RunId | None,
        initial_status: LogicalWorkThreadChildWorkStatus = (
            LogicalWorkThreadChildWorkStatus.REGISTERED
        ),
    ) -> LogicalWorkThreadChildWork:
        existing_row = connection.execute(
            """
            SELECT * FROM logical_work_thread_child_work
            WHERE thread_id = ? AND thread_generation = ?
              AND work_kind = ? AND child_key = ?
            """,
            (ref.thread_id, ref.generation, kind.value, child_key),
        ).fetchone()
        if existing_row is not None:
            existing = self._decode_child_work(existing_row)
            if (
                existing.owner_run_id != owner_run_id
                or existing.managed_run_id != managed_run_id
            ):
                raise HubRuntimeError(
                    HUB_WORK_THREAD_STATE_CONFLICT,
                    "A child work key is already owned by a different durable Run.",
                    details={"child_key": child_key},
                )
            return existing
        now = utc_now()
        child = LogicalWorkThreadChildWork(
            child_work_id=f"lwtchild_{uuid4().hex}",
            ref=ref,
            owner_run_id=owner_run_id,
            kind=kind,
            child_key=child_key,
            status=initial_status,
            managed_run_id=managed_run_id,
            registered_at=now,
            updated_at=now,
            terminal_at=(now if initial_status.terminal else None),
            revision=1,
        )
        connection.execute(
            """
            INSERT INTO logical_work_thread_child_work(
                child_work_id, thread_id, thread_generation, owner_run_id,
                work_kind, child_key, state, managed_run_id, registered_at,
                updated_at, terminal_at, revision
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            self._child_work_parameters(child),
        )
        return child

    def _get_child_work_by_owner_key_in_transaction(
        self,
        connection: sqlite3.Connection,
        *,
        owner_run_id: RunId,
        kind: LogicalWorkThreadChildWorkKind,
        child_key: str,
    ) -> LogicalWorkThreadChildWork | None:
        row = connection.execute(
            """
            SELECT * FROM logical_work_thread_child_work
            WHERE owner_run_id = ? AND work_kind = ? AND child_key = ?
            """,
            (owner_run_id, kind.value, child_key),
        ).fetchone()
        return self._decode_child_work(row) if row is not None else None

    def _update_child_work_in_transaction(
        self,
        connection: sqlite3.Connection,
        child: LogicalWorkThreadChildWork,
        *,
        status: LogicalWorkThreadChildWorkStatus,
    ) -> LogicalWorkThreadChildWork:
        if child.status == status:
            return child
        if child.status == LogicalWorkThreadChildWorkStatus.TERMINAL:
            raise HubRuntimeError(
                HUB_WORK_THREAD_STATE_CONFLICT,
                "A terminal child work record cannot be reopened.",
                details={"child_work_id": child.child_work_id},
            )
        if status not in {
            LogicalWorkThreadChildWorkStatus.ACTIVE,
            LogicalWorkThreadChildWorkStatus.TERMINAL,
        }:
            raise HubRuntimeError(
                HUB_WORK_THREAD_STATE_CONFLICT,
                "A child work record has an invalid lifecycle transition.",
                details={"child_work_id": child.child_work_id},
            )
        now = utc_now()
        updated = child.model_copy(
            update={
                "status": status,
                "updated_at": now,
                "terminal_at": now if status.terminal else None,
                "revision": child.revision + 1,
            }
        )
        cursor = connection.execute(
            """
            UPDATE logical_work_thread_child_work
            SET state = ?, updated_at = ?, terminal_at = ?, revision = ?
            WHERE child_work_id = ? AND revision = ?
            """,
            (
                updated.status.value,
                updated.updated_at.isoformat(),
                (
                    updated.terminal_at.isoformat()
                    if updated.terminal_at is not None
                    else None
                ),
                updated.revision,
                updated.child_work_id,
                child.revision,
            ),
        )
        if cursor.rowcount != 1:
            raise HubRuntimeError(
                HUB_WORK_THREAD_STATE_CONFLICT,
                "The child work record changed concurrently.",
                retryable=True,
                details={"child_work_id": child.child_work_id},
            )
        return updated

    def _ensure_bound_in_transaction(
        self,
        connection: sqlite3.Connection,
        run_id: RunId,
    ) -> LogicalWorkThreadRecord:
        existing = self._get_for_run_in_transaction(connection, run_id)
        if existing is not None:
            return existing
        now = utc_now()
        ref = LogicalWorkThreadRef(thread_id=new_logical_work_thread_id(), generation=1)
        record = LogicalWorkThreadRecord(
            ref=ref,
            status=LogicalWorkThreadStatus.THREAD_CREATING,
            creation_pending=True,
            created_by_run_id=run_id,
            revision=1,
            created_at=now,
            updated_at=now,
        )
        connection.execute(
            """
            INSERT INTO logical_work_threads(
                thread_id, thread_generation, state, creation_pending,
                release_requested, created_by_run_id, ledger_ready_receipt_id,
                ledger_ready_revision, ledger_destroy_receipt_id,
                ledger_destroy_revision, closing_fence, release_reason, revision, created_at, updated_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            self._thread_parameters(record),
        )
        connection.execute(
            """
            INSERT INTO logical_work_thread_runs(
                run_id, thread_id, thread_generation, binding_kind, bound_at
            ) VALUES(?, ?, ?, ?, ?)
            """,
            (
                run_id,
                ref.thread_id,
                ref.generation,
                "new_run",
                now.isoformat(),
            ),
        )
        return record

    def _get_for_run_in_transaction(
        self,
        connection: sqlite3.Connection,
        run_id: RunId,
    ) -> LogicalWorkThreadRecord | None:
        row = connection.execute(
            """
            SELECT thread.*
            FROM logical_work_thread_runs AS link
            JOIN logical_work_threads AS thread
              ON thread.thread_id = link.thread_id
             AND thread.thread_generation = link.thread_generation
            WHERE link.run_id = ?
            """,
            (run_id,),
        ).fetchone()
        return self._decode_thread(row) if row is not None else None

    def _get_in_transaction(
        self,
        connection: sqlite3.Connection,
        ref: LogicalWorkThreadRef,
    ) -> LogicalWorkThreadRecord:
        row = connection.execute(
            """
            SELECT * FROM logical_work_threads
            WHERE thread_id = ? AND thread_generation = ?
            """,
            (ref.thread_id, ref.generation),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_NOT_FOUND,
                "The logical work thread was not found.",
                details=ref.model_dump(mode="json"),
            )
        return self._decode_thread(row)

    def _ensure_outbox_in_transaction(
        self,
        connection: sqlite3.Connection,
        thread: LogicalWorkThreadRecord,
        operation: LedgerLifecycleOperation,
        *,
        expected_ledger_revision: int | None = None,
        fencing_token: str | None = None,
        terminal_kind: LogicalWorkThreadTerminalKind | None = None,
        terminal_proof_id: str | None = None,
        terminal_proof_receipt_id: str | None = None,
        terminal_proof_source_run_id: RunId | None = None,
    ) -> LedgerLifecycleOutbox:
        row = connection.execute(
            """
            SELECT * FROM logical_work_thread_outbox
            WHERE thread_id = ? AND thread_generation = ? AND operation = ?
            """,
            (
                thread.ref.thread_id,
                thread.ref.generation,
                operation.value,
            ),
        ).fetchone()
        if row is not None:
            existing = self._decode_outbox(row)
            if operation == LedgerLifecycleOperation.DESTROY and (
                existing.expected_ledger_revision != expected_ledger_revision
                or existing.fencing_token != fencing_token
                or existing.terminal_kind != terminal_kind
                or existing.terminal_proof_id != terminal_proof_id
                or existing.terminal_proof_receipt_id
                != terminal_proof_receipt_id
                or existing.terminal_proof_source_run_id
                != terminal_proof_source_run_id
            ):
                raise HubRuntimeError(
                    HUB_WORK_THREAD_STATE_CONFLICT,
                    "A destroy replay changed its immutable closing command.",
                    details={"outbox_id": existing.outbox_id},
                )
            return existing
        now = utc_now()
        outbox = LedgerLifecycleOutbox(
            outbox_id=f"lwo_{uuid4().hex}",
            ref=thread.ref,
            operation=operation,
            source_run_id=(
                terminal_proof_source_run_id
                if operation == LedgerLifecycleOperation.DESTROY
                and terminal_proof_source_run_id is not None
                else thread.created_by_run_id
            ),
            idempotency_key=(
                f"logical-work-thread:{thread.ref.thread_id}:"
                f"{thread.ref.generation}:{operation.value}"
            ),
            expected_ledger_revision=expected_ledger_revision,
            fencing_token=fencing_token,
            terminal_kind=terminal_kind,
            terminal_proof_id=terminal_proof_id,
            terminal_proof_receipt_id=terminal_proof_receipt_id,
            terminal_proof_source_run_id=terminal_proof_source_run_id,
            created_at=now,
            updated_at=now,
        )
        connection.execute(
            """
            INSERT INTO logical_work_thread_outbox(
                outbox_id, thread_id, thread_generation, operation, source_run_id,
                idempotency_key, status, delivery_attempt_count, last_delivery_error,
                receipt_id, expected_ledger_revision, fencing_token, terminal_kind,
                terminal_proof_id, terminal_proof_receipt_id,
                terminal_proof_source_run_id, created_at, updated_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            self._outbox_parameters(outbox),
        )
        return outbox

    def _get_outbox_in_transaction(
        self,
        connection: sqlite3.Connection,
        ref: LogicalWorkThreadRef,
        operation: LedgerLifecycleOperation,
    ) -> LedgerLifecycleOutbox:
        row = connection.execute(
            """
            SELECT * FROM logical_work_thread_outbox
            WHERE thread_id = ? AND thread_generation = ? AND operation = ?
            """,
            (ref.thread_id, ref.generation, operation.value),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_STATE_DATABASE_FAILED,
                "The logical work-thread outbox command was not found.",
                details={**ref.model_dump(mode="json"), "operation": operation.value},
            )
        return self._decode_outbox(row)

    def _get_outbox_by_id_in_transaction(
        self,
        connection: sqlite3.Connection,
        outbox_id: str,
    ) -> LedgerLifecycleOutbox:
        row = connection.execute(
            "SELECT * FROM logical_work_thread_outbox WHERE outbox_id = ?",
            (outbox_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_STATE_CONFLICT,
                "The ledger receipt did not match a durable M01 outbox command.",
                details={"outbox_id": outbox_id},
            )
        return self._decode_outbox(row)

    def _acknowledge_outbox_in_transaction(
        self,
        connection: sqlite3.Connection,
        outbox: LedgerLifecycleOutbox,
        receipt_id: str,
    ) -> None:
        if outbox.status == LedgerLifecycleOutboxStatus.ACKNOWLEDGED:
            if outbox.receipt_id != receipt_id:
                raise HubRuntimeError(
                    HUB_WORK_THREAD_STATE_CONFLICT,
                    "The outbox command already has a different receipt.",
                    details={"outbox_id": outbox.outbox_id},
                )
            return
        connection.execute(
            """
            UPDATE logical_work_thread_outbox
            SET status = ?, receipt_id = ?, last_delivery_error = NULL, updated_at = ?
            WHERE outbox_id = ?
            """,
            (
                LedgerLifecycleOutboxStatus.ACKNOWLEDGED.value,
                receipt_id,
                utc_now().isoformat(),
                outbox.outbox_id,
            ),
        )

    def _update_thread_in_transaction(
        self,
        connection: sqlite3.Connection,
        thread: LogicalWorkThreadRecord,
        *,
        status: LogicalWorkThreadStatus,
        creation_pending: bool | None = None,
        release_requested: bool | None = None,
        ledger_ready_receipt_id: str | None = None,
        ledger_ready_revision: int | None = None,
        ledger_destroy_receipt_id: str | None = None,
        ledger_destroy_revision: int | None = None,
        closing_fence: str | None = None,
        release_reason: str | None = None,
    ) -> LogicalWorkThreadRecord:
        if (
            closing_fence is not None
            and thread.closing_fence is not None
            and closing_fence != thread.closing_fence
        ):
            raise self._state_error(
                thread,
                "A logical work thread closing fence is immutable.",
            )
        now = utc_now()
        updated = thread.model_copy(
            update={
                "status": status,
                "creation_pending": (
                    thread.creation_pending
                    if creation_pending is None
                    else creation_pending
                ),
                "release_requested": (
                    thread.release_requested
                    if release_requested is None
                    else release_requested
                ),
                "ledger_ready_receipt_id": (
                    thread.ledger_ready_receipt_id
                    if ledger_ready_receipt_id is None
                    else ledger_ready_receipt_id
                ),
                "ledger_ready_revision": (
                    thread.ledger_ready_revision
                    if ledger_ready_revision is None
                    else ledger_ready_revision
                ),
                "ledger_destroy_receipt_id": (
                    thread.ledger_destroy_receipt_id
                    if ledger_destroy_receipt_id is None
                    else ledger_destroy_receipt_id
                ),
                "ledger_destroy_revision": (
                    thread.ledger_destroy_revision
                    if ledger_destroy_revision is None
                    else ledger_destroy_revision
                ),
                "closing_fence": (
                    thread.closing_fence
                    if closing_fence is None
                    else closing_fence
                ),
                "release_reason": (
                    thread.release_reason
                    if release_reason is None
                    else release_reason
                ),
                "revision": thread.revision + 1,
                "updated_at": now,
            }
        )
        cursor = connection.execute(
            """
            UPDATE logical_work_threads
            SET state = ?, creation_pending = ?, release_requested = ?,
                ledger_ready_receipt_id = ?, ledger_ready_revision = ?,
                ledger_destroy_receipt_id = ?, ledger_destroy_revision = ?,
                closing_fence = ?, release_reason = ?, revision = ?, updated_at = ?
            WHERE thread_id = ? AND thread_generation = ? AND revision = ?
            """,
            (
                updated.status.value,
                int(updated.creation_pending),
                int(updated.release_requested),
                updated.ledger_ready_receipt_id,
                updated.ledger_ready_revision,
                updated.ledger_destroy_receipt_id,
                updated.ledger_destroy_revision,
                updated.closing_fence,
                updated.release_reason,
                updated.revision,
                updated.updated_at.isoformat(),
                updated.ref.thread_id,
                updated.ref.generation,
                thread.revision,
            ),
        )
        if cursor.rowcount != 1:
            raise HubRuntimeError(
                HUB_WORK_THREAD_STATE_CONFLICT,
                "The logical work thread changed concurrently.",
                retryable=True,
                details=thread.ref.model_dump(mode="json"),
            )
        return updated

    @staticmethod
    def _validate_outbox_receipt(
        outbox: LedgerLifecycleOutbox,
        ref: LogicalWorkThreadRef,
        operation: LedgerLifecycleOperation,
        receipt_id: str,
    ) -> None:
        if (
            outbox.ref != ref
            or outbox.operation != operation
            or (
                outbox.status == LedgerLifecycleOutboxStatus.ACKNOWLEDGED
                and outbox.receipt_id != receipt_id
            )
        ):
            raise HubRuntimeError(
                HUB_WORK_THREAD_STATE_CONFLICT,
                "The ledger receipt did not fully match the M01 thread command.",
                details={"outbox_id": outbox.outbox_id},
            )

    @staticmethod
    def _bound_run_ids_in_transaction(
        connection: sqlite3.Connection,
        ref: LogicalWorkThreadRef,
    ) -> tuple[RunId, ...]:
        rows = connection.execute(
            """
            SELECT run_id FROM logical_work_thread_runs
            WHERE thread_id = ? AND thread_generation = ?
            ORDER BY bound_at, run_id
            """,
            (ref.thread_id, ref.generation),
        ).fetchall()
        return tuple(str(row["run_id"]) for row in rows)

    def _child_work_blockers_in_transaction(
        self,
        connection: sqlite3.Connection,
        ref: LogicalWorkThreadRef,
        bound_run_ids: tuple[RunId, ...] | set[RunId],
    ) -> tuple[str, ...]:
        bound = set(bound_run_ids)
        rows = connection.execute(
            """
            SELECT * FROM logical_work_thread_child_work
            WHERE thread_id = ? AND thread_generation = ? AND state != ?
            ORDER BY registered_at, child_work_id
            """,
            (
                ref.thread_id,
                ref.generation,
                LogicalWorkThreadChildWorkStatus.TERMINAL.value,
            ),
        ).fetchall()
        blockers: list[str] = []
        for row in rows:
            child = self._decode_child_work(row)
            if child.owner_run_id not in bound:
                blockers.append(
                    f"child_work_owner_binding_mismatch:{child.child_work_id}"
                )
                continue
            if child.kind == LogicalWorkThreadChildWorkKind.MANAGED_RUN:
                run = connection.execute(
                    "SELECT status FROM runs WHERE run_id = ?",
                    (child.managed_run_id,),
                ).fetchone()
                if run is not None and str(run["status"]) in _TERMINAL_RUN_STATUSES:
                    self._update_child_work_in_transaction(
                        connection,
                        child,
                        status=LogicalWorkThreadChildWorkStatus.TERMINAL,
                    )
                    continue
                run_status = str(run["status"]) if run is not None else "missing"
                blockers.append(
                    f"managed_child_run:{child.managed_run_id}:{run_status}"
                )
                continue
            blockers.append(
                f"workbench_callback:{child.child_key}:{child.status.value}"
            )
        return tuple(sorted(set(blockers)))

    @staticmethod
    def _all_bound_runs_terminal_in_transaction(
        connection: sqlite3.Connection,
        ref: LogicalWorkThreadRef,
    ) -> bool:
        placeholders = ", ".join("?" for _ in _TERMINAL_RUN_STATUSES)
        row = connection.execute(
            f"""
            SELECT COUNT(*) AS count
            FROM logical_work_thread_runs AS link
            JOIN runs ON runs.run_id = link.run_id
            WHERE link.thread_id = ?
              AND link.thread_generation = ?
              AND runs.status NOT IN ({placeholders})
            """,
            (ref.thread_id, ref.generation, *_TERMINAL_RUN_STATUSES),
        ).fetchone()
        return row is not None and int(row["count"]) == 0

    def _get_terminal_proof_in_transaction(
        self,
        connection: sqlite3.Connection,
        proof_id: str,
    ) -> LogicalWorkThreadTerminalProof:
        row = connection.execute(
            """
            SELECT * FROM logical_work_thread_terminal_proofs
            WHERE proof_id = ?
            """,
            (proof_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "The release request has no durable host terminal proof.",
                details={"proof_id": proof_id},
            )
        return self._decode_terminal_proof(row)

    def _pending_terminal_proof_in_transaction(
        self,
        connection: sqlite3.Connection,
        ref: LogicalWorkThreadRef,
    ) -> LogicalWorkThreadTerminalProof | None:
        row = connection.execute(
            """
            SELECT * FROM logical_work_thread_terminal_proofs
            WHERE thread_id = ? AND thread_generation = ?
              AND release_requested_at IS NOT NULL
            """,
            (ref.thread_id, ref.generation),
        ).fetchone()
        return None if row is None else self._decode_terminal_proof(row)

    def _validate_terminal_proof_in_transaction(
        self,
        connection: sqlite3.Connection,
        proof: LogicalWorkThreadTerminalProof,
    ) -> None:
        source = connection.execute(
            """
            SELECT runs.status
            FROM logical_work_thread_runs AS link
            JOIN runs ON runs.run_id = link.run_id
            WHERE link.thread_id = ?
              AND link.thread_generation = ?
              AND link.run_id = ?
            """,
            (
                proof.ref.thread_id,
                proof.ref.generation,
                proof.source_run_id,
            ),
        ).fetchone()
        if source is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "A terminal proof source Run must be bound to its logical work thread.",
                details={
                    **proof.ref.model_dump(mode="json"),
                    "proof_id": proof.proof_id,
                    "source_run_id": proof.source_run_id,
                },
            )
        source_status = str(source["status"])
        expected_statuses = {
            LogicalWorkThreadTerminalKind.GOAL_COMPLETED: {"completed"},
            LogicalWorkThreadTerminalKind.AUTHORIZED_CANCELLATION: {"cancelled"},
            LogicalWorkThreadTerminalKind.HANDOFF_COMPLETED: set(
                _TERMINAL_RUN_STATUSES
            ),
        }[proof.terminal_kind]
        if source_status not in expected_statuses:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "The host terminal proof does not match its source Run terminal state.",
                details={
                    "proof_id": proof.proof_id,
                    "source_run_id": proof.source_run_id,
                    "source_status": source_status,
                    "terminal_kind": proof.terminal_kind.value,
                },
            )
        if proof.terminal_kind != LogicalWorkThreadTerminalKind.HANDOFF_COMPLETED:
            return
        if proof.handoff_target_ref is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "A handoff terminal proof is missing its target work thread.",
                details={"proof_id": proof.proof_id},
            )
        target = self._get_in_transaction(connection, proof.handoff_target_ref)
        if target.status not in {
            LogicalWorkThreadStatus.READY,
            LogicalWorkThreadStatus.ACTIVE,
        } or target.ledger_ready_receipt_id is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "A handoff target must remain ledger-ready or active before release.",
                retryable=True,
                details={
                    "proof_id": proof.proof_id,
                    "target_status": target.status.value,
                },
            )

    @staticmethod
    def _has_any_outbox_in_transaction(
        connection: sqlite3.Connection,
        ref: LogicalWorkThreadRef,
    ) -> bool:
        row = connection.execute(
            """
            SELECT 1 FROM logical_work_thread_outbox
            WHERE thread_id = ? AND thread_generation = ?
            LIMIT 1
            """,
            (ref.thread_id, ref.generation),
        ).fetchone()
        return row is not None

    @staticmethod
    def _thread_parameters(record: LogicalWorkThreadRecord) -> tuple[object, ...]:
        return (
            record.ref.thread_id,
            record.ref.generation,
            record.status.value,
            int(record.creation_pending),
            int(record.release_requested),
            record.created_by_run_id,
            record.ledger_ready_receipt_id,
            record.ledger_ready_revision,
            record.ledger_destroy_receipt_id,
            record.ledger_destroy_revision,
            record.closing_fence,
            record.release_reason,
            record.revision,
            record.created_at.isoformat(),
            record.updated_at.isoformat(),
        )

    @staticmethod
    def _outbox_parameters(outbox: LedgerLifecycleOutbox) -> tuple[object, ...]:
        return (
            outbox.outbox_id,
            outbox.ref.thread_id,
            outbox.ref.generation,
            outbox.operation.value,
            outbox.source_run_id,
            outbox.idempotency_key,
            outbox.status.value,
            outbox.delivery_attempt_count,
            outbox.last_delivery_error,
            outbox.receipt_id,
            outbox.expected_ledger_revision,
            outbox.fencing_token,
            (
                outbox.terminal_kind.value
                if outbox.terminal_kind is not None
                else None
            ),
            outbox.terminal_proof_id,
            outbox.terminal_proof_receipt_id,
            outbox.terminal_proof_source_run_id,
            outbox.created_at.isoformat(),
            outbox.updated_at.isoformat(),
        )

    @staticmethod
    def _terminal_proof_parameters(
        proof: LogicalWorkThreadTerminalProof,
    ) -> tuple[object, ...]:
        return (
            proof.proof_id,
            proof.ref.thread_id,
            proof.ref.generation,
            proof.source_run_id,
            proof.terminal_kind.value,
            proof.host_receipt_id,
            (
                proof.handoff_target_ref.thread_id
                if proof.handoff_target_ref is not None
                else None
            ),
            (
                proof.handoff_target_ref.generation
                if proof.handoff_target_ref is not None
                else None
            ),
            proof.handoff_acceptance_receipt_id,
            proof.issued_at.isoformat(),
        )

    @staticmethod
    def _terminal_authorization_parameters(
        authorization: LogicalWorkThreadTerminalAuthorization,
    ) -> tuple[object, ...]:
        return (
            authorization.authorization_id,
            authorization.ref.thread_id,
            authorization.ref.generation,
            authorization.source_run_id,
            authorization.source_run_status,
            authorization.source_run_revision,
            authorization.terminal_kind.value,
            authorization.host_receipt_id,
            authorization.cancellation_reason,
            (
                authorization.handoff_target_ref.thread_id
                if authorization.handoff_target_ref is not None
                else None
            ),
            (
                authorization.handoff_target_ref.generation
                if authorization.handoff_target_ref is not None
                else None
            ),
            authorization.handoff_target_run_id,
            authorization.handoff_target_ledger_ready_receipt_id,
            authorization.handoff_acceptance_receipt_id,
            authorization.issued_at.isoformat(),
        )

    @staticmethod
    def _child_work_parameters(
        child: LogicalWorkThreadChildWork,
    ) -> tuple[object, ...]:
        return (
            child.child_work_id,
            child.ref.thread_id,
            child.ref.generation,
            child.owner_run_id,
            child.kind.value,
            child.child_key,
            child.status.value,
            child.managed_run_id,
            child.registered_at.isoformat(),
            child.updated_at.isoformat(),
            child.terminal_at.isoformat() if child.terminal_at is not None else None,
            child.revision,
        )

    @staticmethod
    def _decode_thread(row: sqlite3.Row) -> LogicalWorkThreadRecord:
        return LogicalWorkThreadRecord(
            ref=LogicalWorkThreadRef(
                thread_id=str(row["thread_id"]),
                generation=int(row["thread_generation"]),
            ),
            status=LogicalWorkThreadStatus(str(row["state"])),
            creation_pending=bool(row["creation_pending"]),
            release_requested=bool(row["release_requested"]),
            created_by_run_id=str(row["created_by_run_id"]),
            ledger_ready_receipt_id=row["ledger_ready_receipt_id"],
            ledger_ready_revision=row["ledger_ready_revision"],
            ledger_destroy_receipt_id=row["ledger_destroy_receipt_id"],
            ledger_destroy_revision=row["ledger_destroy_revision"],
            closing_fence=row["closing_fence"],
            release_reason=row["release_reason"],
            revision=int(row["revision"]),
            created_at=datetime.fromisoformat(str(row["created_at"])),
            updated_at=datetime.fromisoformat(str(row["updated_at"])),
        )

    @staticmethod
    def _decode_terminal_proof(
        row: sqlite3.Row,
    ) -> LogicalWorkThreadTerminalProof:
        target_ref = (
            LogicalWorkThreadRef(
                thread_id=str(row["handoff_target_thread_id"]),
                generation=int(row["handoff_target_generation"]),
            )
            if row["handoff_target_thread_id"] is not None
            else None
        )
        return LogicalWorkThreadTerminalProof(
            proof_id=str(row["proof_id"]),
            ref=LogicalWorkThreadRef(
                thread_id=str(row["thread_id"]),
                generation=int(row["thread_generation"]),
            ),
            source_run_id=str(row["source_run_id"]),
            terminal_kind=LogicalWorkThreadTerminalKind(str(row["terminal_kind"])),
            host_receipt_id=str(row["host_receipt_id"]),
            handoff_target_ref=target_ref,
            handoff_acceptance_receipt_id=row["handoff_acceptance_receipt_id"],
            issued_at=datetime.fromisoformat(str(row["issued_at"])),
        )

    @staticmethod
    def _decode_terminal_authorization(
        row: sqlite3.Row,
    ) -> LogicalWorkThreadTerminalAuthorization:
        target_ref = (
            LogicalWorkThreadRef(
                thread_id=str(row["handoff_target_thread_id"]),
                generation=int(row["handoff_target_generation"]),
            )
            if row["handoff_target_thread_id"] is not None
            else None
        )
        return LogicalWorkThreadTerminalAuthorization(
            authorization_id=str(row["authorization_id"]),
            ref=LogicalWorkThreadRef(
                thread_id=str(row["thread_id"]),
                generation=int(row["thread_generation"]),
            ),
            source_run_id=str(row["source_run_id"]),
            source_run_status=str(row["source_run_status"]),
            source_run_revision=int(row["source_run_revision"]),
            terminal_kind=LogicalWorkThreadTerminalKind(str(row["terminal_kind"])),
            host_receipt_id=str(row["host_receipt_id"]),
            cancellation_reason=row["cancellation_reason"],
            handoff_target_ref=target_ref,
            handoff_target_run_id=row["handoff_target_run_id"],
            handoff_target_ledger_ready_receipt_id=(
                row["handoff_target_ledger_ready_receipt_id"]
            ),
            handoff_acceptance_receipt_id=row["handoff_acceptance_receipt_id"],
            proof_id=row["proof_id"],
            issued_at=datetime.fromisoformat(str(row["issued_at"])),
            consumed_at=(
                datetime.fromisoformat(str(row["consumed_at"]))
                if row["consumed_at"] is not None
                else None
            ),
        )

    @staticmethod
    def _decode_child_work(row: sqlite3.Row) -> LogicalWorkThreadChildWork:
        return LogicalWorkThreadChildWork(
            child_work_id=str(row["child_work_id"]),
            ref=LogicalWorkThreadRef(
                thread_id=str(row["thread_id"]),
                generation=int(row["thread_generation"]),
            ),
            owner_run_id=str(row["owner_run_id"]),
            kind=LogicalWorkThreadChildWorkKind(str(row["work_kind"])),
            child_key=str(row["child_key"]),
            status=LogicalWorkThreadChildWorkStatus(str(row["state"])),
            managed_run_id=(
                str(row["managed_run_id"])
                if row["managed_run_id"] is not None
                else None
            ),
            registered_at=datetime.fromisoformat(str(row["registered_at"])),
            updated_at=datetime.fromisoformat(str(row["updated_at"])),
            terminal_at=(
                datetime.fromisoformat(str(row["terminal_at"]))
                if row["terminal_at"] is not None
                else None
            ),
            revision=int(row["revision"]),
        )

    @staticmethod
    def _decode_outbox(row: sqlite3.Row) -> LedgerLifecycleOutbox:
        return LedgerLifecycleOutbox(
            outbox_id=str(row["outbox_id"]),
            ref=LogicalWorkThreadRef(
                thread_id=str(row["thread_id"]),
                generation=int(row["thread_generation"]),
            ),
            operation=LedgerLifecycleOperation(str(row["operation"])),
            source_run_id=str(row["source_run_id"]),
            idempotency_key=str(row["idempotency_key"]),
            status=LedgerLifecycleOutboxStatus(str(row["status"])),
            delivery_attempt_count=int(row["delivery_attempt_count"]),
            last_delivery_error=row["last_delivery_error"],
            receipt_id=row["receipt_id"],
            expected_ledger_revision=row["expected_ledger_revision"],
            fencing_token=row["fencing_token"],
            terminal_kind=(
                LogicalWorkThreadTerminalKind(str(row["terminal_kind"]))
                if row["terminal_kind"] is not None
                else None
            ),
            terminal_proof_id=row["terminal_proof_id"],
            terminal_proof_receipt_id=row["terminal_proof_receipt_id"],
            terminal_proof_source_run_id=row["terminal_proof_source_run_id"],
            created_at=datetime.fromisoformat(str(row["created_at"])),
            updated_at=datetime.fromisoformat(str(row["updated_at"])),
        )

    @staticmethod
    def _state_error(
        thread: LogicalWorkThreadRecord,
        message: str,
    ) -> HubRuntimeError:
        return HubRuntimeError(
            HUB_WORK_THREAD_STATE_CONFLICT,
            message,
            retryable=thread.status != LogicalWorkThreadStatus.RELEASED,
            details={
                **thread.ref.model_dump(mode="json"),
                "state": thread.status.value,
            },
        )
