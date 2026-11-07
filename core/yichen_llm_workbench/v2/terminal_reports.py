"""Canonical terminal-report projection and its durable delivery receipt.

The FinalLedger remains the only terminal business fact.  This module derives a
small caller-neutral report from that immutable record and persists only a
receipt once a caller has accepted or intentionally dropped the report.
"""

from __future__ import annotations

from enum import StrEnum
from pathlib import Path
from typing import Iterable, Literal

from pydantic import Field, field_validator, model_validator

from .contracts import (
    IDEMPOTENCY_KEY_PATTERN,
    ArtifactRef,
    FinalLedgerRecord,
    TerminalDisposition,
    WorkbenchV2Contract,
    validate_delivery_text,
    canonical_json_bytes,
    canonical_sha256,
)
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN
from .store.store import (
    StoreUnavailableError,
    _PinnedDirectoryAuthority,
    _WriterFileLock,
    _atomic_write_bytes,
    _read_pinned_regular_file,
)


_MAX_TERMINAL_REPORT_ARTIFACTS = 64
_MAX_TERMINAL_REPORT_ERRORS = 64
_MAX_TERMINAL_REPORT_RECEIPT_BYTES = 128 * 1024


def _final_conflict(message: str) -> Exception:
    # ``final_records`` owns these domain-specific errors.  Keeping this import
    # lazy lets FinalLedgerStore construct the report store without a module
    # initialization cycle.
    from .store.final_records import FinalLedgerConflictError

    return FinalLedgerConflictError(message)


def _final_corruption(message: str) -> Exception:
    from .store.final_records import FinalLedgerCorruptionError

    return FinalLedgerCorruptionError(message)


def _trimmed_text(value: str, *, field_name: str, max_length: int) -> str:
    if not isinstance(value, str) or not value or value != value.strip():
        raise ValueError(f"{field_name} must be trimmed and non-blank")
    if len(value) > max_length:
        raise ValueError(f"{field_name} exceeds its bounded projection length")
    if any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in value):
        raise ValueError(f"{field_name} contains a control character")
    return value


class TerminalReportAckDisposition(StrEnum):
    ACCEPTED = "accepted"
    DROPPED = "dropped"


class TerminalReportArtifact(WorkbenchV2Contract):
    """Report-local descriptor; it never exposes the FinalLedger artifact ref."""

    artifact_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    sha256: str = Field(pattern=SHA256_PATTERN)
    media_type: str = Field(min_length=3, max_length=160)
    size_bytes: int = Field(ge=0)


class TerminalReportError(WorkbenchV2Contract):
    """Only the FinalLedger's already-sanitized error projection is reportable."""

    code: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    sanitized_summary: str = Field(min_length=1, max_length=2_048)
    retryable: bool

    @field_validator("sanitized_summary")
    @classmethod
    def validate_sanitized_summary(cls, value: str) -> str:
        return _trimmed_text(
            value,
            field_name="sanitized_summary",
            max_length=2_048,
        )


class TerminalReport(WorkbenchV2Contract):
    """Pure, canonical projection of one immutable FinalLedger record."""

    schema_version: Literal["terminal-report.v1"] = "terminal-report.v1"
    report_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    execution_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    external_task_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    result_summary: str = Field(min_length=1, max_length=16_384)
    terminal_disposition: TerminalDisposition
    finalized_at_unix_ms: int = Field(ge=0)
    acceptance_coverage_verified: bool
    required_evidence_committed: bool
    structured_self_review_committed: bool
    artifacts: tuple[TerminalReportArtifact, ...] = Field(
        default=(),
        max_length=_MAX_TERMINAL_REPORT_ARTIFACTS,
    )
    artifact_count: int = Field(ge=0, le=2_048)
    artifacts_truncated: bool
    errors: tuple[TerminalReportError, ...] = Field(
        default=(),
        max_length=_MAX_TERMINAL_REPORT_ERRORS,
    )
    error_count: int = Field(ge=0, le=1_024)
    errors_truncated: bool
    final_record_sha256: str = Field(pattern=SHA256_PATTERN)
    report_sha256: str = Field(pattern=SHA256_PATTERN)

    @field_validator("result_summary")
    @classmethod
    def validate_result_summary(cls, value: str) -> str:
        return validate_delivery_text(value, field_name="result_summary")

    @model_validator(mode="after")
    def validate_terminal_report(self) -> "TerminalReport":
        if self.artifact_count < len(self.artifacts):
            raise ValueError("terminal report artifact count is smaller than projection")
        if self.artifacts_truncated != (self.artifact_count > len(self.artifacts)):
            raise ValueError("terminal report artifact truncation state is invalid")
        if self.error_count < len(self.errors):
            raise ValueError("terminal report error count is smaller than projection")
        if self.errors_truncated != (self.error_count > len(self.errors)):
            raise ValueError("terminal report error truncation state is invalid")
        unsigned = self.model_dump(mode="json", exclude={"report_sha256"})
        if canonical_sha256(unsigned) != self.report_sha256:
            raise ValueError("terminal report digest does not match")
        return self


