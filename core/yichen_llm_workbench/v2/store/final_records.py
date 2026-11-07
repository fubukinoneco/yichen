from __future__ import annotations

import hashlib
import shutil
from contextlib import ExitStack, contextmanager
from datetime import datetime, timedelta
from pathlib import Path
from typing import Literal

from pydantic import Field, model_validator

from ..contracts import (
    AgentLogicalState,
    AgentSessionState,
    ArtifactRef,
    BudgetVector,
    ChildAssignment,
    ChildDeliveryState,
    ChildResourceState,
    ChildResultRecord,
    CleanupCompletion,
    CleanupContinuation,
    CleanupContinuationState,
    CleanupReceipt,
    CleanupReceiptDisposition,
    CleanupTargetKind,
    ErrorEnvelope,
    FinalLedgerRecord,
    RequiredTrue,
    TaskLifecycleState,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
)
from ..children import ChildBudgetReservation, ChildRuntimeCleanupReceipt
from ..identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN
from ..identity_contracts import NameLeaseReleaseReason, NameLeaseState
from ..timing_diagnostics import record_timeline_event
from ..measurements import FRAMEWORK_BUDGET_DIMENSIONS
from .records import (
    ChildResultLedgerEvidence,
    STORE_SCHEMA_VERSION,
    RetainedHistoryInventory,
    RetainedTaskHistoryManifest,
    TaskLedgerSeal,
)
from .auxiliary_cleanup import (
    AUXILIARY_ROOT_ORDER,
    AuxiliaryCleanupConflictError,
    AuxiliaryCleanupCorruptionError,
    AuxiliaryCleanupError,
    AuxiliaryCleanupManifest,
    AuxiliaryCleanupReceipt,
    AuxiliaryRootKind,
    _AuxiliaryStoreCleanup,
)
from .store import (
    FaultInjector,
    LedgerConflictError,
    StoreError,
    StoreUnavailableError,
    TaskExecutionStore,
    _PinnedDirectoryAuthority,
    _PinnedRegularFileAuthority,
    _StartupAuthorityGate,
    _WriterFileLock,
    _atomic_write_bytes,
    _atomic_write_bytes_if_changed,
    _canonical_data_root,
    _fsync_directory,
    _now_ms,
    _read_pinned_regular_file,
    _retained_history_data_root,
)


_MAX_FINAL_RECORD_BYTES = 64 * 1024 * 1024
_MAX_FINAL_AUXILIARY_RECORD_BYTES = 8 * 1024 * 1024


class FinalLedgerStoreError(StoreError):
    code = "llm.workbench.v2.final_ledger_store_error"


class FinalLedgerConflictError(FinalLedgerStoreError):
    code = "llm.workbench.v2.final_ledger_conflict"


class FinalLedgerCorruptionError(FinalLedgerStoreError):
    code = "llm.workbench.v2.final_ledger_corrupt"


class FinalizationRecoveryItem(WorkbenchV2Contract):
    final_record_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    live_state_present: bool
    cleanup_continuation: CleanupContinuation


class FinalLedgerCandidate(WorkbenchV2Contract):
    """Durable, immutable terminal intent prepared before any live-state release."""

    schema_version: Literal["2.0"] = STORE_SCHEMA_VERSION
    candidate_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    final_record_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    canonical_data_root_sha256: str = Field(pattern=SHA256_PATTERN)
    source_head_sequence: int = Field(ge=1)
    source_head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    source_generation: int = Field(ge=1)
    finalization_guard_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    authority_heads_sha256: str = Field(pattern=SHA256_PATTERN)
    terminal_command_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    record: FinalLedgerRecord
    record_sha256: str = Field(pattern=SHA256_PATTERN)
    prepared_at_unix_ms: int = Field(ge=0)
    prepared_by_controller: RequiredTrue
    candidate_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_candidate(self) -> "FinalLedgerCandidate":
        if (
            self.record.task_execution_id != self.task_execution_id
            or self.record.final_record_id != self.final_record_id
            or self.record.last_ledger_sequence != self.source_head_sequence + 1
            or canonical_sha256(self.record) != self.record_sha256
            or self.prepared_at_unix_ms > self.record.finalized_at_unix_ms
        ):
            raise ValueError("FinalLedger candidate identity or source fence is invalid")
        unsigned = self.model_dump(mode="json", exclude={"candidate_sha256"})
        if canonical_sha256(unsigned) != self.candidate_sha256:
            raise ValueError("FinalLedger candidate digest does not match")
        return self


class MainNameReleaseEvidence(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    final_record_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    final_record_sha256: str = Field(pattern=SHA256_PATTERN)
    cleanup_continuation_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    cleanup_last_sequence: int = Field(ge=1)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    agent_authority_namespace: str = Field(min_length=1, max_length=192)
    name_lease_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)


class PostFinalChildResultRecord(WorkbenchV2Contract):
    """Finite Child settlement evidence; never a mutable second Main ledger."""

    schema_version: Literal["2.0"] = STORE_SCHEMA_VERSION
    final_record_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    final_record_sha256: str = Field(pattern=SHA256_PATTERN)
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    assignment_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    source_report_sha256: str = Field(pattern=SHA256_PATTERN)
    source_assignment_sha256: str = Field(pattern=SHA256_PATTERN)
    terminal_assignment: ChildAssignment
    child_result: ChildResultRecord
    runtime_cleanup: ChildRuntimeCleanupReceipt
    budget_reservation: ChildBudgetReservation
    budget_consumed: BudgetVector
    budget_released_unused: BudgetVector
    budget_retained_liability: BudgetVector
    budget_settlement_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    responsibility_receipt_refs: tuple[str, ...] = Field(
        default=(), max_length=512
    )
    journal_sequence: int = Field(ge=1)
    committed_at_unix_ms: int = Field(ge=0)
    record_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_settlement(self) -> "PostFinalChildResultRecord":
        assignment = self.terminal_assignment
        result = self.child_result
        cleanup = self.runtime_cleanup
        reservation = self.budget_reservation
        if (
            assignment.assignment_id != self.assignment_id
            or assignment.task_execution_id != self.task_execution_id
            or result.assignment_id != self.assignment_id
            or result.task_execution_id != self.task_execution_id
            or cleanup.assignment_id != self.assignment_id
            or cleanup.task_execution_id != self.task_execution_id
            or reservation.assignment_id != self.assignment_id
            or reservation.task_execution_id != self.task_execution_id
            or assignment.budget_grant_id != reservation.reservation_id
            or result.committed_sequence != self.journal_sequence
            or result.committed_at_unix_ms != self.committed_at_unix_ms
            or assignment.child_result_record_id != result.child_result_record_id
            or assignment.resource_state is not ChildResourceState.RELEASED
            or assignment.delivery_state is not ChildDeliveryState.NOTIFIED
            or assignment.current_session_id is not None
            or not cleanup.runtime_absent
        ):
            raise ValueError("post-final Child settlement identity is inconsistent")
        result.validate_against_assignment(assignment=assignment)
        for dimension in FRAMEWORK_BUDGET_DIMENSIONS:
            granted = getattr(reservation.granted, dimension)
            consumed = getattr(self.budget_consumed, dimension)
            released = getattr(self.budget_released_unused, dimension)
            retained = getattr(self.budget_retained_liability, dimension)
            if consumed + released + retained != granted:
                raise ValueError("post-final Child budget does not conserve its grant")
        if self.budget_consumed != BudgetVector(
            **{
                dimension: getattr(result.budget_consumed, dimension)
                for dimension in FRAMEWORK_BUDGET_DIMENSIONS
            }
        ):
            raise ValueError("post-final Child budget differs from its result")
        if self.responsibility_receipt_refs != tuple(
            sorted(set(self.responsibility_receipt_refs))
        ):
            raise ValueError("post-final responsibility receipts must be unique")
        if not self.budget_retained_liability.is_zero() and not self.responsibility_receipt_refs:
            raise ValueError("retained Child budget liability requires responsibility")
        unsigned = self.model_dump(mode="json", exclude={"record_sha256"})
        if canonical_sha256(unsigned) != self.record_sha256:
            raise ValueError("post-final Child settlement digest does not match")
        return self


