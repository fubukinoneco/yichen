from __future__ import annotations

from datetime import datetime

from ..contracts import (
    LedgerDestroyReceipt,
    LedgerLifecycleOperation,
    LedgerLifecycleOutbox,
    LedgerReadyReceipt,
    LogicalWorkThreadRef,
)
from .notebook_v3 import SQLiteNotebookV3Repository, ThreadLedgerRef


class NotebookThreadLedgerAdapter:
    """M01 lifecycle port backed by the M02 Notebook thread ledger."""

    def __init__(self, repository: SQLiteNotebookV3Repository) -> None:
        self._repository = repository

    def create_logical_work_thread(
        self,
        command: LedgerLifecycleOutbox,
    ) -> LedgerReadyReceipt | None:
        if command.operation != LedgerLifecycleOperation.CREATE:
            raise ValueError("notebook.thread_ledger_create_operation_required")
        internal = self._repository.ensure_thread_container(
            outbox_id=command.outbox_id,
            thread_ref=_to_notebook_ref(command.ref),
            idempotency_key=command.idempotency_key,
            source_run_id=str(command.source_run_id),
        )
        return LedgerReadyReceipt(
            outbox_id=command.outbox_id,
            ref=command.ref,
            receipt_id=f"notebook-ready:{internal.outbox_id}:{internal.container_revision}",
            ledger_revision=internal.container_revision,
            accepted_at=datetime.fromisoformat(internal.created_at),
        )

    def destroy_logical_work_thread(
        self,
        command: LedgerLifecycleOutbox,
    ) -> LedgerDestroyReceipt | None:
        if command.operation != LedgerLifecycleOperation.DESTROY:
            raise ValueError("notebook.thread_ledger_destroy_operation_required")
        if (
            command.expected_ledger_revision is None
            or command.fencing_token is None
            or command.terminal_kind is None
            or command.terminal_proof_id is None
            or command.terminal_proof_receipt_id is None
            or command.terminal_proof_source_run_id is None
        ):
            raise ValueError("notebook.thread_ledger_destroy_proof_incomplete")

        ref = _to_notebook_ref(command.ref)
        closing_revision = command.expected_ledger_revision + 1
        try:
            closing_revision = self._repository.begin_closing(
                ref,
                expected_revision=command.expected_ledger_revision,
            )
        except RuntimeError as exc:
            # A crash may happen after the tombstone commits but before M01 consumes
            # its receipt. The immutable destroy operation below is the authority
            # for distinguishing that replay from a missing live container.
            if str(exc) != "notebook.thread_ledger_generation_destroyed":
                raise

        internal = self._repository.destroy_thread_container(
            outbox_id=command.outbox_id,
            thread_ref=ref,
            idempotency_key=command.idempotency_key,
            expected_revision=closing_revision,
            fencing_token=command.fencing_token,
            terminal_kind=command.terminal_kind.value,
            terminal_proof_id=command.terminal_proof_id,
            terminal_proof_receipt_id=command.terminal_proof_receipt_id,
        )
        return LedgerDestroyReceipt(
            outbox_id=command.outbox_id,
            ref=command.ref,
            receipt_id=f"notebook-destroy:{internal.receipt_sha256}",
            ledger_revision=closing_revision,
            ledger_empty=internal.ledger_empty,
            fencing_token=command.fencing_token,
            terminal_kind=command.terminal_kind,
            terminal_proof_id=command.terminal_proof_id,
            terminal_proof_receipt_id=command.terminal_proof_receipt_id,
            terminal_proof_source_run_id=command.terminal_proof_source_run_id,
            destroyed_at=datetime.fromisoformat(internal.destroyed_at),
        )

    def release_ready_revision(
        self,
        ref: LogicalWorkThreadRef,
    ) -> int | None:
        return self._repository.release_ready_revision(_to_notebook_ref(ref))

    def has_active_tasks(self, ref: LogicalWorkThreadRef) -> bool:
        return bool(self._repository.list_tasks(_to_notebook_ref(ref)))

    def receipt_prerequisite_state(
        self,
        prerequisite_kind: str,
        ref: LogicalWorkThreadRef | None,
    ) -> bool | None:
        if prerequisite_kind != "ledger_task":
            return None
        return ref is not None and self.has_active_tasks(ref)


def _to_notebook_ref(ref: LogicalWorkThreadRef) -> ThreadLedgerRef:
    return ThreadLedgerRef(
        logical_work_thread_id=str(ref.thread_id),
        thread_work_generation=ref.generation,
    )