class TerminalReportDeliveryReceipt(WorkbenchV2Contract):
    """The sole durable delivery fact for a FinalLedger terminal report."""

    schema_version: Literal["terminal-report-receipt.v1"] = "terminal-report-receipt.v1"
    final_record_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    final_record_sha256: str = Field(pattern=SHA256_PATTERN)
    report_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    report_sha256: str = Field(pattern=SHA256_PATTERN)
    recipient_scope_sha256: str = Field(pattern=SHA256_PATTERN)
    caller_idempotency_key: str = Field(
        min_length=1,
        max_length=200,
        pattern=IDEMPOTENCY_KEY_PATTERN,
    )
    disposition: TerminalReportAckDisposition
    reason: str | None = Field(default=None, max_length=4_096)
    acknowledged_at_unix_ms: int = Field(ge=0)
    receipt_sha256: str = Field(pattern=SHA256_PATTERN)

    @field_validator("reason")
    @classmethod
    def validate_reason(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _trimmed_text(value, field_name="reason", max_length=4_096)

    @model_validator(mode="after")
    def validate_receipt(self) -> "TerminalReportDeliveryReceipt":
        if self.disposition is TerminalReportAckDisposition.ACCEPTED:
            if self.reason is not None:
                raise ValueError("accepted terminal report receipt cannot carry a reason")
        elif self.reason is None:
            raise ValueError("dropped terminal report receipt requires a reason")
        unsigned = self.model_dump(mode="json", exclude={"receipt_sha256"})
        if canonical_sha256(unsigned) != self.receipt_sha256:
            raise ValueError("terminal report receipt digest does not match")
        return self


def _execution_ref(record: FinalLedgerRecord) -> str:
    # This is deliberately byte-for-byte the public task-reference algorithm
    # used by StandardTaskPortService._final_public_task_ref.
    return "task:" + canonical_sha256(
        {
            "kind": "workbench-standard-task-ref.v1",
            "owner_namespace": record.owner.owner_namespace,
            "owner_id": record.owner.owner_id,
            "origin_kind": record.origin_kind.value,
            "caller_ref": record.caller_ref,
            "task_port_ref": record.task_port_ref,
            "execution_id": record.task_execution_id,
        }
    )


def terminal_report_recipient_scope_sha256(record: FinalLedgerRecord) -> str:
    """Digest of the caller scope entitled to receive this terminal projection."""

    return canonical_sha256(
        {
            "kind": "workbench-terminal-report-recipient-scope.v1",
            "owner_namespace": record.owner.owner_namespace,
            "owner_id": record.owner.owner_id,
            "origin_kind": record.origin_kind.value,
            "caller_ref": record.caller_ref,
            "task_port_ref": record.task_port_ref,
        }
    )


def _report_ref(record: FinalLedgerRecord, final_record_sha256: str) -> str:
    return "terminal-report:" + canonical_sha256(
        {
            "kind": "workbench-terminal-report-ref.v1",
            "final_record_id": record.final_record_id,
            "task_execution_id": record.task_execution_id,
            "final_record_sha256": final_record_sha256,
        }
    )


def _report_artifact(
    artifact: ArtifactRef,
    *,
    final_record_sha256: str,
) -> TerminalReportArtifact:
    source_descriptor_sha256 = canonical_sha256(artifact)
    return TerminalReportArtifact(
        artifact_ref="terminal-artifact:"
        + canonical_sha256(
            {
                "kind": "workbench-terminal-report-artifact-ref.v1",
                "final_record_sha256": final_record_sha256,
                "source_descriptor_sha256": source_descriptor_sha256,
            }
        ),
        sha256=artifact.sha256,
        media_type=artifact.media_type,
        size_bytes=artifact.size_bytes,
    )


def derive_terminal_report(record: FinalLedgerRecord) -> TerminalReport:
    """Derive the canonical report without storing any second terminal fact."""

    if not isinstance(record, FinalLedgerRecord):
        raise TypeError("terminal reports require an exact FinalLedgerRecord")
    final_record_sha256 = canonical_sha256(record)
    artifacts = tuple(
        _report_artifact(item, final_record_sha256=final_record_sha256)
        for item in sorted(record.artifacts, key=canonical_sha256)
    )
    errors = tuple(
        TerminalReportError(
            code=item.code,
            sanitized_summary=item.sanitized_summary,
            retryable=item.retryable,
        )
        for item in sorted(record.errors, key=canonical_sha256)
    )
    visible_artifacts = artifacts[:_MAX_TERMINAL_REPORT_ARTIFACTS]
    visible_errors = errors[:_MAX_TERMINAL_REPORT_ERRORS]
    unsigned = {
        "schema_version": "terminal-report.v1",
        "report_ref": _report_ref(record, final_record_sha256),
        "execution_ref": _execution_ref(record),
        "external_task_ref": record.external_task_ref,
        "task_port_ref": record.task_port_ref,
        "result_summary": record.terminal_reason,
        "terminal_disposition": record.terminal_disposition.value,
        "finalized_at_unix_ms": record.finalized_at_unix_ms,
        "acceptance_coverage_verified": record.acceptance_coverage_verified,
        "required_evidence_committed": record.required_evidence_committed,
        "structured_self_review_committed": record.structured_self_review_committed,
        "artifacts": [item.model_dump(mode="json") for item in visible_artifacts],
        "artifact_count": len(artifacts),
        "artifacts_truncated": len(artifacts) > len(visible_artifacts),
        "errors": [item.model_dump(mode="json") for item in visible_errors],
        "error_count": len(errors),
        "errors_truncated": len(errors) > len(visible_errors),
        "final_record_sha256": final_record_sha256,
    }
    return TerminalReport(
        schema_version="terminal-report.v1",
        report_ref=_report_ref(record, final_record_sha256),
        execution_ref=_execution_ref(record),
        external_task_ref=record.external_task_ref,
        task_port_ref=record.task_port_ref,
        result_summary=record.terminal_reason,
        terminal_disposition=record.terminal_disposition,
        finalized_at_unix_ms=record.finalized_at_unix_ms,
        acceptance_coverage_verified=record.acceptance_coverage_verified,
        required_evidence_committed=record.required_evidence_committed,
        structured_self_review_committed=record.structured_self_review_committed,
        artifacts=visible_artifacts,
        artifact_count=len(artifacts),
        artifacts_truncated=len(artifacts) > len(visible_artifacts),
        errors=visible_errors,
        error_count=len(errors),
        errors_truncated=len(errors) > len(visible_errors),
        final_record_sha256=final_record_sha256,
        report_sha256=canonical_sha256(unsigned),
    )


class TerminalReportStore:
    """Receipt persistence owned by one FinalLedgerStore instance.

    The report itself is always derived from the immutable record.  The only
    mutable on-disk state is one immutable receipt in the execution's existing
    FinalLedger receipt directory.
    """

    def __init__(self, final_store) -> None:
        self._final_store = final_store

    def _terminal_directory(self, record: FinalLedgerRecord) -> Path:
        return self._final_store._receipt_dir(record.task_execution_id) / "terminal_report"

    def _receipt_path(self, record: FinalLedgerRecord) -> Path:
        return self._terminal_directory(record) / "receipt.json"

    @staticmethod
    def _receipt_body(
        *,
        record: FinalLedgerRecord,
        report: TerminalReport,
        recipient_scope_sha256: str,
        caller_idempotency_key: str,
        disposition: TerminalReportAckDisposition,
        reason: str | None,
        acknowledged_at_unix_ms: int,
    ) -> dict[str, object]:
        return {
            "schema_version": "terminal-report-receipt.v1",
            "final_record_id": record.final_record_id,
            "task_execution_id": record.task_execution_id,
            "final_record_sha256": report.final_record_sha256,
            "report_ref": report.report_ref,
            "report_sha256": report.report_sha256,
            "recipient_scope_sha256": recipient_scope_sha256,
            "caller_idempotency_key": caller_idempotency_key,
            "disposition": disposition.value,
            "reason": reason,
            "acknowledged_at_unix_ms": acknowledged_at_unix_ms,
        }

    @classmethod
    def _new_receipt(
        cls,
        *,
        record: FinalLedgerRecord,
        report: TerminalReport,
        recipient_scope_sha256: str,
        caller_idempotency_key: str,
        disposition: TerminalReportAckDisposition,
        reason: str | None,
        acknowledged_at_unix_ms: int,
    ) -> TerminalReportDeliveryReceipt:
        body = cls._receipt_body(
            record=record,
            report=report,
            recipient_scope_sha256=recipient_scope_sha256,
            caller_idempotency_key=caller_idempotency_key,
            disposition=disposition,
            reason=reason,
            acknowledged_at_unix_ms=acknowledged_at_unix_ms,
        )
        return TerminalReportDeliveryReceipt(
            schema_version="terminal-report-receipt.v1",
            final_record_id=record.final_record_id,
            task_execution_id=record.task_execution_id,
            final_record_sha256=report.final_record_sha256,
            report_ref=report.report_ref,
            report_sha256=report.report_sha256,
            recipient_scope_sha256=recipient_scope_sha256,
            caller_idempotency_key=caller_idempotency_key,
            disposition=disposition,
            reason=reason,
            acknowledged_at_unix_ms=acknowledged_at_unix_ms,
            receipt_sha256=canonical_sha256(body),
        )

    @staticmethod
    def _validate_receipt_against_record(
        receipt: TerminalReportDeliveryReceipt,
        *,
        record: FinalLedgerRecord,
        report: TerminalReport,
    ) -> None:
        if (
            receipt.final_record_id != record.final_record_id
            or receipt.task_execution_id != record.task_execution_id
            or receipt.final_record_sha256 != report.final_record_sha256
            or receipt.report_ref != report.report_ref
            or receipt.report_sha256 != report.report_sha256
            or receipt.recipient_scope_sha256
            != terminal_report_recipient_scope_sha256(record)
            or receipt.acknowledged_at_unix_ms < record.finalized_at_unix_ms
        ):
            raise _final_corruption(
                "terminal report receipt does not bind its FinalLedger record"
            )

    @staticmethod
    def _same_idempotent_acknowledgement(
        existing: TerminalReportDeliveryReceipt,
        expected: TerminalReportDeliveryReceipt,
    ) -> bool:
        # The first durable acknowledgement time is authoritative.  A retry
        # after a lost response may have a fresh clock value but is otherwise
        # the same caller-owned request.
        return (
            existing.final_record_id == expected.final_record_id
            and existing.task_execution_id == expected.task_execution_id
            and existing.final_record_sha256 == expected.final_record_sha256
            and existing.report_ref == expected.report_ref
            and existing.report_sha256 == expected.report_sha256
            and existing.recipient_scope_sha256 == expected.recipient_scope_sha256
            and existing.caller_idempotency_key == expected.caller_idempotency_key
            and existing.disposition is expected.disposition
            and existing.reason == expected.reason
        )

    def _read_receipt_locked(
        self,
        record: FinalLedgerRecord,
    ) -> TerminalReportDeliveryReceipt | None:
        directory = self._terminal_directory(record)
        try:
            directory_exists = directory.exists()
        except OSError as exc:
            raise StoreUnavailableError(
                "terminal report receipt directory cannot be inspected"
            ) from exc
        if not directory_exists:
            return None
        try:
            with _PinnedDirectoryAuthority((directory,), create=False) as authority:
                entries = tuple(sorted(directory.iterdir(), key=lambda item: item.name))
                expected_path = directory / "receipt.json"
                if tuple(item.name for item in entries) != ("receipt.json",):
                    raise _final_corruption(
                        "terminal report receipt directory has non-canonical contents"
                    )
                raw = _read_pinned_regular_file(
                    expected_path,
                    max_bytes=_MAX_TERMINAL_REPORT_RECEIPT_BYTES,
                )
                authority.verify()
            receipt = TerminalReportDeliveryReceipt.model_validate_json(raw)
        except Exception as exc:
            if type(exc).__name__ in {
                "FinalLedgerCorruptionError",
                "FinalLedgerConflictError",
            }:
                raise
            raise _final_corruption("terminal report receipt is corrupt") from exc
        report = derive_terminal_report(record)
        self._validate_receipt_against_record(receipt, record=record, report=report)
        return receipt

    def _receipt_for_startup_gate_held(
        self,
        record: FinalLedgerRecord,
    ) -> TerminalReportDeliveryReceipt | None:
        """Read one receipt while FinalLedger owns the surrounding gate/lock."""

        return self._read_receipt_locked(record)

    def receipt_for(
        self,
        record: FinalLedgerRecord,
    ) -> TerminalReportDeliveryReceipt | None:
        if not isinstance(record, FinalLedgerRecord):
            raise TypeError("terminal report receipt lookup requires FinalLedgerRecord")
        with (
            self._final_store._startup_gate.runtime_fence(),
            self._final_store._storage_authority(),
            _WriterFileLock(self._final_store.final_writer_lock_path),
            _WriterFileLock(self._final_store._execution_lock_path(record.task_execution_id)),
        ):
            return self._read_receipt_locked(record)

    def _validate_records_startup_gate_held(
        self,
        records: Iterable[FinalLedgerRecord],
    ) -> None:
        """Validate receipts that still have a visible final record."""

        materialized = tuple(records)
        records_by_hash: dict[str, FinalLedgerRecord] = {}
        for record in materialized:
            if not isinstance(record, FinalLedgerRecord):
                raise _final_corruption("terminal report validation received a non-record")
            execution_hash = self._final_store.execution_hash(record.task_execution_id)
            existing = records_by_hash.get(execution_hash)
            if existing is not None and existing != record:
                raise _final_corruption("terminal report records reuse an execution path")
            records_by_hash[execution_hash] = record

        with _WriterFileLock(self._final_store.final_writer_lock_path):
            for record in materialized:
                with _WriterFileLock(
                    self._final_store._execution_lock_path(record.task_execution_id)
                ):
                    self._read_receipt_locked(record)

    def validate_records(self, records: Iterable[FinalLedgerRecord]) -> None:
        with (
            self._final_store._startup_gate.runtime_fence(),
            self._final_store._storage_authority(),
        ):
            self._validate_records_startup_gate_held(records)

    def _is_settled_locked(self, record: FinalLedgerRecord) -> bool:
        return self._read_receipt_locked(record) is not None

    def is_settled(self, record: FinalLedgerRecord) -> bool:
        return self.receipt_for(record) is not None

    def acknowledge(
        self,
        record: FinalLedgerRecord,
        report_sha256: str,
        recipient_scope_sha256: str,
        disposition: TerminalReportAckDisposition,
        reason: str | None,
        caller_idempotency_key: str,
        acknowledged_at_unix_ms: int,
    ) -> TerminalReportDeliveryReceipt:
        """Commit one immutable ACK receipt, or return its idempotent retry."""

        if not isinstance(record, FinalLedgerRecord):
            raise TypeError("terminal report acknowledgement requires FinalLedgerRecord")
        if type(disposition) is not TerminalReportAckDisposition:
            raise _final_conflict("terminal report acknowledgement disposition is invalid")
        report = derive_terminal_report(record)
        expected_scope = terminal_report_recipient_scope_sha256(record)
        if report_sha256 != report.report_sha256 or recipient_scope_sha256 != expected_scope:
            raise _final_conflict(
                "terminal report acknowledgement does not bind the derived report"
            )
        try:
            expected = self._new_receipt(
                record=record,
                report=report,
                recipient_scope_sha256=recipient_scope_sha256,
                caller_idempotency_key=caller_idempotency_key,
                disposition=disposition,
                reason=reason,
                acknowledged_at_unix_ms=acknowledged_at_unix_ms,
            )
        except (TypeError, ValueError) as exc:
            raise _final_conflict("terminal report acknowledgement is invalid") from exc

        with (
            self._final_store._startup_gate.runtime_fence(),
            self._final_store._storage_authority(),
            _WriterFileLock(self._final_store.final_writer_lock_path),
            _WriterFileLock(self._final_store._execution_lock_path(record.task_execution_id)),
        ):
            durable_record = self._final_store.load_record(record.task_execution_id)
            if durable_record is None or durable_record != record:
                raise _final_conflict(
                    "terminal report acknowledgement requires the durable FinalLedger record"
                )
            existing = self._read_receipt_locked(record)
            if existing is not None:
                if self._same_idempotent_acknowledgement(existing, expected):
                    return existing
                raise _final_conflict(
                    "terminal report acknowledgement conflicts with its durable receipt"
                )
            path = self._receipt_path(record)
            try:
                with _PinnedDirectoryAuthority((path.parent,), create=True) as authority:
                    _atomic_write_bytes(
                        path,
                        canonical_json_bytes(expected),
                        fault_injector=self._final_store.fault_injector,
                        stage="terminal_report_receipt",
                    )
                    authority.verify()
            except Exception as exc:
                raise StoreUnavailableError(
                    "terminal report receipt commit failed"
                ) from exc
            committed = self._read_receipt_locked(record)
            if committed is None or committed != expected:
                raise _final_corruption(
                    "terminal report receipt did not survive its atomic commit"
                )
            return committed


__all__ = [
    "TerminalReport",
    "TerminalReportAckDisposition",
    "TerminalReportArtifact",
    "TerminalReportDeliveryReceipt",
    "TerminalReportError",
    "TerminalReportStore",
    "derive_terminal_report",
    "terminal_report_recipient_scope_sha256",
]