class PostFinalChildClosureRecord(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STORE_SCHEMA_VERSION
    final_record_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    assignment_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    result_record_sha256: str = Field(pattern=SHA256_PATTERN)
    released_name_lease_sha256: str = Field(pattern=SHA256_PATTERN)
    observer_notification_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    journal_sequence: int = Field(ge=2)
    closed_at_unix_ms: int = Field(ge=0)
    record_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_closure(self) -> "PostFinalChildClosureRecord":
        unsigned = self.model_dump(mode="json", exclude={"record_sha256"})
        if canonical_sha256(unsigned) != self.record_sha256:
            raise ValueError("post-final Child closure digest does not match")
        return self


class _FinalStoreEvidenceProxy:
    """Bind one record inside the caller's already-held finalization gate."""

    def __init__(self, store: "FinalLedgerStore", record: FinalLedgerRecord) -> None:
        self._store = store
        self._record = record
        self.data_root = store.data_root

    def main_name_release_evidence(self, **values):
        return self._store._main_name_release_evidence_startup_gate_held(
            **values, record=self._record,
        )


class FinalLedgerStore:
    def __init__(
        self,
        data_root: Path | str,
        *,
        fault_injector: FaultInjector | None = None,
    ) -> None:
        self._configured_data_root = Path(data_root).expanduser().absolute()
        with _PinnedDirectoryAuthority(
            (self._configured_data_root,), create=True
        ) as configured_authority:
            self.data_root = _canonical_data_root(self._configured_data_root)
            configured_authority.verify()
            self.root = self.data_root / "final_ledger"
            self.continuation_root = self.root / "continuations"
            self.receipt_root = self.root / "receipts"
            self.artifact_root = self.root / "artifacts"
            self.candidate_root = self.root / "candidates"
            self.lock_root = self.root / "locks"
            self.auxiliary_cleanup_root = self.root / "auxiliary_cleanup"
            self.child_settlement_root = self.root / "child_settlements"
            self.retained_history_root = self.data_root / "retained_task_history_v2"
            self.final_writer_lock_path = self.root / ".writer.lock"
            self.fault_injector = fault_injector
            task_lock_root = self.data_root / "task_state_v2" / ".locks"
            with _PinnedDirectoryAuthority(
                (
                    task_lock_root,
                    self.root,
                    self.continuation_root,
                    self.receipt_root,
                    self.artifact_root,
                    self.candidate_root,
                    self.lock_root,
                    self.auxiliary_cleanup_root,
                    self.child_settlement_root,
                    self.retained_history_root,
                ),
                create=True,
            ):
                configured_authority.verify()
        self._startup_gate = _StartupAuthorityGate(
            self.data_root,
            task_lock_root,
            authority_paths=(
                self.root,
                self.continuation_root,
                self.receipt_root,
                self.artifact_root,
                self.candidate_root,
                self.lock_root,
                self.auxiliary_cleanup_root,
                self.child_settlement_root,
                self.retained_history_root,
            ),
        )
        self._startup_gate.initialize_empty_root()
        # This child store only derives reports from immutable FinalLedger
        # records and persists their delivery receipt under receipt_root.
        from ..terminal_reports import TerminalReportStore

        self.terminal_reports = TerminalReportStore(self)

    def _storage_authority(self) -> _PinnedDirectoryAuthority:
        return _PinnedDirectoryAuthority(
            (
                self.data_root,
                self.root,
                self.continuation_root,
                self.receipt_root,
                self.artifact_root,
                self.candidate_root,
                self.lock_root,
                self.auxiliary_cleanup_root,
                self.child_settlement_root,
                self.retained_history_root,
            ),
            create=False,
        )

    @staticmethod
    def execution_hash(execution_id: str) -> str:
        return hashlib.sha256(execution_id.encode("utf-8")).hexdigest()

    def record_path(self, execution_id: str) -> Path:
        return self.root / f"{self.execution_hash(execution_id)}.json"

    def continuation_path(self, execution_id: str) -> Path:
        return self.continuation_root / f"{self.execution_hash(execution_id)}.json"

    def candidate_path(self, execution_id: str) -> Path:
        return self.candidate_root / f"{self.execution_hash(execution_id)}.json"

    def _child_settlement_dir(self, execution_id: str) -> Path:
        return self.child_settlement_root / self.execution_hash(execution_id)

    @staticmethod
    def _assignment_hash(assignment_id: str) -> str:
        return hashlib.sha256(assignment_id.encode("utf-8")).hexdigest()

    def _child_result_path(self, execution_id: str, assignment_id: str) -> Path:
        return self._child_settlement_dir(execution_id) / (
            self._assignment_hash(assignment_id) + ".result.json"
        )

    def _child_closure_path(self, execution_id: str, assignment_id: str) -> Path:
        return self._child_settlement_dir(execution_id) / (
            self._assignment_hash(assignment_id) + ".closed.json"
        )

    def _load_post_final_child_result(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> PostFinalChildResultRecord | None:
        path = self._child_result_path(execution_id, assignment_id)
        if not path.exists():
            return None
        try:
            record = PostFinalChildResultRecord.model_validate_json(
                _read_pinned_regular_file(
                    path,
                    max_bytes=_MAX_FINAL_AUXILIARY_RECORD_BYTES,
                )
            )
        except Exception as exc:
            raise FinalLedgerCorruptionError(
                "post-final Child result is corrupt"
            ) from exc
        if (
            record.task_execution_id != execution_id
            or record.assignment_id != assignment_id
        ):
            raise FinalLedgerCorruptionError(
                "post-final Child result is stored under another identity"
            )
        return record

    @staticmethod
    def _validate_post_final_child_result(
        record: PostFinalChildResultRecord,
        final: FinalLedgerRecord,
    ) -> PostFinalChildResultRecord:
        if (
            record.final_record_id != final.final_record_id
            or record.final_record_sha256 != canonical_sha256(final)
            or record.task_execution_id != final.task_execution_id
            or record.assignment_id not in final.unclosed_child_assignment_ids
            or record.terminal_assignment.parent_main_agent.as_ref()
            != final.main_agent.identity.as_ref()
            or record.child_result.parent_main_agent
            != final.main_agent.identity.as_ref()
        ):
            raise FinalLedgerCorruptionError(
                "post-final Child result escaped its immutable FinalLedger obligation"
            )
        return record

    def _load_post_final_child_closure(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> PostFinalChildClosureRecord | None:
        path = self._child_closure_path(execution_id, assignment_id)
        if not path.exists():
            return None
        try:
            record = PostFinalChildClosureRecord.model_validate_json(
                _read_pinned_regular_file(
                    path,
                    max_bytes=_MAX_FINAL_AUXILIARY_RECORD_BYTES,
                )
            )
        except Exception as exc:
            raise FinalLedgerCorruptionError(
                "post-final Child closure is corrupt"
            ) from exc
        if (
            record.task_execution_id != execution_id
            or record.assignment_id != assignment_id
        ):
            raise FinalLedgerCorruptionError(
                "post-final Child closure is stored under another identity"
            )
        result = self._load_post_final_child_result(execution_id, assignment_id)
        if (
            result is None
            or record.final_record_id != result.final_record_id
            or record.result_record_sha256 != result.record_sha256
            or record.journal_sequence <= result.journal_sequence
            or record.closed_at_unix_ms < result.committed_at_unix_ms
        ):
            raise FinalLedgerCorruptionError(
                "post-final Child closure lacks its immutable result"
            )
        return record

    def _validated_post_final_child_status(
        self,
        final: FinalLedgerRecord,
        assignment_id: str,
    ) -> tuple[PostFinalChildResultRecord | None, PostFinalChildClosureRecord | None]:
        result = self._load_post_final_child_result(
            final.task_execution_id,
            assignment_id,
        )
        closure = self._load_post_final_child_closure(
            final.task_execution_id,
            assignment_id,
        )
        if result is not None:
            self._validate_post_final_child_result(result, final)
        if closure is not None and (
            result is None
            or closure.final_record_id != final.final_record_id
            or closure.task_execution_id != final.task_execution_id
            or closure.assignment_id != assignment_id
        ):
            raise FinalLedgerCorruptionError(
                "post-final Child closure escaped its immutable FinalLedger obligation"
            )
        return result, closure

    def list_post_final_child_results(
        self,
        execution_id: str,
    ) -> tuple[PostFinalChildResultRecord, ...]:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            final = self.load_record(execution_id)
            if final is None:
                return ()
            return tuple(
                item
                for assignment_id in final.unclosed_child_assignment_ids
                for item, _closure in (
                    self._validated_post_final_child_status(final, assignment_id),
                )
                if item is not None
            )

    def post_final_child_status(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> tuple[PostFinalChildResultRecord | None, PostFinalChildClosureRecord | None]:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            final = self.load_record(execution_id)
            if final is None or assignment_id not in final.unclosed_child_assignment_ids:
                return None, None
            return self._validated_post_final_child_status(final, assignment_id)

    def post_final_child_revision(self, execution_id: str) -> int:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            final = self.load_record(execution_id)
            if final is None:
                return 0
            return self._post_final_child_revision(final)

    def _post_final_child_revision(self, final: FinalLedgerRecord) -> int:
        revision = 0
        for assignment_id in final.unclosed_child_assignment_ids:
            result, closure = self._validated_post_final_child_status(
                final,
                assignment_id,
            )
            if result is not None:
                revision = max(revision, result.journal_sequence)
            if closure is not None:
                revision = max(revision, closure.journal_sequence)
        return revision

    def _next_post_final_child_sequence(self, final: FinalLedgerRecord) -> int:
        return self._post_final_child_revision(final) + 1

    def commit_post_final_child_result(
        self,
        *,
        final_record_id: str,
        task_store: TaskExecutionStore,
        source_assignment: ChildAssignment,
        source_report_sha256: str,
        terminal_assignment: ChildAssignment,
        child_result: ChildResultRecord,
        runtime_cleanup: ChildRuntimeCleanupReceipt,
        budget_reservation: ChildBudgetReservation,
        committed_at_unix_ms: int,
    ) -> PostFinalChildResultRecord:
        """Commit only the exact late Child result and its finite grant disposition."""

        with self._startup_gate.runtime_fence(), self._storage_authority():
            final = self.record_by_final_id(final_record_id)
            if (
                task_store.data_root != self.data_root
                or source_assignment.task_execution_id != final.task_execution_id
                or source_assignment.assignment_id
                not in final.unclosed_child_assignment_ids
                or source_assignment.parent_main_agent.as_ref()
                != final.main_agent.identity.as_ref()
            ):
                raise FinalLedgerConflictError(
                    "late Child result is outside the immutable FinalLedger obligations"
                )
            projection, _inbox = task_store.load_projections(
                final.task_execution_id
            )
            canonical_assignment = next(
                (
                    item
                    for item in projection.child_assignments
                    if item.assignment_id == source_assignment.assignment_id
                ),
                None,
            )
            if canonical_assignment != source_assignment:
                raise FinalLedgerConflictError(
                    "late Child source assignment differs from the sealed task ledger"
                )
            with _WriterFileLock(
                self._execution_lock_path(final.task_execution_id)
            ):
                existing = self._load_post_final_child_result(
                    final.task_execution_id,
                    source_assignment.assignment_id,
                )
                if existing is not None:
                    self._validate_post_final_child_result(existing, final)
                sequence = (
                    self._next_post_final_child_sequence(final)
                    if existing is None
                    else existing.journal_sequence
                )
                at = (
                    max(committed_at_unix_ms, final.finalized_at_unix_ms)
                    if existing is None
                    else existing.committed_at_unix_ms
                )
                result_payload = child_result.model_dump(mode="python")
                result_payload.update(
                    committed_sequence=sequence,
                    committed_at_unix_ms=at,
                )
                durable_result = ChildResultRecord.model_validate(result_payload)
                assignment_payload = terminal_assignment.model_dump(mode="python")
                assignment_payload.update(
                    child_result_record_id=durable_result.child_result_record_id,
                    delivery_state=ChildDeliveryState.NOTIFIED,
                    resource_state=ChildResourceState.RELEASED,
                    current_session_id=None,
                    updated_at_unix_ms=max(
                        terminal_assignment.updated_at_unix_ms,
                        at,
                    ),
                )
                durable_assignment = ChildAssignment.model_validate(
                    assignment_payload
                )
                consumed = BudgetVector(
                    **{
                        dimension: getattr(
                            durable_result.budget_consumed,
                            dimension,
                        )
                        for dimension in FRAMEWORK_BUDGET_DIMENSIONS
                    }
                )
                unknown_dimensions = set()
                if runtime_cleanup.measured_usage is not None:
                    unknown_dimensions.update(
                        runtime_cleanup.measured_usage.unknown_dimensions()
                    )
                if durable_result.outcome_unknown or not runtime_cleanup.outcome_known:
                    unknown_dimensions.update(FRAMEWORK_BUDGET_DIMENSIONS)
                released_values: dict[str, int] = {}
                retained_values: dict[str, int] = {}
                for dimension in FRAMEWORK_BUDGET_DIMENSIONS:
                    granted = getattr(budget_reservation.granted, dimension)
                    used = getattr(consumed, dimension)
                    if used > granted:
                        raise FinalLedgerConflictError(
                            "late Child usage exceeds its pre-final grant"
                        )
                    remaining = granted - used
                    if dimension in unknown_dimensions:
                        released_values[dimension] = 0
                        retained_values[dimension] = remaining
                    else:
                        released_values[dimension] = remaining
                        retained_values[dimension] = 0
                responsibilities = tuple(
                    sorted(
                        set(
                            (
                                *durable_result.responsibility_receipt_refs,
                                *(
                                    (runtime_cleanup.responsibility_receipt_ref,)
                                    if runtime_cleanup.responsibility_receipt_ref
                                    is not None
                                    else ()
                                ),
                            )
                        )
                    )
                )
                values = {
                    "schema_version": STORE_SCHEMA_VERSION,
                    "final_record_id": final.final_record_id,
                    "final_record_sha256": canonical_sha256(final),
                    "task_execution_id": final.task_execution_id,
                    "assignment_id": source_assignment.assignment_id,
                    "source_report_sha256": source_report_sha256,
                    "source_assignment_sha256": canonical_sha256(source_assignment),
                    "terminal_assignment": durable_assignment,
                    "child_result": durable_result,
                    "runtime_cleanup": runtime_cleanup,
                    "budget_reservation": budget_reservation,
                    "budget_consumed": consumed,
                    "budget_released_unused": BudgetVector(**released_values),
                    "budget_retained_liability": BudgetVector(**retained_values),
                    "budget_settlement_ref": (
                        "post-final-child-budget-"
                        + canonical_sha256(
                            [final.final_record_id, source_assignment.assignment_id]
                        )[:48]
                    ),
                    "responsibility_receipt_refs": responsibilities,
                    "journal_sequence": sequence,
                    "committed_at_unix_ms": at,
                }
                requested = PostFinalChildResultRecord(
                    **values,
                    record_sha256=canonical_sha256(
                        {
                            key: (
                                value.model_dump(mode="json")
                                if isinstance(value, WorkbenchV2Contract)
                                else list(value)
                                if isinstance(value, tuple)
                                else value
                            )
                            for key, value in values.items()
                        }
                    ),
                )
                if existing is not None:
                    if existing != requested:
                        raise FinalLedgerConflictError(
                            "post-final Child result replay changed immutable evidence"
                        )
                    return existing
                directory = self._child_settlement_dir(final.task_execution_id)
                with _PinnedDirectoryAuthority((directory,), create=True):
                    _atomic_write_bytes(
                        self._child_result_path(
                            final.task_execution_id,
                            source_assignment.assignment_id,
                        ),
                        canonical_json_bytes(requested),
                        fault_injector=self.fault_injector,
                        stage="post_final_child_result",
                    )
                recovered = self._load_post_final_child_result(
                    final.task_execution_id,
                    source_assignment.assignment_id,
                )
                if recovered != requested:
                    raise FinalLedgerCorruptionError(
                        "post-final Child result failed read-after-write verification"
                    )
                return recovered

    def child_result_evidence(
        self,
        execution_id: str,
        *,
        child_result_record_id: str,
    ) -> ChildResultLedgerEvidence:
        matches = tuple(
            item
            for item in self.list_post_final_child_results(execution_id)
            if item.child_result.child_result_record_id == child_result_record_id
        )
        if len(matches) != 1:
            raise FinalLedgerConflictError(
                "post-final Child result evidence is missing or ambiguous"
            )
        record = matches[0]
        return ChildResultLedgerEvidence(
            schema_version=STORE_SCHEMA_VERSION,
            child_result=record.child_result,
            ledger_sequence=record.journal_sequence,
            transaction_sha256=record.record_sha256,
            event_payload_sha256=canonical_sha256(record.child_result),
        )

    def close_post_final_child(
        self,
        *,
        final_record_id: str,
        assignment_id: str,
        released_name_lease,
        closed_at_unix_ms: int,
    ) -> PostFinalChildClosureRecord:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            final = self.record_by_final_id(final_record_id)
            if assignment_id not in final.unclosed_child_assignment_ids:
                raise FinalLedgerConflictError(
                    "Child closure is outside the FinalLedger obligations"
                )
            with _WriterFileLock(
                self._execution_lock_path(final.task_execution_id)
            ):
                result = self._load_post_final_child_result(
                    final.task_execution_id,
                    assignment_id,
                )
                if result is None:
                    raise FinalLedgerConflictError(
                        "post-final Child closure lacks a committed result"
                    )
                self._validate_post_final_child_result(result, final)
                if (
                    released_name_lease.state is not NameLeaseState.RELEASED
                    or released_name_lease.lease_id
                    != result.terminal_assignment.child_name_lease.lease_id
                    or released_name_lease.agent
                    != result.terminal_assignment.child_identity.as_ref()
                ):
                    raise FinalLedgerConflictError(
                        "post-final Child closure has another name lease"
                    )
                existing = self._load_post_final_child_closure(
                    final.task_execution_id,
                    assignment_id,
                )
                sequence = (
                    self._next_post_final_child_sequence(final)
                    if existing is None
                    else existing.journal_sequence
                )
                at = (
                    max(closed_at_unix_ms, result.committed_at_unix_ms)
                    if existing is None
                    else existing.closed_at_unix_ms
                )
                values = {
                    "schema_version": STORE_SCHEMA_VERSION,
                    "final_record_id": final.final_record_id,
                    "task_execution_id": final.task_execution_id,
                    "assignment_id": assignment_id,
                    "result_record_sha256": result.record_sha256,
                    "released_name_lease_sha256": canonical_sha256(
                        released_name_lease
                    ),
                    "observer_notification_ref": (
                        "post-final-child-observed-"
                        + canonical_sha256(
                            [final.final_record_id, assignment_id]
                        )[:48]
                    ),
                    "journal_sequence": sequence,
                    "closed_at_unix_ms": at,
                }
                requested = PostFinalChildClosureRecord(
                    **values,
                    record_sha256=canonical_sha256(values),
                )
                if existing is not None:
                    if existing != requested:
                        raise FinalLedgerConflictError(
                            "post-final Child closure replay changed immutable evidence"
                        )
                    return existing
                _atomic_write_bytes(
                    self._child_closure_path(
                        final.task_execution_id,
                        assignment_id,
                    ),
                    canonical_json_bytes(requested),
                    fault_injector=self.fault_injector,
                    stage="post_final_child_closure",
                )
                recovered = self._load_post_final_child_closure(
                    final.task_execution_id,
                    assignment_id,
                )
                if recovered != requested:
                    raise FinalLedgerCorruptionError(
                        "post-final Child closure failed read-after-write verification"
                    )
                return recovered

    def all_post_final_children_settled(self, record: FinalLedgerRecord) -> bool:
        return all(
            self._validated_post_final_child_status(
                record,
                assignment_id,
            )[1] is not None
            for assignment_id in record.unclosed_child_assignment_ids
        )

    def _receipt_dir(self, execution_id: str) -> Path:
        return self.receipt_root / self.execution_hash(execution_id)

    def _artifact_dir(self, execution_id: str) -> Path:
        return self.artifact_root / self.execution_hash(execution_id)

    def _execution_lock_path(self, execution_id: str) -> Path:
        return self.lock_root / f"{self.execution_hash(execution_id)}.lock"

    def _auxiliary_cleanup_dir(self, execution_id: str) -> Path:
        return self.auxiliary_cleanup_root / self.execution_hash(execution_id)

    def _auxiliary_cleanup_manifest_path(self, execution_id: str) -> Path:
        return self._auxiliary_cleanup_dir(execution_id) / "manifest.json"

    def _auxiliary_cleanup_receipt_dir(self, execution_id: str) -> Path:
        return self._auxiliary_cleanup_dir(execution_id) / "receipts"

    def _retained_history_dir(self, execution_id: str) -> Path:
        return _retained_history_data_root(self.data_root, execution_id)

    def _retained_history_manifest_path(self, execution_id: str) -> Path:
        return self._retained_history_dir(execution_id) / "retained_history.json"

    def _retained_history_lock_path(self, execution_id: str) -> Path:
        return (
            self.lock_root
            / f"{self.execution_hash(execution_id)}.retained-history.lock"
        )

    def _read_retained_history_manifest(
        self,
        record: FinalLedgerRecord,
    ) -> RetainedTaskHistoryManifest | None:
        path = self._retained_history_manifest_path(record.task_execution_id)
        if not path.exists():
            return None
        try:
            manifest = RetainedTaskHistoryManifest.model_validate_json(
                _read_pinned_regular_file(
                    path,
                    max_bytes=_MAX_FINAL_AUXILIARY_RECORD_BYTES,
                )
            ).validate_against_final_record(record)
        except Exception as exc:
            raise FinalLedgerCorruptionError(
                "retained task history manifest is corrupt"
            ) from exc
        if path.parent.name != self.execution_hash(record.task_execution_id):
            raise FinalLedgerCorruptionError(
                "retained task history is stored under another task"
            )
        return manifest

    def _startup_target_ref(self) -> str:
        return canonical_sha256({"final_store_root": str(self.data_root)})

    def canonical_data_root_sha256(self) -> str:
        return canonical_sha256({"canonical_data_root": str(self.data_root)})

    def load_final_candidate(
        self,
        *,
        execution_id: str,
        candidate_id: str | None = None,
    ) -> FinalLedgerCandidate | None:
        with self._storage_authority():
            path = self.candidate_path(execution_id)
            if not path.exists():
                return None
            try:
                candidate = FinalLedgerCandidate.model_validate_json(
                    _read_pinned_regular_file(
                        path,
                        max_bytes=_MAX_FINAL_RECORD_BYTES,
                    )
                )
            except Exception as exc:
                raise FinalLedgerCorruptionError(
                    "durable FinalLedger candidate is corrupt"
                ) from exc
            if (
                candidate.task_execution_id != execution_id
                or self.candidate_path(candidate.task_execution_id) != path
                or (
                    candidate_id is not None
                    and candidate.candidate_id != candidate_id
                )
            ):
                raise FinalLedgerCorruptionError(
                    "FinalLedger candidate filename or identity is invalid"
                )
            if (
                candidate.canonical_data_root_sha256
                != self.canonical_data_root_sha256()
            ):
                raise FinalLedgerConflictError(
                    "FinalLedger candidate belongs to another canonical data root"
                )
            return candidate

    def list_final_candidates(self) -> tuple[FinalLedgerCandidate, ...]:
        with self._storage_authority():
            candidates: list[FinalLedgerCandidate] = []
            for path in sorted(self.candidate_root.glob("*.json")):
                try:
                    candidate = FinalLedgerCandidate.model_validate_json(
                        _read_pinned_regular_file(
                            path,
                            max_bytes=_MAX_FINAL_RECORD_BYTES,
                        )
                    )
                except Exception as exc:
                    raise FinalLedgerCorruptionError(
                        f"invalid FinalLedger candidate {path.name}"
                    ) from exc
                if self.candidate_path(candidate.task_execution_id) != path:
                    raise FinalLedgerCorruptionError(
                        "FinalLedger candidate filename identity is invalid"
                    )
                if (
                    candidate.canonical_data_root_sha256
                    != self.canonical_data_root_sha256()
                ):
                    raise FinalLedgerConflictError(
                        "FinalLedger candidate belongs to another canonical data root"
                    )
                candidates.append(candidate)
            return tuple(candidates)

    def assert_candidate_authorizes_terminal(
        self,
        *,
        candidate: FinalLedgerCandidate,
        lifecycle_view,
    ) -> None:
        record = candidate.record
        task = lifecycle_view.task_execution
        main = lifecycle_view.main_agent
        guard = lifecycle_view.finalization_guard
        if (
            candidate.canonical_data_root_sha256
            != self.canonical_data_root_sha256()
            or candidate.task_execution_id != lifecycle_view.execution_id
            or candidate.source_head_sequence != lifecycle_view.head_sequence
            or candidate.source_head_transaction_sha256
            != lifecycle_view.head_transaction_sha256
            or candidate.source_generation != lifecycle_view.generation
            or task.lifecycle_state is not TaskLifecycleState.FINALIZING
            or main.state is not AgentLogicalState.FINALIZING
            or guard is None
            or guard.committed_transaction_sha256
            != candidate.finalization_guard_transaction_sha256
            or guard.generation != lifecycle_view.generation
            or guard.barrier_evidence_sha256
            != canonical_sha256(
                [
                    item.model_dump(mode="json")
                    for item in lifecycle_view.barrier_evidence
                ]
            )
            or record.finalization_barrier_sequence != guard.committed_sequence
            or record.finalization_barrier_at_unix_ms
            != guard.occurred_at_unix_ms
            or record.finalization_barrier_transaction_sha256
            != guard.committed_transaction_sha256
            or record.authority_heads_sha256
            != candidate.authority_heads_sha256
        ):
            raise FinalLedgerConflictError(
                "FinalLedger candidate is stale or bound to another lifecycle head"
            )
        if (
            record.task_execution_id != task.execution_id
            or record.owner != task.owner
            or record.origin_kind is not task.origin.origin_kind
            or record.task_port_ref != task.task_port_ref
        ):
            raise FinalLedgerConflictError(
                "FinalLedger candidate changed immutable TaskExecution identity"
            )
        final_main = record.main_agent
        if (
            final_main.task_execution_id != main.task_execution_id
            or final_main.task_port_ref != main.task_port_ref
            or final_main.identity != main.identity
            or final_main.name_lease_id != main.name_lease.lease_id
            or final_main.name_snapshot != main.name_lease.name_snapshot
            or final_main.title_snapshot != main.title_snapshot
            or record.created_at_unix_ms != task.created_at_unix_ms
            or record.finalized_at_unix_ms < task.updated_at_unix_ms
            or record.finalized_at_unix_ms < main.updated_at_unix_ms
        ):
            raise FinalLedgerConflictError(
                "FinalLedger candidate changed immutable MainAgent identity"
            )
        targets = record.pending_cleanup_targets
        if targets[-1].target_kind is not CleanupTargetKind.NAME_LEASE:
            raise FinalLedgerConflictError(
                "FinalLedger candidate must release its name lease last"
            )
        target_by_ref = {item.target_ref: item for item in targets}
        for session in lifecycle_view.agent_sessions:
            if session.state in {AgentSessionState.RELEASED, AgentSessionState.LOST}:
                continue
            if session.state not in {
                AgentSessionState.LEASED,
                AgentSessionState.RUNNING,
                AgentSessionState.RELEASING,
            }:
                raise FinalLedgerConflictError(
                    "FinalLedger candidate contains a session that cannot be released"
                )
            target = target_by_ref.get(session.session_id)
            if (
                target is None
                or target.target_kind is not CleanupTargetKind.AGENT_SESSION
                or target.task_execution_id != task.execution_id
                or target.agent_owner != main.identity.as_ref()
            ):
                raise FinalLedgerConflictError(
                    "live AgentSession is absent from the frozen cleanup plan"
                )

    @staticmethod
    def _assert_candidate_against_projection(
        candidate: FinalLedgerCandidate,
        *,
        task_projection,
        head,
    ) -> None:
        task = task_projection.task_execution
        main = task_projection.main_agent
        if (
            task is None
            or main is None
            or head.transaction_sha256 is None
            or head.sequence != candidate.source_head_sequence
            or head.transaction_sha256
            != candidate.source_head_transaction_sha256
            or head.generation != candidate.source_generation
            or task.lifecycle_state is not TaskLifecycleState.FINALIZING
            or main.state is not AgentLogicalState.FINALIZING
            or task.execution_id != candidate.task_execution_id
            or task.owner != candidate.record.owner
            or task.task_port_ref != candidate.record.task_port_ref
            or task.main_agent_identity != candidate.record.main_agent.identity
        ):
            raise FinalLedgerConflictError(
                "FinalLedger candidate lost its canonical task head fence"
            )

    def prepare_final_candidate(
        self,
        candidate: FinalLedgerCandidate,
        *,
        task_store: TaskExecutionStore,
        lifecycle_controller,
    ) -> FinalLedgerCandidate:
        try:
            candidate = FinalLedgerCandidate.model_validate_json(
                canonical_json_bytes(candidate)
            )
        except ValueError as exc:
            raise FinalLedgerConflictError(
                "FinalLedger candidate is not canonical"
            ) from exc
        if task_store.data_root != self.data_root:
            raise FinalLedgerConflictError(
                "FinalLedger and candidate task stores use different canonical roots"
            )
        if (
            candidate.canonical_data_root_sha256
            != self.canonical_data_root_sha256()
        ):
            raise FinalLedgerConflictError(
                "FinalLedger candidate belongs to another canonical data root"
            )
        from ..lifecycle import LifecycleController

        if (
            type(lifecycle_controller) is not LifecycleController
            or lifecycle_controller.task_store is not task_store
            or lifecycle_controller.data_root != self.data_root
        ):
            raise FinalLedgerConflictError(
                "FinalLedger candidate requires the exact same-root lifecycle"
            )
        encoded = canonical_json_bytes(candidate)
        path = self.candidate_path(candidate.task_execution_id)
        with self._startup_gate.runtime_fence(), self._storage_authority():
            view = LifecycleController.read_lifecycle_view(
                lifecycle_controller,
                candidate.task_execution_id
            )
            self.assert_candidate_authorizes_terminal(
                candidate=candidate,
                lifecycle_view=view,
            )
            # Copy selected immutable evidence before the first terminal mutation.
            self._promote_final_artifacts(candidate.record, task_store=task_store)
            with (
                _WriterFileLock(self.final_writer_lock_path),
                _WriterFileLock(
                    self._execution_lock_path(candidate.task_execution_id)
                ),
            ):
                if path.exists():
                    existing = self.load_final_candidate(
                        execution_id=candidate.task_execution_id
                    )
                    if existing != candidate:
                        raise FinalLedgerConflictError(
                            "TaskExecution already has another FinalLedger candidate"
                        )
                    return candidate
                if self.record_path(candidate.task_execution_id).exists():
                    raise FinalLedgerConflictError(
                        "TaskExecution already has an immutable FinalLedger record"
                    )
                with task_store._finalization_fence(
                    candidate.task_execution_id
                ) as (projection, _inbox, head):
                    self._assert_candidate_against_projection(
                        candidate,
                        task_projection=projection,
                        head=head,
                    )
                    try:
                        _atomic_write_bytes(
                            path,
                            encoded,
                            fault_injector=self.fault_injector,
                            stage="final_candidate",
                        )
                    except Exception as exc:
                        raise StoreUnavailableError(
                            "FinalLedger candidate commit failed"
                        ) from exc
        return candidate

    def _startup_finalization_source_head_sha256(
        self,
        *,
        task_store: TaskExecutionStore,
    ) -> str:
        if task_store.data_root != self.data_root:
            raise FinalLedgerConflictError(
                "FinalLedger and recovery task stores use different canonical roots"
            )
        facts = []
        with self._storage_authority():
            for candidate in self.list_final_candidates():
                live_present = task_store.has_live_task(
                    candidate.task_execution_id
                )
                head_fact: dict[str, object] | None = None
                if task_store.task_path(candidate.task_execution_id).is_dir():
                    head = task_store.load_head(candidate.task_execution_id)
                    head_fact = {
                        "sequence": head.sequence,
                        "generation": head.generation,
                        "transaction_sha256": head.transaction_sha256,
                    }
                facts.append(
                    {
                        "kind": "candidate",
                        "task_execution_id": candidate.task_execution_id,
                        "candidate_sha256": candidate.candidate_sha256,
                        "live_present": live_present,
                        "live_head": head_fact,
                    }
                )
            for record in self.list_records():
                auxiliary_manifest = self._read_auxiliary_cleanup_manifest(record)
                facts.append(
                    {
                        "kind": "record",
                        "task_execution_id": record.task_execution_id,
                        "final_record_sha256": canonical_sha256(record),
                        "cleanup_receipts": [
                            canonical_sha256(receipt)
                            for receipt in self._read_receipts(record)
                        ],
                        "auxiliary_cleanup": (
                            None
                            if auxiliary_manifest is None
                            else {
                                "manifest_sha256": canonical_sha256(
                                    auxiliary_manifest
                                ),
                                "receipt_sha256s": [
                                    canonical_sha256(receipt)
                                    for receipt in self._read_auxiliary_cleanup_receipts(
                                        auxiliary_manifest
                                    )
                                ],
                            }
                        ),
                        "live_present": task_store.has_live_task(
                            record.task_execution_id
                        ),
                    }
                )
        return canonical_sha256(facts)

    @staticmethod
    def _referenced_artifacts(record: FinalLedgerRecord) -> tuple[ArtifactRef, ...]:
        collected: list[ArtifactRef] = list(record.artifacts)
        for effect in record.tool_effects:
            collected.extend(effect.artifacts)
        for child in record.child_contributions:
            collected.extend(child.artifacts)
        for error in record.errors:
            if error.diagnostic_artifact is not None:
                collected.append(error.diagnostic_artifact)
        unique: dict[str, ArtifactRef] = {}
        for artifact in collected:
            existing = unique.get(artifact.artifact_ref)
            if existing is not None and existing != artifact:
                raise FinalLedgerConflictError(
                    "FinalLedger reuses an artifact ref with another descriptor"
                )
            unique[artifact.artifact_ref] = artifact
        return tuple(unique[key] for key in sorted(unique))

    def _promote_final_artifacts(
        self,
        record: FinalLedgerRecord,
        *,
        task_store: TaskExecutionStore,
    ) -> None:
        directory = self._artifact_dir(record.task_execution_id)
        for artifact in self._referenced_artifacts(record):
            blob_path = directory / f"{artifact.sha256}.blob"
            descriptor_path = directory / f"{artifact.sha256}.json"
            try:
                if descriptor_path.is_symlink() or blob_path.is_symlink():
                    raise FinalLedgerCorruptionError(
                        "promoted FinalLedger artifact files cannot be symlinks"
                    )
                if descriptor_path.exists():
                    try:
                        descriptor = ArtifactRef.model_validate_json(
                            _read_pinned_regular_file(
                                descriptor_path,
                                max_bytes=_MAX_FINAL_AUXILIARY_RECORD_BYTES,
                            )
                        )
                    except Exception as exc:
                        raise FinalLedgerCorruptionError(
                            "promoted FinalLedger artifact descriptor is corrupt"
                        ) from exc
                    if descriptor != artifact:
                        raise FinalLedgerConflictError(
                            "FinalLedger artifact digest has another descriptor binding"
                        )
                if blob_path.exists():
                    existing = _read_pinned_regular_file(
                        blob_path,
                        max_bytes=max(
                            artifact.size_bytes,
                            _MAX_FINAL_AUXILIARY_RECORD_BYTES,
                        ),
                    )
                    if (
                        len(existing) != artifact.size_bytes
                        or hashlib.sha256(existing).hexdigest() != artifact.sha256
                    ):
                        raise FinalLedgerCorruptionError(
                            "promoted FinalLedger artifact is corrupt"
                        )
                else:
                    content = task_store.read_artifact(
                        record.task_execution_id,
                        artifact,
                    )
                    _atomic_write_bytes(
                        blob_path,
                        content,
                        fault_injector=self.fault_injector,
                        stage="final_artifact_blob",
                    )
                if not descriptor_path.exists():
                    _atomic_write_bytes(
                        descriptor_path,
                        canonical_json_bytes(artifact),
                        fault_injector=self.fault_injector,
                        stage="final_artifact_descriptor",
                    )
            except (FinalLedgerConflictError, FinalLedgerCorruptionError):
                raise
            except Exception as exc:
                raise StoreUnavailableError() from exc

    def commit_final_record(
        self,
        record: FinalLedgerRecord,
        *,
        task_store: TaskExecutionStore,
    ) -> FinalLedgerRecord:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            return self._commit_final_record_startup_gate_held(
                record,
                task_store=task_store,
            )

    @contextmanager
    def _task_finalization_fence(
        self,
        *,
        task_store: TaskExecutionStore,
        execution_id: str,
        startup_source_head_sha256: str | None,
    ):
        with task_store._finalization_fence(
            execution_id,
            startup_source_head_sha256=startup_source_head_sha256,
        ) as snapshot:
            yield snapshot

    def _commit_final_record_startup_gate_held(
        self,
        record: FinalLedgerRecord,
        *,
        task_store: TaskExecutionStore,
        startup_source_head_sha256: str | None = None,
    ) -> FinalLedgerRecord:
        if task_store.data_root != self.data_root:
            raise FinalLedgerConflictError(
                "FinalLedger and TaskExecution stores use different canonical roots"
            )
        path = self.record_path(record.task_execution_id)
        encoded = canonical_json_bytes(record)
        with (
            _WriterFileLock(self.final_writer_lock_path),
            _WriterFileLock(self._execution_lock_path(record.task_execution_id)),
        ):
            if path.exists():
                try:
                    existing = FinalLedgerRecord.model_validate_json(
                        _read_pinned_regular_file(
                            path,
                            max_bytes=_MAX_FINAL_RECORD_BYTES,
                        )
                    )
                except Exception as exc:
                    raise FinalLedgerCorruptionError() from exc
                if existing != record:
                    raise FinalLedgerConflictError(
                        "TaskExecution already has another immutable FinalLedgerRecord"
                    )
                task_store._validate_finalization_seal(existing)
                record_timeline_event(
                    "finalization.final-record-publish-end",
                    caller="main",
                    outcome="already-published",
                    critical=True,
                )
                return existing
            if any(
                existing.final_record_id == record.final_record_id
                for existing in self.list_records()
            ):
                raise FinalLedgerConflictError(
                    "FinalLedger record ID is already bound to another TaskExecution"
                )
            if not task_store.has_live_task(record.task_execution_id):
                raise FinalLedgerConflictError(
                    "FinalLedger requires canonical terminal Task and MainAgent snapshots"
                )
            # The task writer fence spans the canonical re-fold, head fence,
            # artifact promotion, and immutable FinalLedger publication.
            with self._task_finalization_fence(
                task_store=task_store,
                execution_id=record.task_execution_id,
                startup_source_head_sha256=startup_source_head_sha256,
            ) as (
                task_projection,
                _inbox,
                head,
            ):
                task_execution = task_projection.task_execution
                main_agent = task_projection.main_agent
                if task_execution is None or main_agent is None:
                    raise FinalLedgerConflictError(
                        "FinalLedger requires canonical terminal Task and MainAgent snapshots"
                    )
                live_agent_sessions = tuple(
                    session
                    for session in task_projection.agent_sessions
                    if session.state
                    not in {AgentSessionState.RELEASED, AgentSessionState.LOST}
                )
                record.validate_against_task_execution_and_main_agent(
                    task_execution=task_execution,
                    main_agent=main_agent,
                    live_agent_sessions=live_agent_sessions,
                )
                if (
                    head.sequence != record.last_ledger_sequence
                    or head.transaction_sha256 is None
                    or task_projection.last_transaction_sha256
                    != head.transaction_sha256
                ):
                    raise LedgerConflictError(
                        "FinalLedger does not fence the canonical task ledger head"
                    )
                task_store._ensure_finalization_seal_locked(record, head)
                record_timeline_event(
                    "finalization.final-record-publish-begin",
                    caller="main",
                    outcome="started",
                    critical=True,
                )
                # Selected evidence is copied before the immutable FinalLedger
                # is published so later live deletion cannot dangle its refs.
                try:
                    self._promote_final_artifacts(record, task_store=task_store)
                except Exception:
                    record_timeline_event(
                        "finalization.final-record-publish-end",
                        caller="main",
                        outcome="failed",
                        block_reason_code="final-artifact-promotion-error",
                        critical=True,
                    )
                    raise
                try:
                    _atomic_write_bytes(
                        path,
                        encoded,
                        fault_injector=self.fault_injector,
                        stage="final_record",
                    )
                except Exception as exc:
                    record_timeline_event(
                        "finalization.final-record-publish-end",
                        caller="main",
                        outcome="failed",
                        block_reason_code="final-record-write-error",
                        critical=True,
                    )
                    raise StoreUnavailableError() from exc
                record_timeline_event(
                    "finalization.final-record-publish-end",
                    caller="main",
                    outcome="published",
                    critical=True,
                )

        # This is intentionally after the immutable final-record replace. A
        # crash here leaves one explainable state: final durable, cleanup due.
        if startup_source_head_sha256 is None:
            self.load_cleanup_continuation(record)
        else:
            with _WriterFileLock(
                self._execution_lock_path(record.task_execution_id)
            ):
                self._rebuild_cleanup_continuation_locked(record)
        return record

    def _delete_final_candidate_locked(
        self,
        candidate: FinalLedgerCandidate,
    ) -> None:
        path = self.candidate_path(candidate.task_execution_id)
        if not path.exists():
            return
        durable = self.load_final_candidate(
            execution_id=candidate.task_execution_id,
            candidate_id=candidate.candidate_id,
        )
        if durable != candidate:
            raise FinalLedgerConflictError(
                "FinalLedger candidate changed before promotion cleanup"
            )
        try:
            if self.fault_injector is not None:
                self.fault_injector(
                    "final_candidate.after_record_commit",
                    path,
                )
            path.unlink()
            _fsync_directory(self.candidate_root)
        except Exception as exc:
            raise StoreUnavailableError(
                "committed FinalLedger candidate cleanup failed"
            ) from exc

    def promote_final_candidate(
        self,
        *,
        execution_id: str,
        candidate_id: str,
        task_store: TaskExecutionStore,
    ) -> FinalLedgerRecord:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            candidate = self.load_final_candidate(
                execution_id=execution_id,
                candidate_id=candidate_id,
            )
            if candidate is None:
                existing = self.load_record(execution_id)
                if existing is None:
                    raise FinalLedgerConflictError(
                        "FinalLedger candidate is missing before promotion"
                    )
                return existing
            record = self._commit_final_record_startup_gate_held(
                candidate.record,
                task_store=task_store,
            )
            with _WriterFileLock(self._execution_lock_path(execution_id)):
                self._delete_final_candidate_locked(candidate)
            return record

    def load_record(self, execution_id: str) -> FinalLedgerRecord | None:
        with self._storage_authority():
            path = self.record_path(execution_id)
            if not path.exists():
                return None
            try:
                record = FinalLedgerRecord.model_validate_json(
                    _read_pinned_regular_file(
                        path,
                        max_bytes=_MAX_FINAL_RECORD_BYTES,
                    )
                )
            except Exception as exc:
                raise FinalLedgerCorruptionError() from exc
            if record.task_execution_id != execution_id:
                raise FinalLedgerCorruptionError(
                    "FinalLedger filename identity does not match"
                )
            return record

    def list_records(self) -> tuple[FinalLedgerRecord, ...]:
        with self._storage_authority():
            records: list[FinalLedgerRecord] = []
            for path in sorted(self.root.glob("*.json")):
                try:
                    record = FinalLedgerRecord.model_validate_json(
                        _read_pinned_regular_file(
                            path,
                            max_bytes=_MAX_FINAL_RECORD_BYTES,
                        )
                    )
                except Exception as exc:
                    raise FinalLedgerCorruptionError(
                        f"invalid FinalLedger record {path.name}"
                    ) from exc
                if self.record_path(record.task_execution_id) != path:
                    raise FinalLedgerCorruptionError(
                        "FinalLedger filename identity is invalid"
                    )
                records.append(record)
            return tuple(records)

    def read_final_artifact(
        self,
        execution_id: str,
        artifact: ArtifactRef,
    ) -> bytes:
        directory = self._artifact_dir(execution_id)
        path = directory / f"{artifact.sha256}.blob"
        descriptor_path = directory / f"{artifact.sha256}.json"
        try:
            with self._storage_authority(), ExitStack() as stack:
                descriptor_authority = stack.enter_context(
                    _PinnedRegularFileAuthority(
                        descriptor_path,
                        max_bytes=_MAX_FINAL_AUXILIARY_RECORD_BYTES,
                    )
                )
                blob_authority = stack.enter_context(
                    _PinnedRegularFileAuthority(
                        path,
                        max_bytes=max(
                            artifact.size_bytes,
                            _MAX_FINAL_AUXILIARY_RECORD_BYTES,
                        ),
                    )
                )
                descriptor = ArtifactRef.model_validate_json(
                    descriptor_authority.read_bytes()
                )
                content = blob_authority.read_bytes()
                if descriptor != artifact:
                    raise FinalLedgerCorruptionError(
                        "FinalLedger artifact request does not match canonical descriptor"
                    )
                if (
                    len(content) != descriptor.size_bytes
                    or hashlib.sha256(content).hexdigest() != descriptor.sha256
                ):
                    raise FinalLedgerCorruptionError(
                        "FinalLedger artifact does not match its immutable descriptor"
                    )
                descriptor_authority.verify()
                blob_authority.verify()
        except OSError as exc:
            raise FinalLedgerCorruptionError(
                "FinalLedger artifact files are missing or unreadable"
            ) from exc
        except Exception as exc:
            raise FinalLedgerCorruptionError(
                "FinalLedger artifact descriptor is corrupt"
            ) from exc
        return content

    def record_by_final_id(self, final_record_id: str) -> FinalLedgerRecord:
        matches = [
            record
            for record in self.list_records()
            if record.final_record_id == final_record_id
        ]
        if len(matches) != 1:
            raise FinalLedgerCorruptionError(
                "FinalLedger record ID is missing or ambiguous"
            )
        return matches[0]

    def _read_auxiliary_cleanup_manifest(
        self,
        record: FinalLedgerRecord,
    ) -> AuxiliaryCleanupManifest | None:
        path = self._auxiliary_cleanup_manifest_path(record.task_execution_id)
        if not path.exists():
            return None
        try:
            manifest = AuxiliaryCleanupManifest.model_validate_json(
                _read_pinned_regular_file(
                    path,
                    max_bytes=_MAX_FINAL_AUXILIARY_RECORD_BYTES,
                )
            )
            manifest.validate_against_final_record(record)
        except Exception as exc:
            raise FinalLedgerCorruptionError(
                "invalid auxiliary cleanup manifest"
            ) from exc
        expected_directory = self.execution_hash(record.task_execution_id)
        if path.parent.name != expected_directory:
            raise FinalLedgerCorruptionError(
                "auxiliary cleanup manifest is stored under another task"
            )
        return manifest

    def _read_auxiliary_cleanup_receipts(
        self,
        manifest: AuxiliaryCleanupManifest,
    ) -> tuple[AuxiliaryCleanupReceipt, ...]:
        directory = self._auxiliary_cleanup_receipt_dir(
            manifest.task_execution_id
        )
        if not directory.exists():
            return ()
        receipts = []
        seen = set()
        for path in sorted(directory.iterdir(), key=lambda item: item.name):
            if not path.is_file() or path.suffix != ".json":
                raise FinalLedgerCorruptionError(
                    "auxiliary cleanup receipts contain an unexpected entry"
                )
            try:
                receipt = AuxiliaryCleanupReceipt.model_validate_json(
                    _read_pinned_regular_file(
                        path,
                        max_bytes=_MAX_FINAL_AUXILIARY_RECORD_BYTES,
                    )
                )
                receipt.validate_against_manifest(manifest)
            except Exception as exc:
                raise FinalLedgerCorruptionError(
                    "invalid auxiliary cleanup receipt"
                ) from exc
            expected_name = f"{receipt.root_kind.value}.json"
            if path.name != expected_name or receipt.root_kind in seen:
                raise FinalLedgerCorruptionError(
                    "auxiliary cleanup receipt identity is duplicated"
                )
            seen.add(receipt.root_kind)
            receipts.append(receipt)
        receipts.sort(key=lambda item: AUXILIARY_ROOT_ORDER.index(item.root_kind))
        return tuple(receipts)

    def _ensure_auxiliary_cleanup_manifest_locked(
        self,
        record: FinalLedgerRecord,
    ) -> AuxiliaryCleanupManifest:
        existing = self._read_auxiliary_cleanup_manifest(record)
        if existing is not None:
            return existing
        try:
            cleanup = _AuxiliaryStoreCleanup(
                self.data_root,
                fault_injector=self.fault_injector,
            )
            targets = cleanup.inventory(record.task_execution_id)
        except AuxiliaryCleanupConflictError as exc:
            raise FinalLedgerConflictError(str(exc)) from exc
        except AuxiliaryCleanupCorruptionError as exc:
            raise FinalLedgerCorruptionError(str(exc)) from exc
        except (AuxiliaryCleanupError, OSError) as exc:
            raise StoreUnavailableError(
                "auxiliary cleanup inventory could not be frozen"
            ) from exc
        seed = canonical_sha256(
            {
                "final_record_id": record.final_record_id,
                "targets": [item.model_dump(mode="json") for item in targets],
            }
        )
        manifest = AuxiliaryCleanupManifest(
            manifest_id=f"aux-cleanup-{seed[:48]}",
            final_record_id=record.final_record_id,
            final_record_sha256=canonical_sha256(record),
            task_execution_id=record.task_execution_id,
            post_final_record_commit=True,
            retained_history_required=True,
            targets=targets,
            created_at_unix_ms=max(_now_ms(), record.finalized_at_unix_ms),
        )
        directory = self._auxiliary_cleanup_dir(record.task_execution_id)
        receipt_directory = self._auxiliary_cleanup_receipt_dir(
            record.task_execution_id
        )
        try:
            with _PinnedDirectoryAuthority(
                (directory, receipt_directory),
                create=True,
            ):
                _atomic_write_bytes(
                    self._auxiliary_cleanup_manifest_path(
                        record.task_execution_id
                    ),
                    canonical_json_bytes(manifest),
                    fault_injector=self.fault_injector,
                    stage="auxiliary_cleanup_manifest",
                )
        except Exception as exc:
            raise StoreUnavailableError(
                "auxiliary cleanup manifest could not be committed"
            ) from exc
        recovered = self._read_auxiliary_cleanup_manifest(record)
        if recovered != manifest:
            raise FinalLedgerCorruptionError(
                "auxiliary cleanup manifest failed read-after-write verification"
            )
        return recovered

    def _continue_auxiliary_cleanup_locked(
        self,
        record: FinalLedgerRecord,
    ) -> tuple[AuxiliaryCleanupReceipt, ...]:
        # Receipts attest disposition only. The single publication boundary in
        # _ensure_retained_history_ready_locked admits retained contents freshly.
        durable_record = self.load_record(record.task_execution_id)
        if durable_record != record:
            raise FinalLedgerConflictError(
                "auxiliary cleanup requires the immutable FinalLedgerRecord"
            )
        manifest = self._ensure_auxiliary_cleanup_manifest_locked(record)
        try:
            cleanup = _AuxiliaryStoreCleanup(
                self.data_root,
                fault_injector=self.fault_injector,
            )
        except (AuxiliaryCleanupError, OSError) as exc:
            raise StoreUnavailableError(
                "auxiliary cleanup authority is unavailable"
            ) from exc
        receipts = {
            item.root_kind: item
            for item in self._read_auxiliary_cleanup_receipts(manifest)
        }
        for target in manifest.targets:
            retain_history = bool(
                manifest.retained_history_required
                and target.root_kind is not AuxiliaryRootKind.EFFECT_QUEUE
            )
            existing = receipts.get(target.root_kind)
            if existing is not None:
                try:
                    cleanup.verify_target_disposition(
                        execution_id=record.task_execution_id,
                        target=target,
                        retain_history=retain_history,
                    )
                except AuxiliaryCleanupConflictError as exc:
                    raise FinalLedgerConflictError(str(exc)) from exc
                except AuxiliaryCleanupCorruptionError as exc:
                    raise FinalLedgerCorruptionError(str(exc)) from exc
                except AuxiliaryCleanupError as exc:
                    raise StoreUnavailableError(str(exc)) from exc
                except OSError as exc:
                    raise StoreUnavailableError(
                        "auxiliary cleanup absence verification failed"
                    ) from exc
                continue
            try:
                item_count = cleanup.cleanup_target(
                    execution_id=record.task_execution_id,
                    target=target,
                    retain_history=retain_history,
                )
            except AuxiliaryCleanupConflictError as exc:
                raise FinalLedgerConflictError(str(exc)) from exc
            except AuxiliaryCleanupCorruptionError as exc:
                raise FinalLedgerCorruptionError(str(exc)) from exc
            except AuxiliaryCleanupError as exc:
                raise StoreUnavailableError(str(exc)) from exc
            except OSError as exc:
                raise StoreUnavailableError(
                    "auxiliary cleanup did not complete"
                ) from exc
            committed_at = max(
                _now_ms(),
                manifest.created_at_unix_ms,
                *(item.committed_at_unix_ms for item in receipts.values()),
            )
            receipt_seed = canonical_sha256(
                [manifest.manifest_id, target.root_kind.value]
            )
            receipt = AuxiliaryCleanupReceipt(
                cleanup_receipt_id=f"aux-cleanup-receipt-{receipt_seed[:48]}",
                manifest_id=manifest.manifest_id,
                manifest_sha256=canonical_sha256(manifest),
                final_record_id=record.final_record_id,
                task_execution_id=record.task_execution_id,
                root_kind=target.root_kind,
                inventory_sha256=target.inventory_sha256,
                item_count=item_count,
                post_final_record_commit=True,
                verified_absent=True,
                committed_at_unix_ms=committed_at,
            )
            receipt_path = self._auxiliary_cleanup_receipt_dir(
                record.task_execution_id
            ) / f"{target.root_kind.value}.json"
            try:
                _atomic_write_bytes(
                    receipt_path,
                    canonical_json_bytes(receipt),
                    fault_injector=self.fault_injector,
                    stage="auxiliary_cleanup_receipt",
                )
            except Exception as exc:
                raise StoreUnavailableError(
                    "auxiliary cleanup receipt could not be committed"
                ) from exc
            receipts[target.root_kind] = receipt
        recovered = self._read_auxiliary_cleanup_receipts(manifest)
        expected_root_order = tuple(target.root_kind for target in manifest.targets)
        if tuple(item.root_kind for item in recovered) != expected_root_order:
            raise FinalLedgerCorruptionError(
                "auxiliary cleanup did not close every frozen root"
            )
        return recovered

    def load_auxiliary_cleanup(
        self,
        *,
        final_record_id: str,
    ) -> tuple[
        AuxiliaryCleanupManifest | None,
        tuple[AuxiliaryCleanupReceipt, ...],
    ]:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            record = self.record_by_final_id(final_record_id)
            with _WriterFileLock(
                self._execution_lock_path(record.task_execution_id)
            ):
                manifest = self._read_auxiliary_cleanup_manifest(record)
                if manifest is None:
                    return None, ()
                return manifest, self._read_auxiliary_cleanup_receipts(manifest)

    def _ensure_retained_history_ready_locked(
        self,
        *,
        record: FinalLedgerRecord,
        task_store: TaskExecutionStore,
        auxiliary_manifest: AuxiliaryCleanupManifest,
        auxiliary_receipts: tuple[AuxiliaryCleanupReceipt, ...],
        admitted_seal: TaskLedgerSeal | None = None,
    ) -> RetainedTaskHistoryManifest | None:
        if not auxiliary_manifest.retained_history_required:
            return None
        if tuple(item.root_kind for item in auxiliary_receipts) != tuple(
            item.root_kind for item in auxiliary_manifest.targets
        ):
            raise FinalLedgerCorruptionError(
                "retained history requires every auxiliary disposition receipt"
            )
        cleanup = _AuxiliaryStoreCleanup(self.data_root)
        inventories = []
        for target in auxiliary_manifest.targets:
            retained = target.root_kind is not AuxiliaryRootKind.EFFECT_QUEUE
            try:
                cleanup.verify_target_absent(
                    execution_id=record.task_execution_id,
                    target=target,
                    retain_history=retained,
                )
            except AuxiliaryCleanupConflictError as exc:
                raise FinalLedgerConflictError(str(exc)) from exc
            except AuxiliaryCleanupCorruptionError as exc:
                raise FinalLedgerCorruptionError(str(exc)) from exc
            except (AuxiliaryCleanupError, OSError) as exc:
                raise StoreUnavailableError(str(exc)) from exc
            inventories.append(
                RetainedHistoryInventory(
                    root_kind=target.root_kind.value,
                    item_keys=target.item_keys,
                    retained=retained,
                    inventory_sha256=target.inventory_sha256,
                )
            )

        seal = (
            admitted_seal
            if admitted_seal is not None
            else task_store._validate_finalization_seal(record)
        )
        expected_inventory = tuple(inventories)
        existing = self._read_retained_history_manifest(record)
        if existing is not None:
            if (
                existing.execution_sha256
                != self.execution_hash(record.task_execution_id)
                or existing.task_ledger_sequence != seal.ledger_sequence
                or existing.task_ledger_transaction_sha256
                != seal.transaction_sha256
                or existing.task_generation != seal.generation
                or existing.auxiliary_inventory != expected_inventory
            ):
                raise FinalLedgerCorruptionError(
                    "retained task history manifest changed after publication"
                )
        manifest = existing or RetainedTaskHistoryManifest(
            task_execution_id=record.task_execution_id,
            execution_sha256=self.execution_hash(record.task_execution_id),
            final_record_id=record.final_record_id,
            final_record_sha256=canonical_sha256(record),
            task_ledger_sequence=seal.ledger_sequence,
            task_ledger_transaction_sha256=seal.transaction_sha256,
            task_generation=seal.generation,
            auxiliary_inventory=expected_inventory,
            history_ready=True,
            retained_at_unix_ms=max(
                _now_ms(),
                record.finalized_at_unix_ms,
                *(item.committed_at_unix_ms for item in auxiliary_receipts),
            ),
        )
        if admitted_seal is None:
            retained_store = task_store._open_retained_history_readonly_store(manifest)
            transactions = retained_store.read_transactions(record.task_execution_id)
            if not transactions:
                raise FinalLedgerCorruptionError("retained task history is empty")
            head = transactions[-1]
            if (
                head.sequence != seal.ledger_sequence
                or head.transaction_sha256 != seal.transaction_sha256
                or head.generation != seal.generation
            ):
                raise FinalLedgerCorruptionError(
                    "retained task history disagrees with its finalization seal"
                )
        if existing is not None:
            return existing
        try:
            _atomic_write_bytes(
                self._retained_history_manifest_path(record.task_execution_id),
                canonical_json_bytes(manifest),
                fault_injector=self.fault_injector,
                stage="retained_history_manifest",
            )
        except Exception as exc:
            raise StoreUnavailableError(
                "retained task history manifest could not be committed"
            ) from exc
        recovered = self._read_retained_history_manifest(record)
        if recovered != manifest:
            raise FinalLedgerCorruptionError(
                "retained task history manifest failed read-after-write verification"
            )
        return recovered

    def _auxiliary_cleanup_is_complete(self, record: FinalLedgerRecord) -> bool:
        manifest = self._read_auxiliary_cleanup_manifest(record)
        if manifest is None:
            return False
        receipts = self._read_auxiliary_cleanup_receipts(manifest)
        return tuple(item.root_kind for item in receipts) == tuple(
            target.root_kind for target in manifest.targets
        )

    @staticmethod
    def _base_continuation(record: FinalLedgerRecord) -> CleanupContinuation:
        return CleanupContinuation(
            schema_version=STORE_SCHEMA_VERSION,
            cleanup_continuation_id=record.cleanup_continuation_id,
            final_record_id=record.final_record_id,
            final_record_sha256=canonical_sha256(record),
            task_execution_id=record.task_execution_id,
            owner=record.owner,
            post_final_record_commit=True,
            state=CleanupContinuationState.PENDING,
            generation=1,
            cleanup_targets=record.pending_cleanup_targets,
            pending_target_refs=tuple(
                target.target_ref for target in record.pending_cleanup_targets
            ),
            completed_bindings=(),
            last_committed_sequence=record.last_ledger_sequence + 1,
            created_at_unix_ms=record.finalized_at_unix_ms,
            updated_at_unix_ms=record.finalized_at_unix_ms,
            completed_at_unix_ms=None,
            committed_by_controller=True,
        )

    def _read_receipts(self, record: FinalLedgerRecord) -> tuple[CleanupReceipt, ...]:
        directory = self._receipt_dir(record.task_execution_id)
        if not directory.exists():
            return ()
        receipts: list[CleanupReceipt] = []
        seen_sequences: set[int] = set()
        for path in sorted(directory.glob("*.json")):
            try:
                receipt = CleanupReceipt.model_validate_json(
                    _read_pinned_regular_file(
                        path,
                        max_bytes=_MAX_FINAL_AUXILIARY_RECORD_BYTES,
                    )
                )
            except Exception as exc:
                raise FinalLedgerCorruptionError(
                    f"invalid cleanup receipt {path.name}"
                ) from exc
            expected_name = (
                f"{receipt.committed_sequence:020d}-{canonical_sha256(receipt)}.json"
            )
            if path.name != expected_name:
                raise FinalLedgerCorruptionError("cleanup receipt filename is invalid")
            if receipt.final_record_id != record.final_record_id:
                raise FinalLedgerCorruptionError(
                    "cleanup receipt belongs to another final record"
                )
            if receipt.committed_sequence in seen_sequences:
                raise FinalLedgerCorruptionError(
                    "cleanup receipt sequence is duplicated"
                )
            seen_sequences.add(receipt.committed_sequence)
            receipts.append(receipt)
        receipts.sort(key=lambda item: item.committed_sequence)
        return tuple(receipts)

    @staticmethod
    def _apply_receipt(
        continuation: CleanupContinuation,
        receipt: CleanupReceipt,
        record: FinalLedgerRecord,
    ) -> CleanupContinuation:
        if receipt.committed_sequence != continuation.last_committed_sequence + 1:
            raise FinalLedgerCorruptionError("cleanup receipt sequence has a fact gap")
        if receipt.target.target_ref not in continuation.pending_target_refs:
            raise FinalLedgerCorruptionError(
                "cleanup target is completed more than once"
            )
        pending = tuple(
            ref
            for ref in continuation.pending_target_refs
            if ref != receipt.target.target_ref
        )
        bindings = (
            *continuation.completed_bindings,
            CleanupCompletion(
                target_ref=receipt.target.target_ref,
                cleanup_receipt_id=receipt.cleanup_receipt_id,
            ),
        )
        completed = not pending
        updated = continuation.model_copy(
            update={
                "state": (
                    CleanupContinuationState.COMPLETED
                    if completed
                    else CleanupContinuationState.RUNNING
                ),
                "pending_target_refs": pending,
                "completed_bindings": bindings,
                "last_committed_sequence": receipt.committed_sequence,
                "updated_at_unix_ms": receipt.committed_at_unix_ms,
                "completed_at_unix_ms": (
                    receipt.committed_at_unix_ms if completed else None
                ),
            }
        )
        receipt.validate_against_continuation(
            continuation=updated,
            final_record=record,
        )
        return updated

    def _rebuild_cleanup_continuation_locked(
        self,
        record: FinalLedgerRecord,
    ) -> CleanupContinuation:
        continuation = self._base_continuation(record)
        for receipt in self._read_receipts(record):
            continuation = self._apply_receipt(continuation, receipt, record)
        continuation.validate_against_final_record(final_record=record)
        try:
            _atomic_write_bytes_if_changed(
                self.continuation_path(record.task_execution_id),
                canonical_json_bytes(continuation),
                fault_injector=self.fault_injector,
                stage="cleanup_continuation",
            )
        except Exception:
            # This is a disposable projection of immutable cleanup receipts.
            # Receipt authority remains usable and the next read rebuilds it.
            pass
        return continuation

    def rebuild_cleanup_continuation(
        self,
        record: FinalLedgerRecord,
    ) -> CleanupContinuation:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            with _WriterFileLock(
                self._execution_lock_path(record.task_execution_id)
            ):
                return self._rebuild_cleanup_continuation_locked(record)

    def load_cleanup_continuation(
        self,
        record: FinalLedgerRecord,
    ) -> CleanupContinuation:
        # Receipt files are the immutable cleanup facts. Re-folding on every
        # load makes a receipt-written/projection-not-advanced crash harmless.
        return self.rebuild_cleanup_continuation(record)

    def _complete_cleanup_target_locked(
        self,
        *,
        record: FinalLedgerRecord,
        target_ref: str,
        allow_name_lease: bool,
        allow_task_execution: bool = False,
        disposition: CleanupReceiptDisposition = CleanupReceiptDisposition.RELEASED,
        outcome_known: bool = True,
        responsibility_receipt_ref: str | None = None,
        error: ErrorEnvelope | None = None,
        committed_at_unix_ms: int | None = None,
    ) -> CleanupReceipt:
        continuation = self._rebuild_cleanup_continuation_locked(record)
        existing_binding = next(
            (
                binding
                for binding in continuation.completed_bindings
                if binding.target_ref == target_ref
            ),
            None,
        )
        if existing_binding is not None:
            receipt = next(
                item
                for item in self._read_receipts(record)
                if item.cleanup_receipt_id == existing_binding.cleanup_receipt_id
            )
            return receipt
        target = next(
            (
                item
                for item in continuation.cleanup_targets
                if item.target_ref == target_ref
            ),
            None,
        )
        if target is None:
            raise FinalLedgerConflictError("cleanup target is not in the frozen plan")
        if target.target_kind is CleanupTargetKind.NAME_LEASE and not allow_name_lease:
            raise FinalLedgerConflictError(
                "name lease cleanup requires durable allocator release"
            )
        if (
            target.target_kind is CleanupTargetKind.TASK_EXECUTION
            and not allow_task_execution
        ):
            raise FinalLedgerConflictError(
                "TaskExecution cleanup requires durable live-state deletion"
            )
        at = _now_ms() if committed_at_unix_ms is None else committed_at_unix_ms
        if at < continuation.updated_at_unix_ms:
            raise FinalLedgerConflictError("cleanup receipt time is stale")
        receipt_seed = canonical_sha256([record.final_record_id, target.target_ref])
        receipt = CleanupReceipt(
            schema_version=STORE_SCHEMA_VERSION,
            cleanup_receipt_id=f"cleanup-receipt-{receipt_seed[:48]}",
            cleanup_continuation_id=record.cleanup_continuation_id,
            final_record_id=record.final_record_id,
            task_execution_id=record.task_execution_id,
            target=target,
            post_final_record_commit=True,
            disposition=disposition,
            outcome_known=outcome_known,
            responsibility_receipt_ref=responsibility_receipt_ref,
            error=error,
            committed_sequence=continuation.last_committed_sequence + 1,
            committed_at_unix_ms=at,
            committed_by_controller=True,
        )
        updated = self._apply_receipt(continuation, receipt, record)
        directory = self._receipt_dir(record.task_execution_id)
        path = directory / (
            f"{receipt.committed_sequence:020d}-{canonical_sha256(receipt)}.json"
        )
        try:
            _atomic_write_bytes(
                path,
                canonical_json_bytes(receipt),
                fault_injector=self.fault_injector,
                stage="cleanup_receipt",
            )
            _atomic_write_bytes(
                self.continuation_path(record.task_execution_id),
                canonical_json_bytes(updated),
                fault_injector=self.fault_injector,
                stage="cleanup_continuation",
            )
        except Exception as exc:
            raise StoreUnavailableError() from exc
        return receipt

    def complete_cleanup_target(
        self,
        *,
        final_record_id: str,
        target_ref: str,
        disposition: CleanupReceiptDisposition = CleanupReceiptDisposition.RELEASED,
        outcome_known: bool = True,
        responsibility_receipt_ref: str | None = None,
        error: ErrorEnvelope | None = None,
        committed_at_unix_ms: int | None = None,
    ) -> CleanupReceipt:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            return self._complete_cleanup_target_startup_gate_held(
                final_record_id=final_record_id,
                target_ref=target_ref,
                disposition=disposition,
                outcome_known=outcome_known,
                responsibility_receipt_ref=responsibility_receipt_ref,
                error=error,
                committed_at_unix_ms=committed_at_unix_ms,
            )

    def _complete_cleanup_target_startup_gate_held(
        self,
        *,
        final_record_id: str,
        target_ref: str,
        disposition: CleanupReceiptDisposition,
        outcome_known: bool,
        responsibility_receipt_ref: str | None,
        error: ErrorEnvelope | None,
        committed_at_unix_ms: int | None,
        record: FinalLedgerRecord | None = None,
    ) -> CleanupReceipt:
        record = (
            record if record is not None else self.record_by_final_id(final_record_id)
        )
        if record.final_record_id != final_record_id:
            raise FinalLedgerConflictError("cleanup received another final record")
        planned_target = next(
            (
                target
                for target in record.pending_cleanup_targets
                if target.target_ref == target_ref
            ),
            None,
        )
        if planned_target is None:
            raise FinalLedgerConflictError("cleanup target is not in the frozen plan")
        if planned_target.target_kind in {
            CleanupTargetKind.TASK_EXECUTION,
            CleanupTargetKind.NAME_LEASE,
        }:
            raise FinalLedgerConflictError(
                "TaskExecution and name cleanup require their dedicated paths"
            )
        with _WriterFileLock(self._execution_lock_path(record.task_execution_id)):
            durable_record = self.load_record(record.task_execution_id)
            if (
                durable_record is None
                or durable_record.final_record_id != final_record_id
            ):
                raise FinalLedgerConflictError("FinalLedger changed during cleanup")
            return self._complete_cleanup_target_locked(
                record=durable_record,
                target_ref=target_ref,
                allow_name_lease=False,
                allow_task_execution=False,
                disposition=disposition,
                outcome_known=outcome_known,
                responsibility_receipt_ref=responsibility_receipt_ref,
                error=error,
                committed_at_unix_ms=committed_at_unix_ms,
            )

    def continue_live_cleanup(
        self,
        *,
        final_record_id: str,
        task_store: TaskExecutionStore,
    ) -> bool:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            return self._continue_live_cleanup_startup_gate_held(
                final_record_id=final_record_id,
                task_store=task_store,
            )

    def _continue_live_cleanup_startup_gate_held(
        self,
        *,
        final_record_id: str,
        task_store: TaskExecutionStore,
        startup_source_head_sha256: str | None = None,
        record: FinalLedgerRecord | None = None,
        admit_live_handoff: bool = False,
    ) -> bool:
        if task_store.data_root != self.data_root:
            raise FinalLedgerConflictError(
                "FinalLedger and live task stores use different canonical roots"
            )
        record = (
            record if record is not None else self.record_by_final_id(final_record_id)
        )
        if record.final_record_id != final_record_id:
            raise FinalLedgerConflictError("live cleanup received another final record")
        with _WriterFileLock(self._execution_lock_path(record.task_execution_id)):
            durable_record = self.load_record(record.task_execution_id)
            if (
                durable_record is None
                or durable_record.final_record_id != final_record_id
            ):
                raise FinalLedgerConflictError(
                    "FinalLedger changed during live cleanup"
                )
            if not self.all_post_final_children_settled(durable_record):
                # The immutable Main result is already public. Keep the sealed
                # task and Child runtime authorities only until every exact
                # obligation has a finite post-final closure receipt.
                return False
            continuation = self._rebuild_cleanup_continuation_locked(durable_record)
            task_target = next(
                (
                    target
                    for target in continuation.cleanup_targets
                    if target.target_kind is CleanupTargetKind.TASK_EXECUTION
                    and target.target_ref == durable_record.task_execution_id
                ),
                None,
            )
            name_target = next(
                (
                    target
                    for target in continuation.cleanup_targets
                    if target.target_kind is CleanupTargetKind.NAME_LEASE
                    and target.target_ref == durable_record.main_agent.name_lease_id
                ),
                None,
            )
            if task_target is None or name_target is None:
                raise FinalLedgerCorruptionError(
                    "FinalLedger lacks its TaskExecution or MainAgent name target"
                )
            allowed_pending = {task_target.target_ref, name_target.target_ref}
            if any(
                target_ref not in allowed_pending
                for target_ref in continuation.pending_target_refs
            ):
                return False
            task_pending = task_target.target_ref in continuation.pending_target_refs
            name_pending = name_target.target_ref in continuation.pending_target_refs
            if task_pending and not name_pending:
                raise FinalLedgerConflictError(
                    "MainAgent name was released before TaskExecution cleanup"
                )
            auxiliary_receipts = self._continue_auxiliary_cleanup_locked(
                durable_record
            )
            auxiliary_manifest = self._read_auxiliary_cleanup_manifest(
                durable_record
            )
            if auxiliary_manifest is None:
                raise FinalLedgerCorruptionError(
                    "auxiliary cleanup lost its immutable manifest"
                )
            with task_store._retire_live_task_after_finalization(
                durable_record,
                retain_history=auxiliary_manifest.retained_history_required,
                startup_source_head_sha256=startup_source_head_sha256,
                admit_live_handoff=admit_live_handoff,
            ) as admitted_seal:
                self._ensure_retained_history_ready_locked(
                    record=durable_record,
                    task_store=task_store,
                    auxiliary_manifest=auxiliary_manifest,
                    auxiliary_receipts=auxiliary_receipts,
                    admitted_seal=admitted_seal,
                )
            if task_pending:
                self._complete_cleanup_target_locked(
                    record=durable_record,
                    target_ref=task_target.target_ref,
                    allow_name_lease=False,
                    allow_task_execution=True,
                    committed_at_unix_ms=max(
                        _now_ms(),
                        continuation.updated_at_unix_ms,
                        *(
                            receipt.committed_at_unix_ms
                            for receipt in auxiliary_receipts
                        ),
                    ),
                )
            return True

    def complete_main_name_lease(
        self,
        *,
        final_record_id: str,
        identity_allocator,
        committed_at_unix_ms: int | None = None,
    ) -> CleanupReceipt:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            return self._complete_main_name_lease_startup_gate_held(
                final_record_id=final_record_id,
                identity_allocator=identity_allocator,
                committed_at_unix_ms=committed_at_unix_ms,
            )

    def _complete_main_name_lease_startup_gate_held(
        self,
        *,
        final_record_id: str,
        identity_allocator,
        committed_at_unix_ms: int | None,
        startup_source_head_sha256: str | None = None,
        record: FinalLedgerRecord | None = None,
    ) -> CleanupReceipt:
        if getattr(identity_allocator, "data_root", None) != self.data_root:
            raise FinalLedgerConflictError(
                "FinalLedger and identity allocator use different canonical roots"
            )
        record = (
            record if record is not None else self.record_by_final_id(final_record_id)
        )
        if record.final_record_id != final_record_id:
            raise FinalLedgerConflictError("name cleanup received another final record")
        if startup_source_head_sha256 is None:
            continuation = self.load_cleanup_continuation(record)
        else:
            with _WriterFileLock(
                self._execution_lock_path(record.task_execution_id)
            ):
                continuation = self._rebuild_cleanup_continuation_locked(record)
        target = next(
            (
                item
                for item in continuation.cleanup_targets
                if item.target_kind is CleanupTargetKind.NAME_LEASE
                and item.target_ref == record.main_agent.name_lease_id
            ),
            None,
        )
        if target is None:
            raise FinalLedgerCorruptionError(
                "FinalLedger lacks its MainAgent name cleanup target"
            )
        existing_binding = next(
            (
                binding
                for binding in continuation.completed_bindings
                if binding.target_ref == target.target_ref
            ),
            None,
        )
        if existing_binding is not None:
            return next(
                receipt
                for receipt in self._read_receipts(record)
                if receipt.cleanup_receipt_id == existing_binding.cleanup_receipt_id
            )
        remaining_before_name = tuple(
            ref for ref in continuation.pending_target_refs if ref != target.target_ref
        )
        if remaining_before_name:
            raise FinalLedgerConflictError(
                "MainAgent name remains reserved until all other live cleanup closes"
            )
        at = _now_ms() if committed_at_unix_ms is None else committed_at_unix_ms
        release_values = {
            "namespace": record.main_agent.identity.agent_authority_namespace,
            "lease_id": record.main_agent.name_lease_id,
            "reason": NameLeaseReleaseReason.FINAL_LEDGER_CLEANUP_COMPLETE,
            "released_at_unix_ms": at,
            "final_store": _FinalStoreEvidenceProxy(self, record),
            "final_record_id": record.final_record_id,
            "task_store": None,
            "child_result_ref": None,
        }
        if startup_source_head_sha256 is None:
            released = identity_allocator.release_name(**release_values)
            durable_lease = identity_allocator.load_projection(
                record.main_agent.identity.agent_authority_namespace
            ).lease_by_id(record.main_agent.name_lease_id)
        else:
            with identity_allocator._startup_gate.recovery_mutation_fence(
                operation="identity.finalization.release",
                target_ref=record.task_execution_id,
                source_head_sha256=startup_source_head_sha256,
            ):
                released = identity_allocator._release_name_unfenced(
                    **release_values
                )
                durable_lease = identity_allocator._rebuild_projection_unfenced(
                    record.main_agent.identity.agent_authority_namespace
                ).lease_by_id(record.main_agent.name_lease_id)
        if released.state is not NameLeaseState.RELEASED or durable_lease != released:
            raise FinalLedgerConflictError(
                "MainAgent name release was not committed to allocator authority"
            )
        try:
            if self.fault_injector is not None:
                self.fault_injector(
                    "main_name_release.after_allocator_commit",
                    self.continuation_path(record.task_execution_id),
                )
        except Exception as exc:
            raise StoreUnavailableError() from exc
        with _WriterFileLock(self._execution_lock_path(record.task_execution_id)):
            durable_record = self.load_record(record.task_execution_id)
            if (
                durable_record is None
                or durable_record.final_record_id != final_record_id
            ):
                raise FinalLedgerConflictError(
                    "FinalLedger changed during name cleanup"
                )
            return self._complete_cleanup_target_locked(
                record=durable_record,
                target_ref=target.target_ref,
                allow_name_lease=True,
                allow_task_execution=False,
                committed_at_unix_ms=at,
            )

    def main_name_release_evidence(
        self,
        *,
        final_record_id: str,
        namespace: str,
        lease_id: str,
    ) -> MainNameReleaseEvidence:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            return self._main_name_release_evidence_startup_gate_held(
                final_record_id=final_record_id,
                namespace=namespace,
                lease_id=lease_id,
            )

    def _main_name_release_evidence_startup_gate_held(
        self,
        *,
        final_record_id: str,
        namespace: str,
        lease_id: str,
        record: FinalLedgerRecord | None = None,
    ) -> MainNameReleaseEvidence:
        record = (
            record if record is not None else self.record_by_final_id(final_record_id)
        )
        if record.final_record_id != final_record_id:
            raise FinalLedgerConflictError("name release received another final record")
        with _WriterFileLock(self._execution_lock_path(record.task_execution_id)):
            durable_record = self.load_record(record.task_execution_id)
            if (
                durable_record is None
                or durable_record.final_record_id != final_record_id
            ):
                raise FinalLedgerConflictError("FinalLedger release evidence changed")
            if (
                durable_record.main_agent.identity.agent_authority_namespace
                != namespace
                or durable_record.main_agent.name_lease_id != lease_id
            ):
                raise FinalLedgerConflictError(
                    "FinalLedger does not bind this scoped MainAgent name lease"
                )
            continuation = self._rebuild_cleanup_continuation_locked(durable_record)
            name_target = next(
                (
                    target
                    for target in continuation.cleanup_targets
                    if target.target_kind is CleanupTargetKind.NAME_LEASE
                    and target.target_ref == lease_id
                ),
                None,
            )
            if name_target is None:
                raise FinalLedgerConflictError(
                    "FinalLedger lacks its MainAgent name cleanup target"
                )
            manifest = self._read_auxiliary_cleanup_manifest(durable_record)
            if manifest is None:
                raise FinalLedgerConflictError(
                    "auxiliary cleanup must close before MainAgent name release"
                )
            auxiliary_receipts = self._read_auxiliary_cleanup_receipts(manifest)
            if tuple(
                receipt.root_kind for receipt in auxiliary_receipts
            ) != tuple(target.root_kind for target in manifest.targets):
                raise FinalLedgerConflictError(
                    "all auxiliary roots must close before MainAgent name release"
                )
            task_target = next(
                (
                    target
                    for target in continuation.cleanup_targets
                    if target.target_kind is CleanupTargetKind.TASK_EXECUTION
                    and target.target_ref == durable_record.task_execution_id
                ),
                None,
            )
            if task_target is None:
                raise FinalLedgerConflictError(
                    "FinalLedger lacks its TaskExecution cleanup target"
                )
            task_binding = next(
                (
                    binding
                    for binding in continuation.completed_bindings
                    if binding.target_ref == task_target.target_ref
                ),
                None,
            )
            task_receipt = next(
                (
                    receipt
                    for receipt in self._read_receipts(durable_record)
                    if task_binding is not None
                    and receipt.cleanup_receipt_id
                    == task_binding.cleanup_receipt_id
                ),
                None,
            )
            if (
                task_receipt is None
                or task_receipt.target != task_target
                or task_receipt.disposition is not CleanupReceiptDisposition.RELEASED
                or not task_receipt.outcome_known
            ):
                raise FinalLedgerConflictError(
                    "TaskExecution cleanup receipt must close before name release"
                )
            if continuation.pending_target_refs == (lease_id,):
                release_sequence = continuation.last_committed_sequence
            elif continuation.pending_target_refs == ():
                name_binding = next(
                    (
                        binding
                        for binding in continuation.completed_bindings
                        if binding.target_ref == lease_id
                    ),
                    None,
                )
                if name_binding is None:
                    raise FinalLedgerConflictError(
                        "completed cleanup lacks its MainAgent name receipt"
                    )
                name_receipt = next(
                    (
                        receipt
                        for receipt in self._read_receipts(durable_record)
                        if receipt.cleanup_receipt_id == name_binding.cleanup_receipt_id
                    ),
                    None,
                )
                if name_receipt is None:
                    raise FinalLedgerCorruptionError(
                        "MainAgent name cleanup receipt binding is missing"
                    )
                release_sequence = name_receipt.committed_sequence - 1
            else:
                raise FinalLedgerConflictError(
                    "all non-name cleanup targets must close before name release"
                )
            if task_receipt.committed_sequence != release_sequence:
                raise FinalLedgerConflictError(
                    "TaskExecution cleanup must immediately precede name release"
                )
            return MainNameReleaseEvidence(
                schema_version=STORE_SCHEMA_VERSION,
                final_record_id=durable_record.final_record_id,
                final_record_sha256=canonical_sha256(durable_record),
                cleanup_continuation_id=continuation.cleanup_continuation_id,
                cleanup_last_sequence=release_sequence,
                task_execution_id=durable_record.task_execution_id,
                agent_authority_namespace=namespace,
                name_lease_id=lease_id,
            )

    def recover_finalizations(
        self,
        *,
        task_store: TaskExecutionStore,
        lifecycle_controller=None,
        identity_allocator=None,
        candidate_verifier=None,
        candidate_session_releaser=None,
    ) -> tuple[FinalizationRecoveryItem, ...]:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            return self._recover_finalizations_startup_gate_held(
                task_store=task_store,
                lifecycle_controller=lifecycle_controller,
                identity_allocator=identity_allocator,
                candidate_verifier=candidate_verifier,
                candidate_session_releaser=candidate_session_releaser,
            )

    def recover_execution(
        self,
        execution_id: str,
        *,
        task_store: TaskExecutionStore,
        lifecycle_controller=None,
        identity_allocator=None,
        candidate_verifier=None,
        candidate_session_releaser=None,
    ) -> FinalizationRecoveryItem | None:
        """Recover only one TaskExecution outside the startup-wide sweep."""

        if not execution_id:
            raise FinalLedgerConflictError("finalization recovery execution ID is empty")
        with self._startup_gate.runtime_fence(), self._storage_authority():
            recovered = self._recover_finalizations_startup_gate_held(
                task_store=task_store,
                lifecycle_controller=lifecycle_controller,
                identity_allocator=identity_allocator,
                candidate_verifier=candidate_verifier,
                candidate_session_releaser=candidate_session_releaser,
                execution_id=execution_id,
            )
        if len(recovered) > 1:
            raise FinalLedgerCorruptionError(
                "single-Task finalization recovery returned multiple records"
            )
        return recovered[0] if recovered else None

    def _recover_finalizations_for_startup(
        self,
        *,
        task_store: TaskExecutionStore,
        source_head_sha256: str,
        lifecycle_controller=None,
        identity_allocator=None,
        candidate_verifier=None,
        candidate_session_releaser=None,
    ) -> tuple[FinalizationRecoveryItem, ...]:
        if (
            self._startup_finalization_source_head_sha256(
                task_store=task_store
            )
            != source_head_sha256
        ):
            raise FinalLedgerConflictError(
                "startup finalization source head changed"
            )
        with (
            self._startup_gate.recovery_mutation_fence(
                operation="final.finalizations.recover",
                target_ref=self._startup_target_ref(),
                source_head_sha256=source_head_sha256,
            ),
            self._storage_authority(),
        ):
            return self._recover_finalizations_startup_gate_held(
                task_store=task_store,
                startup_source_head_sha256=source_head_sha256,
                lifecycle_controller=lifecycle_controller,
                identity_allocator=identity_allocator,
                candidate_verifier=candidate_verifier,
                candidate_session_releaser=candidate_session_releaser,
            )

    def _recover_candidate_startup_gate_held(
        self,
        candidate: FinalLedgerCandidate,
        *,
        task_store: TaskExecutionStore,
        lifecycle_controller,
        candidate_verifier,
        candidate_session_releaser,
        startup_source_head_sha256: str | None,
    ) -> FinalLedgerRecord:
        if candidate_verifier is None:
            raise FinalLedgerConflictError(
                "FinalLedger candidate recovery lacks its canonical fact verifier"
            )
        candidate_verifier(candidate)
        return self._complete_candidate_startup_gate_held(
            candidate,
            task_store=task_store,
            lifecycle_controller=lifecycle_controller,
            candidate_session_releaser=candidate_session_releaser,
            startup_source_head_sha256=startup_source_head_sha256,
        )

    def _complete_prepared_candidate(
        self,
        candidate: FinalLedgerCandidate,
        *,
        task_store: TaskExecutionStore,
        lifecycle_controller,
        identity_allocator,
        candidate_verifier,
        candidate_session_releaser,
    ) -> FinalizationRecoveryItem:
        """Continue this call's admitted candidate, not a recovery snapshot."""
        with self._startup_gate.runtime_fence(), self._storage_authority():
            if self.load_record(candidate.task_execution_id) is not None:
                raise FinalLedgerConflictError(
                    "prepared finalization requires cold admission of an existing final record"
                )
            durable = self.load_final_candidate(
                execution_id=candidate.task_execution_id,
                candidate_id=candidate.candidate_id,
            )
            if durable != candidate:
                raise FinalLedgerConflictError(
                    "prepared finalization lost its durable candidate"
                )
            candidate_verifier(durable)
            record = self._complete_candidate_startup_gate_held(
                candidate,
                task_store=task_store,
                lifecycle_controller=lifecycle_controller,
                candidate_session_releaser=candidate_session_releaser,
                startup_source_head_sha256=None,
            )
            return self._complete_records_startup_gate_held(
                (record,), task_store=task_store,
                identity_allocator=identity_allocator,
                startup_source_head_sha256=None,
                admit_live_handoff=True,
            )[0]

    def _complete_candidate_startup_gate_held(
        self,
        candidate: FinalLedgerCandidate,
        *,
        task_store: TaskExecutionStore,
        lifecycle_controller,
        candidate_session_releaser,
        startup_source_head_sha256: str | None,
    ) -> FinalLedgerRecord:
        visible = self.load_record(candidate.task_execution_id)
        if candidate_session_releaser is None:
            raise FinalLedgerConflictError(
                "FinalLedger candidate recovery lacks its physical session releaser"
            )
        candidate_session_releaser(candidate.task_execution_id)
        if visible is not None:
            if visible != candidate.record:
                raise FinalLedgerConflictError(
                    "durable candidate conflicts with the visible FinalLedger"
                )
        else:
            if not task_store.has_live_task(candidate.task_execution_id):
                raise FinalLedgerCorruptionError(
                    "FinalLedger candidate lost both live and final authority"
                )
            if lifecycle_controller is None:
                raise FinalLedgerConflictError(
                    "FinalLedger candidate recovery requires the canonical lifecycle"
                )
            from ..lifecycle import LifecycleController

            if (
                type(lifecycle_controller) is not LifecycleController
                or lifecycle_controller.task_store is not task_store
                or lifecycle_controller.data_root != self.data_root
            ):
                raise FinalLedgerConflictError(
                    "candidate recovery received another lifecycle authority"
                )
            record_timeline_event(
                "finalization.task-terminal-commit-begin",
                caller="main",
                outcome="started",
                critical=True,
            )
            try:
                lifecycle_controller.commit_terminal_from_final_candidate(
                    candidate.task_execution_id,
                    final_store=self,
                    candidate_id=candidate.candidate_id,
                    command_id=candidate.terminal_command_id,
                    _startup_source_head_sha256=startup_source_head_sha256,
                )
            except Exception:
                record_timeline_event(
                    "finalization.task-terminal-commit-end",
                    caller="main",
                    outcome="failed",
                    block_reason_code="terminal-commit-error",
                    critical=True,
                )
                raise
            record_timeline_event(
                "finalization.task-terminal-commit-end",
                caller="main",
                outcome="committed",
                critical=True,
            )
            terminal = lifecycle_controller.read_lifecycle_view(
                candidate.task_execution_id
            )
            if (
                terminal.task_execution.lifecycle_state
                is not TaskLifecycleState.TERMINAL
                or terminal.task_execution.final_ledger_record_id
                != candidate.final_record_id
                or terminal.task_execution.ledger_sequence
                != candidate.record.last_ledger_sequence
                or terminal.main_agent.state is not AgentLogicalState.TERMINAL
            ):
                raise FinalLedgerConflictError(
                    "candidate recovery did not commit its exact terminal snapshots"
                )
        record = self._commit_final_record_startup_gate_held(
            candidate.record,
            task_store=task_store,
            startup_source_head_sha256=startup_source_head_sha256,
        )
        with _WriterFileLock(
            self._execution_lock_path(candidate.task_execution_id)
        ):
            self._delete_final_candidate_locked(candidate)
        return record

    def _recover_internal_cleanup_startup_gate_held(
        self,
        record: FinalLedgerRecord,
        *,
        task_store: TaskExecutionStore,
        identity_allocator,
        startup_source_head_sha256: str | None,
    ) -> CleanupContinuation:
        del identity_allocator, startup_source_head_sha256
        with _WriterFileLock(
            self._execution_lock_path(record.task_execution_id)
        ):
            continuation = self._rebuild_cleanup_continuation_locked(record)
        special_refs = {
            target.target_ref
            for target in record.pending_cleanup_targets
            if target.target_kind
            in {CleanupTargetKind.TASK_EXECUTION, CleanupTargetKind.NAME_LEASE}
        }
        if not any(
            target_ref not in special_refs
            for target_ref in continuation.pending_target_refs
        ):
            return continuation
        if not task_store.task_path(record.task_execution_id).is_dir():
            return continuation
        transactions = task_store.read_transactions(record.task_execution_id)
        projection, _inbox = task_store._current_task_projection_state(
            record.task_execution_id, transactions,
        )[1]
        task = projection.task_execution
        main = projection.main_agent
        if (
            task is None
            or main is None
            or task.lifecycle_state is not TaskLifecycleState.TERMINAL
            or task.final_ledger_record_id != record.final_record_id
            or main.state is not AgentLogicalState.TERMINAL
        ):
            raise FinalLedgerConflictError(
                "post-final cleanup lacks canonical terminal live snapshots"
            )
        sessions = {item.session_id: item for item in projection.agent_sessions}
        for target in record.pending_cleanup_targets:
            if target.target_kind in {
                CleanupTargetKind.TASK_EXECUTION,
                CleanupTargetKind.NAME_LEASE,
            }:
                continue
            allowed = False
            if target.target_kind is CleanupTargetKind.MAIN_AGENT:
                allowed = target.target_ref == record.main_agent.identity.agent_id
            elif target.target_kind is CleanupTargetKind.AGENT_SESSION:
                session = sessions.get(target.target_ref)
                allowed = bool(
                    session is not None
                    and session.state
                    in {AgentSessionState.RELEASED, AgentSessionState.LOST}
                    and session.owner.task_execution_id == record.task_execution_id
                    and session.owner.identity.as_ref()
                    == record.main_agent.identity.as_ref()
                )
            if not allowed:
                # Tool, temporary, or missing session cleanup needs its
                # own exact authority and must never be declared successful here.
                continue
            continuation = self._complete_cleanup_target_startup_gate_held(
                final_record_id=record.final_record_id,
                target_ref=target.target_ref,
                disposition=CleanupReceiptDisposition.RELEASED,
                outcome_known=True,
                responsibility_receipt_ref=None,
                error=None,
                committed_at_unix_ms=max(_now_ms(), record.finalized_at_unix_ms),
                record=record,
            )
            del continuation
        with _WriterFileLock(
            self._execution_lock_path(record.task_execution_id)
        ):
            continuation = self._rebuild_cleanup_continuation_locked(record)
        return continuation

    def _recover_finalizations_startup_gate_held(
        self,
        *,
        task_store: TaskExecutionStore,
        startup_source_head_sha256: str | None = None,
        lifecycle_controller=None,
        identity_allocator=None,
        candidate_verifier=None,
        candidate_session_releaser=None,
        execution_id: str | None = None,
    ) -> tuple[FinalizationRecoveryItem, ...]:
        if task_store.data_root != self.data_root:
            raise FinalLedgerConflictError(
                "FinalLedger and recovery task stores use different canonical roots"
            )
        candidates = (
            self.list_final_candidates()
            if execution_id is None
            else tuple(
                item
                for item in (self.load_final_candidate(execution_id=execution_id),)
                if item is not None
            )
        )
        for candidate in candidates:
            self._recover_candidate_startup_gate_held(
                candidate,
                task_store=task_store,
                lifecycle_controller=lifecycle_controller,
                candidate_verifier=candidate_verifier,
                candidate_session_releaser=candidate_session_releaser,
                startup_source_head_sha256=startup_source_head_sha256,
            )

        records = (
            self.list_records()
            if execution_id is None
            else tuple(
                item
                for item in (self.load_record(execution_id),)
                if item is not None
            )
        )
        return self._complete_records_startup_gate_held(
            records,
            task_store=task_store,
            identity_allocator=identity_allocator,
            startup_source_head_sha256=startup_source_head_sha256,
        )

    def _complete_records_startup_gate_held(
        self,
        records: tuple[FinalLedgerRecord, ...],
        *,
        task_store: TaskExecutionStore,
        identity_allocator,
        startup_source_head_sha256: str | None,
        admit_live_handoff: bool = False,
    ) -> tuple[FinalizationRecoveryItem, ...]:
        # Startup supplies the whole inventory; targeted completion supplies only
        # its admitted record. ACK validation and all cleanup steps are shared.
        self.terminal_reports._validate_records_startup_gate_held(records)
        recovered: list[FinalizationRecoveryItem] = []
        for record in records:
            if (
                identity_allocator is not None
                and record.authority_heads_sha256 is not None
                and record.finalization_barrier_transaction_sha256 is not None
            ):
                self._recover_internal_cleanup_startup_gate_held(
                    record,
                    task_store=task_store,
                    identity_allocator=identity_allocator,
                    startup_source_head_sha256=startup_source_head_sha256,
                )
            self._continue_live_cleanup_startup_gate_held(
                final_record_id=record.final_record_id,
                task_store=task_store,
                startup_source_head_sha256=startup_source_head_sha256,
                record=record,
                admit_live_handoff=admit_live_handoff,
            )
            with _WriterFileLock(self._execution_lock_path(record.task_execution_id)):
                durable_record = self.load_record(record.task_execution_id)
                if durable_record is None:
                    continue
                continuation = self._rebuild_cleanup_continuation_locked(
                    durable_record
                )
            if (
                continuation.pending_target_refs
                == (durable_record.main_agent.name_lease_id,)
                and identity_allocator is not None
            ):
                self._complete_main_name_lease_startup_gate_held(
                    final_record_id=durable_record.final_record_id,
                    identity_allocator=identity_allocator,
                    committed_at_unix_ms=max(
                        _now_ms(),
                        continuation.updated_at_unix_ms,
                    ),
                    startup_source_head_sha256=startup_source_head_sha256,
                    record=durable_record,
                )
                with _WriterFileLock(
                    self._execution_lock_path(durable_record.task_execution_id)
                ):
                    continuation = self._rebuild_cleanup_continuation_locked(
                        durable_record
                    )
            live_present = task_store.has_live_task(
                durable_record.task_execution_id
            )
            with _WriterFileLock(
                self._execution_lock_path(durable_record.task_execution_id)
            ):
                if (
                    continuation.state is not CleanupContinuationState.COMPLETED
                    and not live_present
                    and continuation.pending_target_refs
                    != (durable_record.main_agent.name_lease_id,)
                ):
                    raise FinalLedgerCorruptionError(
                        "pending post-final cleanup lost its live TaskExecution authority"
                    )
                recovered.append(
                    FinalizationRecoveryItem(
                        final_record_id=durable_record.final_record_id,
                        task_execution_id=durable_record.task_execution_id,
                        live_state_present=live_present,
                        cleanup_continuation=continuation,
                    )
                )
        return tuple(recovered)

    def _validate_execution_directory(
        self,
        directory: Path,
        *,
        root: Path,
        task_store: TaskExecutionStore,
    ) -> None:
        if (
            directory.parent != root
            or len(directory.name) != 64
            or directory.name.startswith(".")
            or any(
                character not in "0123456789abcdef"
                for character in directory.name
            )
            or task_store._is_redirected_path(directory)
            or not directory.is_dir()
        ):
            raise FinalLedgerCorruptionError(
                "FinalLedger cleanup target is redirected or invalid"
            )

    def _delete_execution_directory_locked(
        self,
        directory: Path,
        *,
        root: Path,
        task_store: TaskExecutionStore,
    ) -> None:
        self._validate_execution_directory(
            directory,
            root=root,
            task_store=task_store,
        )
        with _PinnedDirectoryAuthority(
            (root,),
            create=False,
        ) as authority:
            # Pin and verify the exact child at the last safe point.  Windows
            # directory handles intentionally deny delete sharing, so release
            # the child pin before rmtree while retaining the parent identity
            # and the caller's per-execution writer lock.
            with _PinnedDirectoryAuthority(
                (directory,),
                create=False,
            ) as child_authority:
                child_authority.verify()
            authority.verify()
            self._validate_execution_directory(
                directory,
                root=root,
                task_store=task_store,
            )
            shutil.rmtree(directory)
            _fsync_directory(root)
            authority.verify()

    def _delete_retained_record_locked(
        self,
        record: FinalLedgerRecord,
        *,
        task_store: TaskExecutionStore,
    ) -> str:
        """Withdraw a validated FinalLedger, then delete its locked history."""
        history_lock_path = self._retained_history_lock_path(
            record.task_execution_id
        )
        try:
            with _WriterFileLock(history_lock_path):
                history = self._retained_history_dir(record.task_execution_id)
                directories = (
                    (history, self.retained_history_root),
                    (
                        self._artifact_dir(record.task_execution_id),
                        self.artifact_root,
                    ),
                    (
                        self._auxiliary_cleanup_dir(record.task_execution_id),
                        self.auxiliary_cleanup_root,
                    ),
                    (
                        self._receipt_dir(record.task_execution_id),
                        self.receipt_root,
                    ),
                    (
                        self._child_settlement_dir(record.task_execution_id),
                        self.child_settlement_root,
                    ),
                )
                for directory, root in directories:
                    if directory.exists():
                        self._validate_execution_directory(
                            directory,
                            root=root,
                            task_store=task_store,
                        )
                self.record_path(record.task_execution_id).unlink(missing_ok=True)
                for directory, root in directories:
                    if directory.exists():
                        self._delete_execution_directory_locked(
                            directory,
                            root=root,
                            task_store=task_store,
                        )
                self.continuation_path(record.task_execution_id).unlink(
                    missing_ok=True
                )
        except OSError as exc:
            raise StoreUnavailableError("weekly FinalLedger cleanup failed") from exc
        try:
            history_lock_path.unlink(missing_ok=True)
        except OSError as exc:
            raise StoreUnavailableError("weekly history lock cleanup failed") from exc
        return record.final_record_id

    def _sweep_retention_orphans_locked(
        self,
        task_store: TaskExecutionStore,
    ) -> None:
        protected = {
            self.execution_hash(record.task_execution_id)
            for record in self.list_records()
        }
        protected.update(
            self.execution_hash(candidate.task_execution_id)
            for candidate in self.list_final_candidates()
        )
        protected.update(
            self.execution_hash(execution_id)
            for execution_id in task_store.list_live_execution_ids()
        )
        try:
            for root in (
                self.receipt_root,
                self.artifact_root,
                self.auxiliary_cleanup_root,
                self.child_settlement_root,
            ):
                for directory in root.iterdir():
                    if directory.name not in protected:
                        self._delete_execution_directory_locked(
                            directory,
                            root=root,
                            task_store=task_store,
                        )
            for directory in self.retained_history_root.iterdir():
                if directory.name == ".locks":
                    continue
                if directory.name not in protected:
                    self._validate_execution_directory(
                        directory,
                        root=self.retained_history_root,
                        task_store=task_store,
                    )
                    history_lock_path = (
                        self.lock_root / f"{directory.name}.retained-history.lock"
                    )
                    with _WriterFileLock(history_lock_path):
                        self._delete_execution_directory_locked(
                            directory,
                            root=self.retained_history_root,
                            task_store=task_store,
                        )
                    history_lock_path.unlink(missing_ok=True)
            for path in self.continuation_root.glob("*.json"):
                if path.stem not in protected:
                    path.unlink(missing_ok=True)
        except OSError as exc:
            raise StoreUnavailableError("weekly FinalLedger cleanup failed") from exc

    def prune_previous_weeks(
        self,
        *,
        task_store: TaskExecutionStore,
        now_local: datetime | None = None,
        admission_controller: object | None = None,
        scheduler: object | None = None,
        lease_manager: object | None = None,
    ) -> tuple[str, ...]:
        with self._startup_gate.runtime_fence(), self._storage_authority():
            return self._prune_previous_weeks_startup_gate_held(
                task_store=task_store,
                now_local=now_local,
                admission_controller=admission_controller,
                scheduler=scheduler,
                lease_manager=lease_manager,
            )

    def _prune_previous_weeks_startup_gate_held(
        self,
        *,
        task_store: TaskExecutionStore,
        now_local: datetime | None = None,
        admission_controller: object | None = None,
        scheduler: object | None = None,
        lease_manager: object | None = None,
    ) -> tuple[str, ...]:
        if task_store.data_root != self.data_root:
            raise FinalLedgerConflictError(
                "retention and live task stores use different canonical roots"
            )
        for participant in (admission_controller, scheduler, lease_manager):
            if (
                participant is not None
                and getattr(participant, "data_root", None) != self.data_root
            ):
                raise FinalLedgerConflictError(
                    "retention metadata store uses another canonical root"
                )
        now = now_local or datetime.now().astimezone()
        if now.tzinfo is None or now.utcoffset() is None:
            now = now.astimezone()
        cutoff_ms = int((now - timedelta(days=7)).timestamp() * 1_000)
        removed: list[str] = []
        with _WriterFileLock(self.final_writer_lock_path):
            self._sweep_retention_orphans_locked(task_store)
            for record in self.list_records():
                if record.finalized_at_unix_ms >= cutoff_ms:
                    continue
                with _WriterFileLock(
                    self._execution_lock_path(record.task_execution_id)
                ):
                    durable_record = self.load_record(record.task_execution_id)
                    if durable_record is None:
                        continue
                    with task_store._live_state_fence(
                        durable_record.task_execution_id
                    ) as live_present:
                        if live_present:
                            continue
                        continuation = self._rebuild_cleanup_continuation_locked(
                            durable_record
                        )
                        if continuation.state is not CleanupContinuationState.COMPLETED:
                            continue
                        if not self._auxiliary_cleanup_is_complete(durable_record):
                            continue
                        auxiliary_manifest = self._read_auxiliary_cleanup_manifest(
                            durable_record
                        )
                        if (
                            auxiliary_manifest is not None
                            and auxiliary_manifest.retained_history_required
                            and task_store._open_retained_history_store_locked(
                                durable_record
                            )
                            is None
                        ):
                            continue
                        if not self.terminal_reports._is_settled_locked(
                            durable_record
                        ):
                            continue
                        if admission_controller is not None:
                            admission_controller.compact_retired_execution(
                                durable_record,
                                retired_at_unix_ms=int(now.timestamp() * 1_000),
                            )
                        if scheduler is not None:
                            scheduler.prune_retired_execution(
                                durable_record.task_execution_id
                            )
                        if lease_manager is not None:
                            lease_manager.prune_retired_execution_high_water(
                                durable_record
                            )
                        removed.append(
                            self._delete_retained_record_locked(
                                durable_record,
                                task_store=task_store,
                            )
                        )
        return tuple(removed)


__all__ = [
    "FinalLedgerConflictError",
    "FinalLedgerCorruptionError",
    "FinalLedgerStore",
    "FinalLedgerStoreError",
    "FinalizationRecoveryItem",
    "MainNameReleaseEvidence",
    "PostFinalChildClosureRecord",
    "PostFinalChildResultRecord",
]
