from __future__ import annotations

import hashlib
import json
import threading
from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass
from datetime import datetime, timedelta
from typing import Any, TypeVar

from pydantic import BaseModel

from ..contracts.common import RunId, utc_now
from ..contracts.managed_child import ManagedChildBinding
from ..errors import HubRuntimeError
from ..xingshi_graph.codec import PayloadCodec
from ..xingshi_graph.sqlite_database import SQLiteDatabase
from .config import ResponsibilityConfig
from .contracts import (
    BlockedProposal,
    BudgetAdoptionReceipt,
    BudgetAccountId,
    BudgetAccountSnapshot,
    BudgetDimension,
    BudgetGrant,
    BudgetGrantId,
    BudgetLedgerEntry,
    BudgetMeteringState,
    BudgetMutationResult,
    BudgetOwnerKind,
    BudgetRenewalDecision,
    BudgetRenewalRequest,
    BudgetRenewalRecord,
    BudgetReservation,
    BudgetReservationId,
    BudgetReservationState,
    BudgetVector,
    CompletionProposal,
    CriterionProgress,
    EffectReference,
    EffectState,
    EvidenceReference,
    GoalRevision,
    MigrationCandidateStatus,
    ResponsibilityCheckpoint,
    ResponsibilityCommandReceipt,
    ResponsibilityConflict,
    ResponsibilityDamageDescriptor,
    ResponsibilityId,
    ResponsibilityMigrationCandidate,
    ResponsibilityMigrationMutationResult,
    ResponsibilityMutationResult,
    ResponsibilityPage,
    ResponsibilityRecoverySnapshot,
    ResponsibilityRevisionRecord,
    ResponsibilityRunClosure,
    ResponsibilityRunLink,
    ResponsibilitySnapshot,
    ResponsibilityStatus,
    ResponsibilityWait,
    ResponsibilityWaitClosure,
    ResponsibilityWaitId,
    ResponsibilityWaitKind,
    RunBudgetObservation,
    StableObjectReference,
    SuccessCriterion,
    new_budget_account_id,
    new_budget_adoption_id,
    new_budget_grant_id,
    new_budget_reservation_id,
    new_checkpoint_id,
    new_goal_id,
    new_responsibility_candidate_id,
    new_responsibility_command_id,
    new_responsibility_conflict_id,
    new_responsibility_id,
    new_responsibility_wait_id,
    validate_budget_vector,
)
from .errors import (
    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
    HUB_RESPONSIBILITY_BUDGET_EXHAUSTED,
    HUB_RESPONSIBILITY_COMPLETION_REJECTED,
    HUB_RESPONSIBILITY_CONFLICT,
    HUB_RESPONSIBILITY_CORRUPTED,
    HUB_RESPONSIBILITY_IDEMPOTENCY_CONFLICT,
    HUB_RESPONSIBILITY_INVALID_TRANSITION,
    HUB_RESPONSIBILITY_NOT_FOUND,
    HUB_RESPONSIBILITY_PAYLOAD_TOO_LARGE,
    HUB_RESPONSIBILITY_RUN_CONFLICT,
    HUB_RESPONSIBILITY_WAIT_MISMATCH,
)
from .policy import ResponsibilityBudgetPolicy


T = TypeVar("T")


@dataclass(frozen=True, slots=True)
class _CommandConflictData:
    producer_id: str
    idempotency_key: str
    original_command_id: str
    original_hash: str
    attempted_hash: str


class _CommandConflict(Exception):
    def __init__(self, data: _CommandConflictData) -> None:
        super().__init__("responsibility command idempotency conflict")
        self.data = data


def _canonical_json(value: Any) -> bytes:
    return json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")


def _canonical_hash(value: Any) -> str:
    return hashlib.sha256(_canonical_json(value)).hexdigest()


def _progress_fact(kind: str, payload: Any) -> tuple[str, str, str]:
    encoded = _canonical_json({"kind": kind, "payload": _as_json(payload)})
    fact_hash = hashlib.sha256(encoded).hexdigest()
    return kind, fact_hash, encoded.decode("utf-8")


def _checkpoint_revision_identity(
    previous_checkpoint_sequence: int,
    record: ResponsibilityRevisionRecord,
) -> str | None:
    sequence_delta = (
        record.snapshot.checkpoint_sequence - previous_checkpoint_sequence
    )
    checkpoint_id = record.details.get("checkpoint_id")
    if sequence_delta == 0:
        if record.operation == "checkpoint" or checkpoint_id is not None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "A non-checkpoint revision claims checkpoint identity.",
            )
        return None
    if (
        sequence_delta != 1
        or record.operation != "checkpoint"
        or not isinstance(checkpoint_id, str)
        or record.snapshot.latest_checkpoint_id != checkpoint_id
    ):
        raise HubRuntimeError(
            HUB_RESPONSIBILITY_CORRUPTED,
            "Checkpoint revision identity is inconsistent.",
        )
    return checkpoint_id


def _progress_fact_signature(
    responsibility_id: ResponsibilityId,
    fact_hashes: Iterable[str],
    *,
    baseline_signature: str | None = None,
) -> str:
    baseline_hash: bytes | None = None
    if baseline_signature is not None:
        try:
            baseline_hash = bytes.fromhex(baseline_signature)
        except ValueError as exc:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Legacy progress baseline signature is invalid.",
            ) from exc
        if len(baseline_hash) != 32 or baseline_hash.hex() != baseline_signature:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Legacy progress baseline signature is invalid.",
            )

    iterator = iter(fact_hashes)
    try:
        first_fact_hash = next(iterator)
    except StopIteration:
        if baseline_signature is not None:
            return baseline_signature
        first_fact_hash = None

    digest = hashlib.sha256()
    digest.update(b"beichen.responsibility.progress.v1\0")
    encoded_id = responsibility_id.encode("utf-8")
    digest.update(len(encoded_id).to_bytes(4, "big"))
    digest.update(encoded_id)
    if baseline_hash is not None:
        digest.update(b"\0legacy-baseline\0")
        digest.update(baseline_hash)

    def include_fact_hash(fact_hash: str) -> None:
        try:
            encoded_hash = bytes.fromhex(fact_hash)
        except ValueError as exc:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Observable progress fact hash is invalid.",
            ) from exc
        if len(encoded_hash) != 32 or encoded_hash.hex() != fact_hash:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Observable progress fact hash is invalid.",
            )
        digest.update(encoded_hash)

    if first_fact_hash is not None:
        include_fact_hash(first_fact_hash)
    for fact_hash in iterator:
        include_fact_hash(fact_hash)
    return digest.hexdigest()


def _as_json(value: Any) -> Any:
    if isinstance(value, BaseModel):
        return value.model_dump(mode="json")
    if isinstance(value, datetime):
        return value.isoformat()
    if isinstance(value, tuple):
        return [_as_json(item) for item in value]
    if isinstance(value, list):
        return [_as_json(item) for item in value]
    if isinstance(value, dict):
        return {str(key): _as_json(item) for key, item in value.items()}
    return value


def _add_vectors(left: BudgetVector, right: Mapping[BudgetDimension, int]) -> BudgetVector:
    result = dict(left)
    for dimension, amount in right.items():
        result[dimension] = result.get(dimension, 0) + amount
    return {dimension: amount for dimension, amount in result.items() if amount != 0}


def _subtract_vectors(
    left: BudgetVector,
    right: Mapping[BudgetDimension, int],
) -> BudgetVector:
    result = dict(left)
    for dimension, amount in right.items():
        current = result.get(dimension, 0)
        if amount > current:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                "The budget account no longer contains the reserved amount.",
            )
        next_amount = current - amount
        if next_amount:
            result[dimension] = next_amount
        else:
            result.pop(dimension, None)
    return result


class SQLiteResponsibilityRepository:
    def __init__(
        self,
        database: SQLiteDatabase,
        codec: PayloadCodec,
        config: ResponsibilityConfig,
    ) -> None:
        self._database = database
        self._codec = codec
        self._runtime_policy_lock = threading.RLock()
        self._runtime_policy = (config, ResponsibilityBudgetPolicy(config))
        self._damaged_responsibility_ids: set[ResponsibilityId] = set()

    @property
    def config(self) -> ResponsibilityConfig:
        return self._runtime_policy[0]

    @property
    def _config(self) -> ResponsibilityConfig:
        return self._runtime_policy[0]

    @property
    def _budget_policy(self) -> ResponsibilityBudgetPolicy:
        return self._runtime_policy[1]

    def replace_config(self, config: ResponsibilityConfig) -> None:
        runtime_policy = (config, ResponsibilityBudgetPolicy(config))
        with self._runtime_policy_lock:
            self._runtime_policy = runtime_policy

    def create(
        self,
        *,
        producer_id: str,
        idempotency_key: str,
        title: str,
        summary: str,
        goal_summary: str,
        criteria: tuple[SuccessCriterion, ...],
        source_references: tuple[StableObjectReference, ...] = (),
        parent_responsibility_id: ResponsibilityId | None = None,
        authorization_reference: StableObjectReference | None = None,
        hard_limits: BudgetVector | None = None,
        metering_state: BudgetMeteringState = BudgetMeteringState.PARTIALLY_METERED,
    ) -> ResponsibilityMutationResult:
        command_payload = {
            "title": title,
            "summary": summary,
            "goal_summary": goal_summary,
            "criteria": _as_json(criteria),
            "source_references": _as_json(source_references),
            "parent_responsibility_id": parent_responsibility_id,
            "authorization_reference": _as_json(authorization_reference),
            "hard_limits": _as_json(hard_limits),
            "metering_state": metering_state.value,
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            self._validate_summary_bounds(summary, goal_summary)
            resolved_hard_limits = self._normalize_budget_vector(
                (
                    self._config.default_hard_limits
                    if hard_limits is None
                    else hard_limits
                ),
                allow_empty=True,
                allow_zero=True,
                field_name="hard_limits",
            )
            if parent_responsibility_id is not None:
                parent = self._require_snapshot(connection, parent_responsibility_id)
                if parent.status.terminal:
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_INVALID_TRANSITION,
                        "A terminal responsibility cannot receive a new child.",
                    )
            timestamp = utc_now()
            responsibility_id = new_responsibility_id()
            goal_id = new_goal_id()
            account_id = new_budget_account_id()
            goal = GoalRevision(
                goal_id=goal_id,
                responsibility_id=responsibility_id,
                revision=1,
                summary=goal_summary,
                criteria=criteria,
                source_references=source_references,
                authorization_reference=authorization_reference,
                created_at=timestamp,
            )
            account = BudgetAccountSnapshot(
                account_id=account_id,
                owner_kind=BudgetOwnerKind.RESPONSIBILITY,
                owner_id=responsibility_id,
                metering_state=metering_state,
                hard_limits=resolved_hard_limits,
                created_at=timestamp,
                updated_at=timestamp,
            )
            snapshot = ResponsibilitySnapshot(
                responsibility_id=responsibility_id,
                title=title,
                summary=summary,
                goal_id=goal_id,
                goal_revision=1,
                budget_account_id=account_id,
                parent_responsibility_id=parent_responsibility_id,
                source_references=source_references,
                created_at=timestamp,
                updated_at=timestamp,
            )
            self._insert_snapshot(connection, snapshot)
            self._insert_revision(
                connection,
                snapshot,
                operation="create",
                details={"goal": goal.model_dump(mode="json")},
            )
            self._insert_goal(connection, goal)
            self._insert_account(connection, account)
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="create",
                responsibility_id=responsibility_id,
                previous_revision=0,
                new_revision=1,
                result_kind="responsibility",
                result_id=responsibility_id,
                result_version="1",
            )
            return snapshot, receipt

        snapshot, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="create",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_snapshot,
        )
        return ResponsibilityMutationResult(
            snapshot=snapshot,
            receipt=receipt,
            duplicate=duplicate,
        )

    def enter_wait(
        self,
        responsibility_id: ResponsibilityId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        kind: ResponsibilityWaitKind,
        owner_module: str,
        expected_receipt_kind: str,
        resume_summary: str,
        checkpoint_id: str,
        run_id: RunId | None = None,
        subject_reference: StableObjectReference | None = None,
        user_message: str | None = None,
        not_before: datetime | None = None,
        expires_at: datetime | None = None,
        review_at: datetime | None = None,
    ) -> tuple[ResponsibilityMutationResult, ResponsibilityWait]:
        command_payload = {
            "responsibility_id": responsibility_id,
            "expected_revision": expected_revision,
            "kind": kind.value,
            "owner_module": owner_module,
            "expected_receipt_kind": expected_receipt_kind,
            "resume_summary": resume_summary,
            "checkpoint_id": checkpoint_id,
            "run_id": run_id,
            "subject_reference": _as_json(subject_reference),
            "user_message": user_message,
            "not_before": _as_json(not_before),
            "expires_at": _as_json(expires_at),
            "review_at": _as_json(review_at),
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            self._validate_summary_bounds(resume_summary)
            current = self._require_current(
                connection, responsibility_id, expected_revision
            )
            if current.status not in {
                ResponsibilityStatus.ACTIVE,
                ResponsibilityStatus.PAUSED,
            }:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Only an active or safely paused responsibility may enter a wait.",
                )
            if current.active_run_id is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_RUN_CONFLICT,
                    "Close the active Run before entering a durable wait.",
                )
            checkpoint = self._require_checkpoint(connection, checkpoint_id)
            if (
                checkpoint.responsibility_id != responsibility_id
                or checkpoint.checkpoint_id != current.latest_checkpoint_id
                or checkpoint.run_id != run_id
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_WAIT_MISMATCH,
                    "The wait must be based on the latest matching checkpoint.",
                )
            timestamp = utc_now()
            effective_review_at = review_at
            if (
                effective_review_at is None
                and self._config.default_wait_review_milliseconds is not None
            ):
                effective_review_at = timestamp + timedelta(
                    milliseconds=self._config.default_wait_review_milliseconds
                )
            wait = ResponsibilityWait(
                wait_id=new_responsibility_wait_id(),
                responsibility_id=responsibility_id,
                responsibility_revision=current.revision + 1,
                kind=kind,
                owner_module=owner_module,
                subject_reference=subject_reference,
                expected_receipt_kind=expected_receipt_kind,
                resume_summary=resume_summary,
                checkpoint_id=checkpoint.checkpoint_id,
                run_id=run_id,
                user_message=user_message,
                not_before=not_before,
                expires_at=expires_at,
                review_at=effective_review_at,
                created_at=timestamp,
            )
            status = {
                ResponsibilityWaitKind.USER: ResponsibilityStatus.WAITING_FOR_USER,
                ResponsibilityWaitKind.TIME: ResponsibilityStatus.WAITING_FOR_TIME,
                ResponsibilityWaitKind.EXTERNAL: ResponsibilityStatus.WAITING_FOR_EXTERNAL,
            }[kind]
            updated = ResponsibilitySnapshot.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "status": status,
                        "active_wait_id": wait.wait_id,
                        "updated_at": timestamp,
                        "state_reason": resume_summary,
                    }
                ).model_dump(mode="json")
            )
            self._insert_wait(connection, wait)
            self._write_snapshot(connection, current, updated)
            self._insert_revision(
                connection,
                updated,
                operation="enter_wait",
                details={"wait": wait.model_dump(mode="json")},
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="enter_wait",
                responsibility_id=responsibility_id,
                previous_revision=current.revision,
                new_revision=updated.revision,
                result_kind="wait",
                result_id=wait.wait_id,
                result_version=str(wait.responsibility_revision),
            )
            return (updated, wait), receipt

        value, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="enter_wait",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_wait,
        )
        snapshot, wait = value
        return (
            ResponsibilityMutationResult(
                snapshot=snapshot,
                receipt=receipt,
                duplicate=duplicate,
            ),
            wait,
        )

    def close_wait(
        self,
        responsibility_id: ResponsibilityId,
        wait_id: ResponsibilityWaitId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        receipt_kind: str,
        receipt_reference: EvidenceReference,
        subject_reference: StableObjectReference | None = None,
    ) -> ResponsibilityMutationResult:
        command_payload = {
            "responsibility_id": responsibility_id,
            "wait_id": wait_id,
            "expected_revision": expected_revision,
            "receipt_kind": receipt_kind,
            "receipt_reference": _as_json(receipt_reference),
            "subject_reference": _as_json(subject_reference),
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            current = self._require_current(
                connection, responsibility_id, expected_revision
            )
            if current.active_wait_id != wait_id:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_WAIT_MISMATCH,
                    "The receipt does not match the responsibility's active wait.",
                )
            wait = self._require_wait(connection, wait_id)
            if (
                wait.responsibility_id != responsibility_id
                or wait.responsibility_revision != current.revision
                or wait.expected_receipt_kind != receipt_kind
                or receipt_reference.owner_module != wait.owner_module
                or wait.subject_reference != subject_reference
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_WAIT_MISMATCH,
                    "The receipt kind or wait revision does not match.",
                )
            timestamp = utc_now()
            if wait.expires_at is not None and timestamp >= wait.expires_at:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_WAIT_MISMATCH,
                    "The wait expired before this receipt arrived.",
                )
            if wait.not_before is not None and timestamp < wait.not_before:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_WAIT_MISMATCH,
                    "The wait cannot close before its not-before instant.",
                )
            closure = ResponsibilityWaitClosure(
                wait_id=wait_id,
                responsibility_id=responsibility_id,
                receipt_kind=receipt_kind,
                subject_reference=subject_reference,
                receipt_reference=receipt_reference,
                closed_at=timestamp,
            )
            updated = ResponsibilitySnapshot.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "status": ResponsibilityStatus.ACTIVE,
                        "active_wait_id": None,
                        "updated_at": timestamp,
                        "state_reason": wait.resume_summary,
                    }
                ).model_dump(mode="json")
            )
            self._insert_wait_closure(connection, closure)
            self._write_snapshot(connection, current, updated)
            self._insert_revision(
                connection,
                updated,
                operation="close_wait",
                details={"closure": closure.model_dump(mode="json")},
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="close_wait",
                responsibility_id=responsibility_id,
                previous_revision=current.revision,
                new_revision=updated.revision,
                result_kind="wait_closure",
                result_id=wait_id,
                result_version=str(updated.revision),
            )
            return updated, receipt

        snapshot, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="close_wait",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_snapshot,
        )
        return ResponsibilityMutationResult(
            snapshot=snapshot,
            receipt=receipt,
            duplicate=duplicate,
        )

    def pause(
        self,
        responsibility_id: ResponsibilityId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        reason: str,
        evidence_reference: EvidenceReference | None = None,
    ) -> ResponsibilityMutationResult:
        return self._simple_transition(
            responsibility_id,
            expected_revision=expected_revision,
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="pause",
            allowed={ResponsibilityStatus.ACTIVE},
            target=ResponsibilityStatus.PAUSED,
            reason=reason,
            details={"evidence_reference": _as_json(evidence_reference)},
        )

    def resume(
        self,
        responsibility_id: ResponsibilityId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        reason: str,
        evidence_reference: EvidenceReference | None = None,
    ) -> ResponsibilityMutationResult:
        return self._simple_transition(
            responsibility_id,
            expected_revision=expected_revision,
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="resume",
            allowed={ResponsibilityStatus.PAUSED, ResponsibilityStatus.BLOCKED},
            target=ResponsibilityStatus.ACTIVE,
            reason=reason,
            details={"evidence_reference": _as_json(evidence_reference)},
            evidence_required_from={ResponsibilityStatus.BLOCKED},
        )

    def mark_blocked(
        self,
        proposal: BlockedProposal,
        *,
        producer_id: str,
        idempotency_key: str,
    ) -> ResponsibilityMutationResult:
        command_payload = proposal.model_dump(mode="json")

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            current = self._require_current(
                connection,
                proposal.responsibility_id,
                proposal.expected_revision,
            )
            if current.status not in {
                ResponsibilityStatus.ACTIVE,
                ResponsibilityStatus.PAUSED,
            }:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "The responsibility cannot enter blocked from its current state.",
                )
            self._require_idle(current)
            checkpoint = self._require_checkpoint(connection, proposal.checkpoint_id)
            if (
                checkpoint.responsibility_id != current.responsibility_id
                or checkpoint.checkpoint_id != current.latest_checkpoint_id
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Blocked must use the latest responsibility checkpoint.",
                )
            checkpoint_evidence = {
                evidence.identity()
                for evidence in checkpoint.evidence_references
            }
            for progress_item in checkpoint.criterion_progress:
                checkpoint_evidence.update(
                    evidence.identity()
                    for evidence in progress_item.evidence_references
                )
            if len(proposal.attempted_paths) != len(set(proposal.attempted_paths)):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Blocked attempted paths must be distinct.",
                )
            if any(
                evidence.identity() not in checkpoint_evidence
                for evidence in proposal.evidence_references
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Blocked evidence must already exist in the latest checkpoint.",
                )
            timestamp = utc_now()
            updated = ResponsibilitySnapshot.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "status": ResponsibilityStatus.BLOCKED,
                        "state_reason": proposal.blocker,
                        "updated_at": timestamp,
                    }
                ).model_dump(mode="json")
            )
            self._write_snapshot(connection, current, updated)
            self._insert_revision(
                connection,
                updated,
                operation="blocked",
                details={"proposal": proposal.model_dump(mode="json")},
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="blocked",
                responsibility_id=current.responsibility_id,
                previous_revision=current.revision,
                new_revision=updated.revision,
                result_kind="responsibility",
                result_id=current.responsibility_id,
                result_version=str(updated.revision),
            )
            return updated, receipt

        snapshot, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="blocked",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_snapshot,
        )
        return ResponsibilityMutationResult(
            snapshot=snapshot,
            receipt=receipt,
            duplicate=duplicate,
        )

    def revise_goal(
        self,
        responsibility_id: ResponsibilityId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        summary: str,
        criteria: tuple[SuccessCriterion, ...],
        change_reason: str,
        source_references: tuple[StableObjectReference, ...] = (),
        authorization_reference: StableObjectReference | None = None,
    ) -> ResponsibilityMutationResult:
        command_payload = {
            "responsibility_id": responsibility_id,
            "expected_revision": expected_revision,
            "summary": summary,
            "criteria": _as_json(criteria),
            "change_reason": change_reason,
            "source_references": _as_json(source_references),
            "authorization_reference": _as_json(authorization_reference),
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            self._validate_summary_bounds(summary)
            current = self._require_current(
                connection, responsibility_id, expected_revision
            )
            self._require_nonterminal(current)
            if current.active_run_id is not None or current.active_wait_id is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "A goal cannot change while its responsibility is running or waiting.",
                )
            previous_goal = self._require_goal(
                connection,
                responsibility_id,
                current.goal_revision,
            )
            previous_criteria = {
                criterion.criterion_id: criterion for criterion in previous_goal.criteria
            }
            next_criteria = {
                criterion.criterion_id: criterion for criterion in criteria
            }
            weakens_existing_goal = any(
                criterion_id not in next_criteria
                or next_criteria[criterion_id] != previous
                for criterion_id, previous in previous_criteria.items()
            )
            if weakens_existing_goal and authorization_reference is None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Changing or removing an existing success criterion requires authorization.",
                )
            timestamp = utc_now()
            goal = GoalRevision(
                goal_id=current.goal_id,
                responsibility_id=responsibility_id,
                revision=current.goal_revision + 1,
                summary=summary,
                criteria=criteria,
                source_references=source_references,
                authorization_reference=authorization_reference,
                change_reason=change_reason,
                created_at=timestamp,
            )
            updated = ResponsibilitySnapshot.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "goal_revision": goal.revision,
                        "latest_checkpoint_id": None,
                        "updated_at": timestamp,
                        "state_reason": "goal revised",
                    }
                ).model_dump(mode="json")
            )
            self._write_snapshot(connection, current, updated)
            self._insert_goal(connection, goal)
            self._insert_revision(
                connection,
                updated,
                operation="revise_goal",
                details={"goal": goal.model_dump(mode="json")},
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="revise_goal",
                responsibility_id=responsibility_id,
                previous_revision=current.revision,
                new_revision=updated.revision,
                result_kind="goal",
                result_id=goal.goal_id,
                result_version=str(goal.revision),
            )
            return updated, receipt

        snapshot, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="revise_goal",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_snapshot,
        )
        return ResponsibilityMutationResult(
            snapshot=snapshot,
            receipt=receipt,
            duplicate=duplicate,
        )

    def record_checkpoint(
        self,
        responsibility_id: ResponsibilityId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        summary: str,
        run_id: RunId | None = None,
        progress: tuple[str, ...] = (),
        criterion_progress: tuple[CriterionProgress, ...] = (),
        evidence_references: tuple[EvidenceReference, ...] = (),
        open_questions: tuple[str, ...] = (),
        next_steps: tuple[str, ...] = (),
        operation_fingerprints: tuple[str, ...] = (),
        effects: tuple[EffectReference, ...] | None = None,
    ) -> tuple[ResponsibilityMutationResult, ResponsibilityCheckpoint]:
        command_payload = {
            "responsibility_id": responsibility_id,
            "expected_revision": expected_revision,
            "summary": summary,
            "run_id": run_id,
            "progress": progress,
            "criterion_progress": _as_json(criterion_progress),
            "evidence_references": _as_json(evidence_references),
            "open_questions": open_questions,
            "next_steps": next_steps,
            "operation_fingerprints": operation_fingerprints,
            "effects": _as_json(effects),
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            self._validate_checkpoint_bounds(
                summary=summary,
                progress=progress,
                criterion_progress=criterion_progress,
                evidence_references=evidence_references,
                open_questions=open_questions,
                next_steps=next_steps,
                operation_fingerprints=operation_fingerprints,
                effects=effects,
            )
            current = self._require_current(
                connection, responsibility_id, expected_revision
            )
            self._require_nonterminal(current)
            if current.status not in {
                ResponsibilityStatus.ACTIVE,
                ResponsibilityStatus.PAUSED,
            }:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "A checkpoint cannot be added while the responsibility is waiting or blocked.",
                )
            if current.active_run_id != run_id:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_RUN_CONFLICT,
                    "The checkpoint Run does not own this responsibility.",
                )
            if operation_fingerprints:
                if run_id is None:
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_INVALID_TRANSITION,
                        "A checkpoint without a Run cannot cite operation fingerprints.",
                    )
                rows = connection.execute(
                    """
                    SELECT operation_fingerprint
                    FROM responsibility_budget_reservations
                    WHERE account_id = ? AND run_id = ? AND status IN (?, ?)
                    """,
                    (
                        current.budget_account_id,
                        run_id,
                        BudgetReservationState.SETTLED.value,
                        BudgetReservationState.UNCERTAIN.value,
                    ),
                ).fetchall()
                known_operations = {
                    str(row["operation_fingerprint"]) for row in rows
                }
                if not set(operation_fingerprints).issubset(known_operations):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_INVALID_TRANSITION,
                        "Checkpoint operations must refer to durable budget reservations.",
                    )
            goal = self._require_goal(
                connection,
                responsibility_id,
                current.goal_revision,
            )
            progress_ids = [item.criterion_id for item in criterion_progress]
            goal_ids = {item.criterion_id for item in goal.criteria}
            if len(progress_ids) != len(set(progress_ids)) or not set(
                progress_ids
            ).issubset(goal_ids):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Checkpoint criterion progress must uniquely reference the current goal.",
                )
            next_effects = self._merge_effects(current.effects, effects)
            timestamp = utc_now()
            checkpoint_id = new_checkpoint_id()
            progress_facts = self._checkpoint_progress_facts(
                connection,
                current,
                run_id=run_id,
                criterion_progress=criterion_progress,
                evidence_references=evidence_references,
                effect_updates=effects or (),
                effective_effects=next_effects,
            )
            self._record_progress_facts(
                connection,
                current,
                checkpoint_id=checkpoint_id,
                facts=progress_facts,
                timestamp=timestamp,
            )
            signature = self._responsibility_progress_signature(
                connection,
                current.responsibility_id,
            )
            checkpoint = ResponsibilityCheckpoint(
                checkpoint_id=checkpoint_id,
                responsibility_id=responsibility_id,
                sequence=current.checkpoint_sequence + 1,
                goal_revision=current.goal_revision,
                run_id=run_id,
                summary=summary,
                progress=progress,
                criterion_progress=criterion_progress,
                evidence_references=evidence_references,
                open_questions=open_questions,
                next_steps=next_steps,
                operation_fingerprints=operation_fingerprints,
                progress_signature=signature,
                created_at=timestamp,
            )
            if checkpoint.utf8_size() > self._config.max_checkpoint_utf8_bytes:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_PAYLOAD_TOO_LARGE,
                    "The responsibility checkpoint is too large.",
                )
            updated = ResponsibilitySnapshot.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "latest_checkpoint_id": checkpoint.checkpoint_id,
                        "checkpoint_sequence": checkpoint.sequence,
                        "effects": next_effects,
                        "updated_at": timestamp,
                    }
                ).model_dump(mode="json")
            )
            self._write_snapshot(connection, current, updated)
            self._insert_checkpoint(connection, checkpoint)
            self._insert_revision(
                connection,
                updated,
                operation="checkpoint",
                details={"checkpoint_id": checkpoint.checkpoint_id},
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="checkpoint",
                responsibility_id=responsibility_id,
                previous_revision=current.revision,
                new_revision=updated.revision,
                result_kind="checkpoint",
                result_id=checkpoint.checkpoint_id,
                result_version=str(checkpoint.sequence),
            )
            return (updated, checkpoint), receipt

        value, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="checkpoint",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_checkpoint,
        )
        snapshot, checkpoint = value
        return (
            ResponsibilityMutationResult(
                snapshot=snapshot,
                receipt=receipt,
                duplicate=duplicate,
            ),
            checkpoint,
        )

    def attach_run(
        self,
        responsibility_id: ResponsibilityId,
        run_id: RunId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        reason: str = "initial Run grant",
    ) -> tuple[ResponsibilityMutationResult, BudgetGrant]:
        command_payload = {
            "responsibility_id": responsibility_id,
            "run_id": run_id,
            "expected_revision": expected_revision,
            "reason": reason,
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            current = self._require_current(
                connection, responsibility_id, expected_revision
            )
            if current.status != ResponsibilityStatus.ACTIVE:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Only an active responsibility may start a Run.",
                )
            if current.active_run_id is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_RUN_CONFLICT,
                    "The responsibility already has an active Run.",
                    retryable=True,
                )
            run_row = connection.execute(
                "SELECT status FROM runs WHERE run_id = ?", (run_id,)
            ).fetchone()
            if run_row is None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_RUN_CONFLICT,
                    "The Run does not exist in runtime state.",
                )
            if str(run_row["status"]) not in {"queued", "running"}:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_RUN_CONFLICT,
                    "Only a queued or running Run may be linked to a responsibility.",
                )
            standalone_row = connection.execute(
                """
                SELECT account_id FROM responsibility_budget_accounts
                WHERE owner_kind = ? AND owner_id = ?
                """,
                (BudgetOwnerKind.RUN.value, run_id),
            ).fetchone()
            if standalone_row is not None:
                adoption = connection.execute(
                    """
                    SELECT responsibility_id, target_account_id
                    FROM responsibility_budget_adoptions
                    WHERE source_account_id = ?
                    """,
                    (str(standalone_row["account_id"]),),
                ).fetchone()
                if (
                    adoption is None
                    or str(adoption["responsibility_id"]) != responsibility_id
                    or str(adoption["target_account_id"])
                    != current.budget_account_id
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                        "Adopt the standalone Run budget before linking the Run.",
                    )
            existing_link = connection.execute(
                "SELECT responsibility_id FROM responsibility_run_links WHERE run_id = ?",
                (run_id,),
            ).fetchone()
            if existing_link is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_RUN_CONFLICT,
                    "The Run is already linked to a responsibility.",
                )
            account = self._require_account(connection, current.budget_account_id)
            requested = self._initial_grant_vector()
            approved = self._clip_grant(account, requested)
            if not approved:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_EXHAUSTED,
                    "The responsibility has no initial budget headroom.",
                )
            timestamp = utc_now()
            grant = BudgetGrant(
                grant_id=new_budget_grant_id(),
                account_id=account.account_id,
                run_id=run_id,
                amounts=approved,
                reason=reason,
                created_at=timestamp,
            )
            updated_account = self._grant_account(account, approved, timestamp)
            self._write_account(connection, account, updated_account)
            self._insert_grant(connection, grant)
            link = ResponsibilityRunLink(
                responsibility_id=responsibility_id,
                run_id=run_id,
                start_checkpoint_id=current.latest_checkpoint_id,
                grant_id=grant.grant_id,
                linked_at=timestamp,
            )
            self._insert_run_link(connection, link)
            updated = ResponsibilitySnapshot.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "active_run_id": run_id,
                        "updated_at": timestamp,
                    }
                ).model_dump(mode="json")
            )
            self._write_snapshot(connection, current, updated)
            self._insert_revision(
                connection,
                updated,
                operation="attach_run",
                details={
                    "run_link": link.model_dump(mode="json"),
                    "grant": grant.model_dump(mode="json"),
                },
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="attach_run",
                responsibility_id=responsibility_id,
                previous_revision=current.revision,
                new_revision=updated.revision,
                result_kind="run_link",
                result_id=run_id,
                result_version=str(updated.revision),
            )
            return (updated, grant), receipt

        value, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="attach_run",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_run_link,
        )
        snapshot, grant = value
        return (
            ResponsibilityMutationResult(
                snapshot=snapshot,
                receipt=receipt,
                duplicate=duplicate,
            ),
            grant,
        )

    def close_run(
        self,
        responsibility_id: ResponsibilityId,
        run_id: RunId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        terminal_status: str,
        end_checkpoint_id: str,
        unresolved_effects: tuple[EffectReference, ...] | None = None,
    ) -> ResponsibilityMutationResult:
        command_payload = {
            "responsibility_id": responsibility_id,
            "run_id": run_id,
            "expected_revision": expected_revision,
            "terminal_status": terminal_status,
            "end_checkpoint_id": end_checkpoint_id,
            "unresolved_effects": _as_json(unresolved_effects),
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            current = self._require_current(
                connection, responsibility_id, expected_revision
            )
            if current.active_run_id != run_id:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_RUN_CONFLICT,
                    "The Run no longer owns this responsibility.",
                )
            run_row = connection.execute(
                "SELECT status FROM runs WHERE run_id = ?", (run_id,)
            ).fetchone()
            terminal_run_statuses = {"completed", "failed", "cancelled", "timed_out"}
            if (
                run_row is None
                or str(run_row["status"]) != terminal_status
                or terminal_status not in terminal_run_statuses
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_RUN_CONFLICT,
                    "The Run link can close only after the matching Run terminal state is durable.",
                )
            if connection.execute(
                """
                SELECT 1 FROM responsibility_budget_reservations
                WHERE run_id = ? AND status = ? LIMIT 1
                """,
                (run_id, BudgetReservationState.RESERVED.value),
            ).fetchone() is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "Settle, release, or mark each Run reservation uncertain before closing it.",
                )
            checkpoint = self._require_checkpoint(connection, end_checkpoint_id)
            if (
                checkpoint.responsibility_id != responsibility_id
                or checkpoint.run_id != run_id
                or checkpoint.checkpoint_id != current.latest_checkpoint_id
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_RUN_CONFLICT,
                    "The Run can close only from its latest responsibility checkpoint.",
                )
            next_effects = self._merge_effects(
                current.effects,
                unresolved_effects,
            )
            timestamp = utc_now()
            closure = ResponsibilityRunClosure(
                responsibility_id=responsibility_id,
                run_id=run_id,
                terminal_status=terminal_status,
                end_checkpoint_id=checkpoint.checkpoint_id,
                unresolved_effects=tuple(
                    effect
                    for effect in next_effects
                    if effect.state in {EffectState.OPEN, EffectState.UNCERTAIN}
                ),
                closed_at=timestamp,
            )
            self._insert_run_closure(connection, closure)
            updated = ResponsibilitySnapshot.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "status": ResponsibilityStatus.PAUSED,
                        "active_run_id": None,
                        "effects": next_effects,
                        "updated_at": timestamp,
                        "state_reason": (
                            f"Run {terminal_status}; lifecycle disposition pending"
                        ),
                    }
                ).model_dump(mode="json")
            )
            self._write_snapshot(connection, current, updated)
            self._insert_revision(
                connection,
                updated,
                operation="close_run",
                details={"closure": closure.model_dump(mode="json")},
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="close_run",
                responsibility_id=responsibility_id,
                previous_revision=current.revision,
                new_revision=updated.revision,
                result_kind="run_closure",
                result_id=run_id,
                result_version=str(updated.revision),
            )
            return updated, receipt

        snapshot, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="close_run",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_snapshot,
        )
        return ResponsibilityMutationResult(
            snapshot=snapshot,
            receipt=receipt,
            duplicate=duplicate,
        )

    def complete(
        self,
        proposal: CompletionProposal,
        *,
        producer_id: str,
        idempotency_key: str,
    ) -> ResponsibilityMutationResult:
        command_payload = proposal.model_dump(mode="json")

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            current = self._require_current(
                connection,
                proposal.responsibility_id,
                proposal.expected_revision,
            )
            if current.status not in {
                ResponsibilityStatus.ACTIVE,
                ResponsibilityStatus.PAUSED,
            }:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_COMPLETION_REJECTED,
                    "The responsibility cannot complete from its current state.",
                )
            self._require_idle(current, completion=True)
            if current.has_unclosed_effects:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_COMPLETION_REJECTED,
                    "Open or uncertain effects prevent completion.",
                )
            if proposal.goal_revision != current.goal_revision:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_COMPLETION_REJECTED,
                    "Completion was proposed against a stale goal revision.",
                )
            checkpoint = self._require_checkpoint(connection, proposal.checkpoint_id)
            if (
                checkpoint.responsibility_id != current.responsibility_id
                or checkpoint.checkpoint_id != current.latest_checkpoint_id
                or checkpoint.goal_revision != current.goal_revision
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_COMPLETION_REJECTED,
                    "Completion must reference the latest checkpoint for the current goal.",
                )
            account = self._require_account(connection, current.budget_account_id)
            if account.reserved:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_COMPLETION_REJECTED,
                    "Unsettled budget reservations prevent completion.",
                )
            goal = self._require_goal(
                connection,
                current.responsibility_id,
                current.goal_revision,
            )
            satisfactions = {
                satisfaction.criterion_id: satisfaction
                for satisfaction in proposal.satisfactions
            }
            checkpoint_evidence = {
                evidence.identity()
                for evidence in checkpoint.evidence_references
            }
            for progress_item in checkpoint.criterion_progress:
                checkpoint_evidence.update(
                    evidence.identity()
                    for evidence in progress_item.evidence_references
                )
            criterion_ids = {criterion.criterion_id for criterion in goal.criteria}
            if len(satisfactions) != len(proposal.satisfactions) or set(
                satisfactions
            ) != criterion_ids:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_COMPLETION_REJECTED,
                    "Completion must cover every current success criterion exactly once.",
                )
            for criterion in goal.criteria:
                satisfaction = satisfactions[criterion.criterion_id]
                if criterion.evidence_required and not satisfaction.evidence_references:
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_COMPLETION_REJECTED,
                        f"Criterion {criterion.criterion_id} requires evidence.",
                    )
                if any(
                    evidence.identity() not in checkpoint_evidence
                    for evidence in satisfaction.evidence_references
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_COMPLETION_REJECTED,
                        f"Criterion {criterion.criterion_id} cites evidence outside the final checkpoint.",
                    )
                if (
                    criterion.user_acceptance_required
                    and satisfaction.user_acceptance_reference is None
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_COMPLETION_REJECTED,
                        f"Criterion {criterion.criterion_id} requires user acceptance.",
                    )
                if (
                    satisfaction.user_acceptance_reference is not None
                    and satisfaction.user_acceptance_reference.identity()
                    not in checkpoint_evidence
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_COMPLETION_REJECTED,
                        f"Criterion {criterion.criterion_id} user acceptance is not in the final checkpoint.",
                    )
            timestamp = utc_now()
            updated = ResponsibilitySnapshot.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "status": ResponsibilityStatus.COMPLETED,
                        "state_reason": proposal.summary,
                        "updated_at": timestamp,
                        "terminal_at": timestamp,
                    }
                ).model_dump(mode="json")
            )
            self._write_snapshot(connection, current, updated)
            self._insert_revision(
                connection,
                updated,
                operation="complete",
                details={"proposal": proposal.model_dump(mode="json")},
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="complete",
                responsibility_id=current.responsibility_id,
                previous_revision=current.revision,
                new_revision=updated.revision,
                result_kind="responsibility",
                result_id=current.responsibility_id,
                result_version=str(updated.revision),
            )
            return updated, receipt

        snapshot, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="complete",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_snapshot,
        )
        return ResponsibilityMutationResult(
            snapshot=snapshot,
            receipt=receipt,
            duplicate=duplicate,
        )

    def cancel(
        self,
        responsibility_id: ResponsibilityId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        reason: str,
        authorization_reference: StableObjectReference,
        effect_disposition: str,
        disposition_evidence: tuple[EvidenceReference, ...] = (),
    ) -> ResponsibilityMutationResult:
        return self._simple_transition(
            responsibility_id,
            expected_revision=expected_revision,
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="cancel",
            allowed={
                ResponsibilityStatus.ACTIVE,
                ResponsibilityStatus.PAUSED,
                ResponsibilityStatus.BLOCKED,
            },
            target=ResponsibilityStatus.CANCELLED,
            reason=reason,
            details={
                "authorization_reference": authorization_reference.model_dump(
                    mode="json"
                ),
                "effect_disposition": effect_disposition,
                "disposition_evidence": _as_json(disposition_evidence),
            },
        )

    def supersede(
        self,
        responsibility_id: ResponsibilityId,
        successor_responsibility_id: ResponsibilityId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        reason: str,
        authorization_reference: StableObjectReference,
        effect_disposition: str,
    ) -> ResponsibilityMutationResult:
        command_payload = {
            "responsibility_id": responsibility_id,
            "successor_responsibility_id": successor_responsibility_id,
            "expected_revision": expected_revision,
            "reason": reason,
            "authorization_reference": authorization_reference.model_dump(mode="json"),
            "effect_disposition": effect_disposition,
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            current = self._require_current(
                connection, responsibility_id, expected_revision
            )
            self._require_nonterminal(current)
            self._require_idle(current)
            if not effect_disposition.strip() or len(
                effect_disposition
            ) > self._config.max_summary_chars:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Superseding requires a bounded unresolved-effect disposition.",
                )
            successor = self._require_snapshot(connection, successor_responsibility_id)
            if successor.status.terminal or successor.responsibility_id == responsibility_id:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "A responsibility can only be superseded by another live responsibility.",
                )
            timestamp = utc_now()
            updated = ResponsibilitySnapshot.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "status": ResponsibilityStatus.SUPERSEDED,
                        "successor_responsibility_id": successor_responsibility_id,
                        "state_reason": reason,
                        "updated_at": timestamp,
                        "terminal_at": timestamp,
                    }
                ).model_dump(mode="json")
            )
            self._write_snapshot(connection, current, updated)
            self._insert_revision(
                connection,
                updated,
                operation="supersede",
                details={
                    "successor_responsibility_id": successor_responsibility_id,
                    "authorization_reference": authorization_reference.model_dump(
                        mode="json"
                    ),
                    "effect_disposition": effect_disposition,
                },
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="supersede",
                responsibility_id=responsibility_id,
                previous_revision=current.revision,
                new_revision=updated.revision,
                result_kind="responsibility",
                result_id=responsibility_id,
                result_version=str(updated.revision),
            )
            return updated, receipt

        snapshot, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="supersede",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_snapshot,
        )
        return ResponsibilityMutationResult(
            snapshot=snapshot,
            receipt=receipt,
            duplicate=duplicate,
        )

    def ensure_run_budget(
        self,
        run_id: RunId,
        *,
        producer_id: str,
        idempotency_key: str,
        hard_limits: BudgetVector | None = None,
        metering_state: BudgetMeteringState = BudgetMeteringState.PARTIALLY_METERED,
        reason: str = "initial standalone Run grant",
    ) -> BudgetMutationResult:
        command_payload = {
            "run_id": run_id,
            "hard_limits": _as_json(hard_limits),
            "metering_state": metering_state.value,
            "reason": reason,
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            resolved_hard_limits = self._normalize_budget_vector(
                (
                    self._config.default_hard_limits
                    if hard_limits is None
                    else hard_limits
                ),
                allow_empty=True,
                allow_zero=True,
                field_name="hard_limits",
            )
            run_row = connection.execute(
                "SELECT * FROM runs WHERE run_id = ?", (run_id,)
            ).fetchone()
            if run_row is None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_RUN_CONFLICT,
                    "The Run does not exist in runtime state.",
                )
            if str(run_row["status"]) not in {"queued", "running"}:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "A terminal or waiting Run cannot create a standalone budget.",
                )
            if self._decode_payload(run_row).get("managed_child_binding") is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "A managed child cannot create a fresh standalone allowance.",
                )
            if connection.execute(
                "SELECT 1 FROM responsibility_run_links WHERE run_id = ?",
                (run_id,),
            ).fetchone() is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "A responsibility-linked Run cannot own a standalone budget account.",
                )
            existing_row = connection.execute(
                """
                SELECT * FROM responsibility_budget_accounts
                WHERE owner_kind = ? AND owner_id = ?
                """,
                (BudgetOwnerKind.RUN.value, run_id),
            ).fetchone()
            if existing_row is not None:
                account = self._decode_account(existing_row)
                if connection.execute(
                    """
                    SELECT 1 FROM responsibility_budget_adoptions
                    WHERE source_account_id = ?
                    """,
                    (account.account_id,),
                ).fetchone() is not None:
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                        "An adopted standalone Run account is permanently closed.",
                    )
                grant_row = connection.execute(
                    """
                    SELECT * FROM responsibility_budget_grants
                    WHERE account_id = ? AND run_id = ?
                    ORDER BY created_at, grant_id LIMIT 1
                    """,
                    (account.account_id, run_id),
                ).fetchone()
                grant = self._decode_grant(grant_row) if grant_row is not None else None
                receipt = self._receipt(
                    producer_id=producer_id,
                    idempotency_key=idempotency_key,
                    command_hash=command_hash,
                    operation="ensure_run_budget",
                    responsibility_id=None,
                    previous_revision=account.revision,
                    new_revision=account.revision,
                    result_kind="budget_account",
                    result_id=account.account_id,
                    result_version=str(account.revision),
                )
                return (account, grant), receipt
            timestamp = utc_now()
            account = BudgetAccountSnapshot(
                account_id=new_budget_account_id(),
                owner_kind=BudgetOwnerKind.RUN,
                owner_id=run_id,
                metering_state=metering_state,
                hard_limits=resolved_hard_limits,
                created_at=timestamp,
                updated_at=timestamp,
            )
            requested = self._initial_grant_vector()
            approved = self._clip_grant(account, requested)
            if not approved:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_EXHAUSTED,
                    "The Run has no initial budget headroom.",
                )
            grant = BudgetGrant(
                grant_id=new_budget_grant_id(),
                account_id=account.account_id,
                run_id=run_id,
                amounts=approved,
                reason=reason,
                created_at=timestamp,
            )
            account = self._grant_account(account, approved, timestamp)
            self._insert_account(connection, account)
            self._insert_grant(connection, grant)
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="ensure_run_budget",
                responsibility_id=None,
                previous_revision=0,
                new_revision=account.revision,
                result_kind="budget_account",
                result_id=account.account_id,
                result_version=str(account.revision),
            )
            return (account, grant), receipt

        value, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="ensure_run_budget",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_budget_account,
        )
        account, grant = value
        return BudgetMutationResult(
            account=account,
            grant=grant,
            receipt=receipt,
            duplicate=duplicate,
        )

    def ensure_managed_child_budget(
        self, run_id: RunId, *, owner_run_id: RunId,
        producer_id: str, idempotency_key: str,
    ) -> BudgetMutationResult:
        """Read the original account/grant after verifying durable Run lineage."""
        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            self._validate_managed_budget_lineage(connection, run_id, owner_run_id)
            row = connection.execute(
                "SELECT * FROM responsibility_budget_accounts WHERE owner_kind = ? AND owner_id = ?",
                (BudgetOwnerKind.RUN.value, owner_run_id),
            ).fetchone()
            if row is None:
                raise HubRuntimeError(HUB_RESPONSIBILITY_BUDGET_CONFLICT, "The original parent budget is unavailable.")
            account = self._decode_account(row)
            grant_row = connection.execute(
                "SELECT * FROM responsibility_budget_grants WHERE account_id = ? AND run_id = ? ORDER BY created_at, grant_id LIMIT 1",
                (account.account_id, owner_run_id),
            ).fetchone()
            if grant_row is None:
                raise HubRuntimeError(HUB_RESPONSIBILITY_BUDGET_CONFLICT, "The original parent grant is unavailable.")
            grant = self._decode_grant(grant_row)
            receipt = self._receipt(
                producer_id=producer_id, idempotency_key=idempotency_key,
                command_hash=command_hash, operation="ensure_managed_child_budget",
                responsibility_id=None, previous_revision=account.revision,
                new_revision=account.revision, result_kind="budget_account",
                result_id=account.account_id, result_version=str(account.revision),
            )
            return (account, grant), receipt

        value, receipt, duplicate = self._execute_command(
            producer_id=producer_id, idempotency_key=idempotency_key,
            operation="ensure_managed_child_budget",
            payload={"run_id": run_id, "owner_run_id": owner_run_id},
            mutate=mutate, duplicate_loader=self._duplicate_budget_account,
        )
        account, grant = value
        return BudgetMutationResult(account=account, grant=grant, receipt=receipt, duplicate=duplicate)

    def reserve_budget(
        self,
        account_id: BudgetAccountId,
        grant_id: BudgetGrantId,
        run_id: RunId,
        *,
        producer_id: str,
        idempotency_key: str,
        operation_fingerprint: str,
        requested: BudgetVector,
    ) -> BudgetMutationResult:
        requested = self._normalize_budget_vector(
            requested,
            allow_empty=False,
            allow_zero=False,
            field_name="requested",
        )
        command_payload = {
            "account_id": account_id,
            "grant_id": grant_id,
            "run_id": run_id,
            "operation_fingerprint": operation_fingerprint,
            "requested": _as_json(requested),
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            account = self._require_account(connection, account_id)
            self._validate_budget_run_usage(connection, account, run_id)
            if (
                account.owner_kind == BudgetOwnerKind.RUN
                and connection.execute(
                    """
                    SELECT 1 FROM responsibility_budget_adoptions
                    WHERE source_account_id = ?
                    """,
                    (account.account_id,),
                ).fetchone()
                is not None
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "An adopted standalone Run account cannot reserve new usage.",
                )
            grant = self._require_grant(connection, grant_id)
            if grant.account_id != account_id or (
                grant.run_id != run_id
                and not (account.owner_kind == BudgetOwnerKind.RUN and grant.run_id == account.owner_id)
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "The budget grant does not belong to this account and Run.",
                )
            existing_row = connection.execute(
                """
                SELECT * FROM responsibility_budget_reservations
                WHERE account_id = ? AND operation_fingerprint = ?
                """,
                (account_id, operation_fingerprint),
            ).fetchone()
            if existing_row is not None:
                existing = self._decode_reservation(existing_row)
                if (
                    existing.grant_id != grant_id
                    or existing.run_id != run_id
                    or existing.requested != requested
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                        "The operation fingerprint is already bound to another reservation.",
                    )
                receipt = self._receipt(
                    producer_id=producer_id,
                    idempotency_key=idempotency_key,
                    command_hash=command_hash,
                    operation="reserve_budget",
                    responsibility_id=self._account_responsibility_id(account),
                    previous_revision=account.revision,
                    new_revision=account.revision,
                    result_kind="budget_reservation",
                    result_id=existing.reservation_id,
                    result_version=existing.status.value,
                )
                return (account, existing), receipt
            account_available = self._account_available(account)
            managed_usage = account.owner_kind == BudgetOwnerKind.RUN and account.owner_id != run_id
            # Standalone renewals add to the same Run's allowance. Keep the
            # grant as an audit anchor, not a separate ceiling on each operation.
            # Do not newly combine grants while an uncertain reservation is held.
            requires_exact_grant = not managed_usage and (
                account.owner_kind == BudgetOwnerKind.RESPONSIBILITY
                or self._account_has_uncertain(connection, account_id)
            )
            if (
                not self._vector_contains(account_available, requested)
                or (requires_exact_grant and not self._vector_contains(self._grant_available(connection, grant), requested))
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_EXHAUSTED,
                    "The requested operation exceeds the Run's available budget.",
                )
            timestamp = utc_now()
            reservation = BudgetReservation(
                reservation_id=new_budget_reservation_id(),
                account_id=account_id,
                grant_id=grant_id,
                run_id=run_id,
                operation_fingerprint=operation_fingerprint,
                requested=requested,
                created_at=timestamp,
                updated_at=timestamp,
            )
            updated_account = self._update_account_vectors(
                account,
                reserved=_add_vectors(account.reserved, requested),
                consumed=account.consumed,
                timestamp=timestamp,
            )
            self._write_account(connection, account, updated_account)
            self._insert_reservation(connection, reservation)
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="reserve_budget",
                responsibility_id=self._account_responsibility_id(account),
                previous_revision=account.revision,
                new_revision=updated_account.revision,
                result_kind="budget_reservation",
                result_id=reservation.reservation_id,
                result_version=reservation.status.value,
            )
            self._insert_ledger(
                connection,
                account_id=account_id,
                run_id=run_id,
                reservation_id=reservation.reservation_id,
                entry_kind="reserve",
                amounts=requested,
                command_id=receipt.command_id,
                created_at=timestamp,
            )
            return (updated_account, reservation), receipt

        value, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="reserve_budget",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_reservation,
        )
        account, reservation = value
        return BudgetMutationResult(
            account=account,
            reservation=reservation,
            receipt=receipt,
            duplicate=duplicate,
        )

    def adopt_run_budget(
        self,
        responsibility_id: ResponsibilityId,
        run_id: RunId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
    ) -> BudgetMutationResult:
        command_payload = {
            "responsibility_id": responsibility_id,
            "run_id": run_id,
            "expected_revision": expected_revision,
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            responsibility = self._require_current(
                connection,
                responsibility_id,
                expected_revision,
            )
            if responsibility.status != ResponsibilityStatus.ACTIVE:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Only an active responsibility can adopt a standalone Run budget.",
                )
            self._require_idle(responsibility)
            source_row = connection.execute(
                """
                SELECT * FROM responsibility_budget_accounts
                WHERE owner_kind = ? AND owner_id = ?
                """,
                (BudgetOwnerKind.RUN.value, run_id),
            ).fetchone()
            if source_row is None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_NOT_FOUND,
                    "The standalone Run budget account was not found.",
                )
            source = self._decode_account(source_row)
            if source.reserved:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "Settle or release standalone Run reservations before adoption.",
                )
            if source.overrun:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "A Run budget overrun requires explicit review before adoption.",
                )
            if connection.execute(
                """
                SELECT 1 FROM responsibility_budget_adoptions
                WHERE run_id = ? OR source_account_id = ?
                """,
                (run_id, source.account_id),
            ).fetchone() is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "The standalone Run budget was already adopted.",
                )
            target = self._require_account(
                connection,
                responsibility.budget_account_id,
            )
            if target.overrun:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "The responsibility budget overrun must be reviewed before adoption.",
                )
            if self._clip_grant(target, source.consumed) != source.consumed:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_EXHAUSTED,
                    "The responsibility hard limit cannot absorb the Run's prior usage.",
                )
            timestamp = utc_now()
            updated_target = BudgetAccountSnapshot.model_validate(
                target.model_copy(
                    update={
                        "revision": target.revision + 1,
                        "granted": _add_vectors(target.granted, source.consumed),
                        "consumed": _add_vectors(target.consumed, source.consumed),
                        "updated_at": timestamp,
                    }
                ).model_dump(mode="json")
            )
            adoption = BudgetAdoptionReceipt(
                adoption_id=new_budget_adoption_id(),
                run_id=run_id,
                source_account_id=source.account_id,
                responsibility_id=responsibility_id,
                target_account_id=target.account_id,
                transferred_consumed=source.consumed,
                source_revision=source.revision,
                target_previous_revision=target.revision,
                target_new_revision=updated_target.revision,
                created_at=timestamp,
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="adopt_run_budget",
                responsibility_id=responsibility_id,
                previous_revision=target.revision,
                new_revision=updated_target.revision,
                result_kind="budget_adoption",
                result_id=adoption.adoption_id,
                result_version=str(updated_target.revision),
            )
            self._write_account(connection, target, updated_target)
            self._insert_adoption(connection, adoption)
            self._insert_ledger(
                connection,
                account_id=target.account_id,
                run_id=run_id,
                reservation_id=None,
                entry_kind="adopt_consumed",
                amounts=source.consumed,
                command_id=receipt.command_id,
                created_at=timestamp,
            )
            return (updated_target, adoption), receipt

        value, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="adopt_run_budget",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_adoption,
        )
        account, adoption = value
        return BudgetMutationResult(
            account=account,
            adoption=adoption,
            receipt=receipt,
            duplicate=duplicate,
        )

    def settle_budget(
        self,
        reservation_id: BudgetReservationId,
        *,
        producer_id: str,
        idempotency_key: str,
        actual: BudgetVector,
    ) -> BudgetMutationResult:
        actual = self._normalize_budget_vector(
            actual,
            allow_empty=True,
            allow_zero=True,
            field_name="actual",
        )
        return self._finish_reservation(
            reservation_id,
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="settle_budget",
            target=BudgetReservationState.SETTLED,
            actual=actual,
            allowed_sources={BudgetReservationState.RESERVED},
            reconciliation_reference=None,
        )

    def release_budget(
        self,
        reservation_id: BudgetReservationId,
        *,
        producer_id: str,
        idempotency_key: str,
    ) -> BudgetMutationResult:
        return self._finish_reservation(
            reservation_id,
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="release_budget",
            target=BudgetReservationState.RELEASED,
            actual={},
            allowed_sources={BudgetReservationState.RESERVED},
            reconciliation_reference=None,
        )

    def reconcile_uncertain_budget(
        self,
        reservation_id: BudgetReservationId,
        *,
        producer_id: str,
        idempotency_key: str,
        target: BudgetReservationState,
        reconciliation_reference: EvidenceReference,
        actual: BudgetVector | None = None,
    ) -> BudgetMutationResult:
        if target not in {
            BudgetReservationState.SETTLED,
            BudgetReservationState.RELEASED,
        }:
            raise ValueError("uncertain budget reconciliation must settle or release")
        normalized_actual = self._normalize_budget_vector(
            actual or {},
            allow_empty=True,
            allow_zero=True,
            field_name="actual",
        )
        if target == BudgetReservationState.RELEASED and normalized_actual:
            raise ValueError("released budget reconciliation cannot contain actual usage")
        return self._finish_reservation(
            reservation_id,
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="reconcile_uncertain_budget",
            target=target,
            actual=normalized_actual,
            allowed_sources={BudgetReservationState.UNCERTAIN},
            reconciliation_reference=reconciliation_reference,
        )

    def mark_budget_uncertain(
        self,
        reservation_id: BudgetReservationId,
        *,
        producer_id: str,
        idempotency_key: str,
    ) -> BudgetMutationResult:
        command_payload = {"reservation_id": reservation_id}

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            reservation = self._require_reservation(connection, reservation_id)
            account = self._require_account(connection, reservation.account_id)
            if reservation.status not in {
                BudgetReservationState.RESERVED,
                BudgetReservationState.UNCERTAIN,
            }:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "Only an unsettled reservation can become uncertain.",
                )
            timestamp = utc_now()
            updated_reservation = BudgetReservation.model_validate(
                reservation.model_copy(
                    update={
                        "status": BudgetReservationState.UNCERTAIN,
                        "updated_at": timestamp,
                    }
                ).model_dump(mode="json")
            )
            if reservation.status != BudgetReservationState.UNCERTAIN:
                self._write_reservation(connection, reservation, updated_reservation)
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="mark_budget_uncertain",
                responsibility_id=self._account_responsibility_id(account),
                previous_revision=account.revision,
                new_revision=account.revision,
                result_kind="budget_reservation",
                result_id=reservation_id,
                result_version=BudgetReservationState.UNCERTAIN.value,
            )
            return (account, updated_reservation), receipt

        value, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="mark_budget_uncertain",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_reservation,
        )
        account, reservation = value
        return BudgetMutationResult(
            account=account,
            reservation=reservation,
            receipt=receipt,
            duplicate=duplicate,
        )

    def review_renewal(
        self,
        request: BudgetRenewalRequest,
        *,
        producer_id: str,
        idempotency_key: str,
    ) -> BudgetMutationResult:
        command_payload = request.model_dump(mode="json")

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            account = self._require_account(connection, request.account_id)
            if account.owner_kind == BudgetOwnerKind.RUN and account.owner_id != request.run_id:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "A managed child cannot renew the original owner's approved allowance.",
                )
            self._validate_renewal_owner(connection, account, request)
            previous_request = self._latest_renewal_request(connection, account.account_id)
            policy_result = self._budget_policy.review(
                account=account,
                request=request,
                previous_progress_signature=(
                    previous_request.progress_signature
                    if previous_request is not None
                    else None
                ),
                has_uncertain_effect=(
                    request.has_uncertain_effect
                    or self._account_has_uncertain_effect(connection, account)
                ),
                has_uncertain_reservation=self._account_has_uncertain(
                    connection, account.account_id
                ),
            )
            outcome = policy_result.outcome
            approved = policy_result.approved
            reason_codes = policy_result.reason_codes
            no_progress_windows = policy_result.no_progress_windows
            timestamp = utc_now()
            next_granted = (
                _add_vectors(account.granted, approved)
                if approved
                else account.granted
            )
            decision = BudgetRenewalDecision(
                renewal_id=request.renewal_id,
                outcome=outcome,
                approved=approved,
                reason_codes=reason_codes,
                decided_at=timestamp,
            )
            updated_account = BudgetAccountSnapshot.model_validate(
                account.model_copy(
                    update={
                        "revision": account.revision + 1,
                        "granted": next_granted,
                        "overrun": self._budget_overrun(
                            next_granted,
                            account.reserved,
                            account.consumed,
                        ),
                        "no_progress_windows": no_progress_windows,
                        "updated_at": timestamp,
                    }
                ).model_dump(mode="json")
            )
            self._write_account(connection, account, updated_account)
            grant = None
            if approved:
                grant = BudgetGrant(
                    grant_id=new_budget_grant_id(),
                    account_id=account.account_id,
                    run_id=request.run_id,
                    amounts=approved,
                    reason="approved budget renewal",
                    renewal_id=request.renewal_id,
                    created_at=timestamp,
                )
                self._insert_grant(connection, grant)
            self._insert_renewal(connection, request, decision)
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="review_renewal",
                responsibility_id=self._account_responsibility_id(account),
                previous_revision=account.revision,
                new_revision=updated_account.revision,
                result_kind="budget_renewal",
                result_id=request.renewal_id,
                result_version=decision.outcome.value,
            )
            return (updated_account, grant, decision), receipt

        value, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="review_renewal",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_renewal,
        )
        account, grant, decision = value
        return BudgetMutationResult(
            account=account,
            grant=grant,
            renewal_decision=decision,
            receipt=receipt,
            duplicate=duplicate,
        )

    def add_migration_candidate(
        self,
        *,
        producer_id: str,
        idempotency_key: str,
        source_reference: StableObjectReference,
        reason: str,
        proposed_title: str,
        proposed_goal: str,
    ) -> ResponsibilityMigrationMutationResult:
        command_payload = {
            "source_reference": source_reference.model_dump(mode="json"),
            "reason": reason,
            "proposed_title": proposed_title,
            "proposed_goal": proposed_goal,
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            existing = connection.execute(
                """
                SELECT * FROM responsibility_migration_candidates
                WHERE source_owner = ? AND source_id = ?
                """,
                (source_reference.owner_module, source_reference.reference_id),
            ).fetchone()
            if existing is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CONFLICT,
                    "This source already has a migration candidate.",
                )
            timestamp = utc_now()
            candidate = ResponsibilityMigrationCandidate(
                candidate_id=new_responsibility_candidate_id(),
                source_reference=source_reference,
                reason=reason,
                proposed_title=proposed_title,
                proposed_goal=proposed_goal,
                created_at=timestamp,
                updated_at=timestamp,
            )
            self._insert_candidate(connection, candidate)
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="add_migration_candidate",
                responsibility_id=None,
                previous_revision=None,
                new_revision=None,
                result_kind="migration_candidate",
                result_id=candidate.candidate_id,
                result_version=candidate.status.value,
            )
            return candidate, receipt

        candidate, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="add_migration_candidate",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_candidate,
        )
        return ResponsibilityMigrationMutationResult(
            candidate=candidate,
            receipt=receipt,
            duplicate=duplicate,
        )

    def review_migration_candidate(
        self,
        candidate_id: str,
        *,
        producer_id: str,
        idempotency_key: str,
        status: MigrationCandidateStatus,
        review_reference: StableObjectReference,
    ) -> ResponsibilityMigrationMutationResult:
        if status == MigrationCandidateStatus.PENDING_REVIEW:
            raise ValueError("review must accept or reject the migration candidate")
        command_payload = {
            "candidate_id": candidate_id,
            "status": status.value,
            "review_reference": review_reference.model_dump(mode="json"),
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            current = self._require_candidate(connection, candidate_id)
            if current.status != MigrationCandidateStatus.PENDING_REVIEW:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "The migration candidate has already been reviewed.",
                )
            timestamp = utc_now()
            updated = ResponsibilityMigrationCandidate.model_validate(
                current.model_copy(
                    update={
                        "status": status,
                        "review_reference": review_reference,
                        "updated_at": timestamp,
                    }
                ).model_dump(mode="json")
            )
            self._write_candidate(connection, current, updated)
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation="review_migration_candidate",
                responsibility_id=None,
                previous_revision=None,
                new_revision=None,
                result_kind="migration_candidate",
                result_id=candidate_id,
                result_version=updated.status.value,
            )
            return updated, receipt

        candidate, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation="review_migration_candidate",
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_candidate,
        )
        return ResponsibilityMigrationMutationResult(
            candidate=candidate,
            receipt=receipt,
            duplicate=duplicate,
        )

    def get(self, responsibility_id: ResponsibilityId) -> ResponsibilitySnapshot:
        row = self._database.read_one(
            "SELECT * FROM responsibilities WHERE responsibility_id = ?",
            (responsibility_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Responsibility was not found.",
                details={"responsibility_id": responsibility_id},
            )
        if responsibility_id in self._damaged_responsibility_ids:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility history or references are damaged.",
                details={"responsibility_id": responsibility_id},
            )
        snapshot = self._decode_snapshot(row)
        self._validate_recovery_references(snapshot)
        return snapshot

    def get_command_receipt(
        self, command_id: str
    ) -> ResponsibilityCommandReceipt:
        row = self._database.read_one(
            "SELECT * FROM responsibility_commands WHERE command_id = ?",
            (command_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Responsibility command receipt was not found.",
            )
        return self._decode_command_receipt(row)

    def page(
        self,
        *,
        statuses: tuple[ResponsibilityStatus, ...] = (),
        cursor: str | None = None,
        limit: int | None = None,
    ) -> ResponsibilityPage:
        page_size = self._bounded_page_size(limit)
        clauses: list[str] = []
        parameters: list[Any] = []
        if cursor is not None:
            clauses.append("responsibility_id > ?")
            parameters.append(cursor)
        if statuses:
            placeholders = ", ".join("?" for _ in statuses)
            clauses.append(f"status IN ({placeholders})")
            parameters.extend(status.value for status in statuses)
        where = f"WHERE {' AND '.join(clauses)}" if clauses else ""
        rows = self._database.read_all(
            f"""
            SELECT * FROM responsibilities
            {where}
            ORDER BY responsibility_id
            LIMIT ?
            """,
            (*parameters, page_size + 1),
        )
        has_more = len(rows) > page_size
        visible = rows[:page_size]
        items: list[ResponsibilitySnapshot | ResponsibilityDamageDescriptor] = []
        for row in visible:
            try:
                if str(row["responsibility_id"]) in self._damaged_responsibility_ids:
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_CORRUPTED,
                        "Responsibility history or references are damaged.",
                    )
                snapshot = self._decode_snapshot(row)
                self._validate_recovery_references(snapshot)
                items.append(snapshot)
            except Exception as exc:
                items.append(self._damage_descriptor(row, exc))
        return ResponsibilityPage(
            items=tuple(items),
            next_cursor=(str(visible[-1]["responsibility_id"]) if has_more else None),
            has_more=has_more,
        )

    def get_goal(
        self,
        responsibility_id: ResponsibilityId,
        revision: int | None = None,
    ) -> GoalRevision:
        if revision is None:
            revision = self.get(responsibility_id).goal_revision
        row = self._database.read_one(
            """
            SELECT * FROM responsibility_goals
            WHERE responsibility_id = ? AND revision = ?
            """,
            (responsibility_id, revision),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Responsibility goal revision was not found.",
            )
        return self._decode_goal(row)

    def get_checkpoint(self, checkpoint_id: str) -> ResponsibilityCheckpoint:
        row = self._database.read_one(
            "SELECT * FROM responsibility_checkpoints WHERE checkpoint_id = ?",
            (checkpoint_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Responsibility checkpoint was not found.",
            )
        return self._decode_checkpoint(row)

    def list_checkpoints(
        self,
        responsibility_id: ResponsibilityId,
        *,
        after_sequence: int = 0,
        limit: int | None = None,
    ) -> tuple[tuple[ResponsibilityCheckpoint, ...], int | None]:
        page_size = self._bounded_page_size(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM responsibility_checkpoints
            WHERE responsibility_id = ? AND sequence > ?
            ORDER BY sequence LIMIT ?
            """,
            (responsibility_id, after_sequence, page_size + 1),
        )
        has_more = len(rows) > page_size
        visible = rows[:page_size]
        values = tuple(self._decode_checkpoint(row) for row in visible)
        return values, (values[-1].sequence if has_more else None)

    def list_revisions(
        self,
        responsibility_id: ResponsibilityId,
        *,
        after_revision: int = 0,
        limit: int | None = None,
    ) -> tuple[tuple[ResponsibilityRevisionRecord, ...], int | None]:
        page_size = self._bounded_page_size(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM responsibility_revisions
            WHERE responsibility_id = ? AND revision > ?
            ORDER BY revision LIMIT ?
            """,
            (responsibility_id, after_revision, page_size + 1),
        )
        has_more = len(rows) > page_size
        visible = rows[:page_size]
        records = tuple(self._decode_revision(row) for row in visible)
        return records, (records[-1].revision if has_more else None)

    def get_wait(self, wait_id: ResponsibilityWaitId) -> ResponsibilityWait:
        row = self._database.read_one(
            "SELECT * FROM responsibility_waits WHERE wait_id = ?", (wait_id,)
        )
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Responsibility wait was not found.",
            )
        return self._decode_wait(row)

    def get_budget_account(self, account_id: BudgetAccountId) -> BudgetAccountSnapshot:
        row = self._database.read_one(
            "SELECT * FROM responsibility_budget_accounts WHERE account_id = ?",
            (account_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Budget account was not found.",
            )
        return self._decode_account(row)

    def get_standalone_run_budget(self, run_id: RunId) -> BudgetAccountSnapshot | None:
        """Read an existing original Run account, never create/adopt/renew it.

        Managed children and responsibility/adopted accounts are deliberately
        not guessed from current policy or another Run's identity.
        """
        row = self._database.read_one(
            """SELECT account.*, run.payload_codec AS run_payload_codec,
                      run.payload AS run_payload, run.payload_sha256 AS run_payload_sha256
               FROM responsibility_budget_accounts account
               JOIN runs run ON run.run_id = account.owner_id
               WHERE account.owner_kind = ? AND account.owner_id = ?
                 AND NOT EXISTS (SELECT 1 FROM responsibility_budget_adoptions adoption
                                 WHERE adoption.source_account_id = account.account_id)
                 AND NOT EXISTS (SELECT 1 FROM responsibility_run_links link
                                 WHERE link.run_id = run.run_id)""",
            (BudgetOwnerKind.RUN.value, run_id),
        )
        if row is None:
            return None
        payload = self._decode_payload(row, codec_column="run_payload_codec",
                                       payload_column="run_payload", hash_column="run_payload_sha256")
        if not isinstance(payload, dict) or payload.get("managed_child_binding") is not None:
            return None
        return self._decode_account(row)

    def observe_run_budget(self, run_id: RunId, grant: BudgetGrant) -> RunBudgetObservation | None:
        """Read the account and the supplied grant's linked usage without granting budget."""
        rows = self._database.read_all(
            """
            WITH budget_scope AS (
                SELECT a.payload_codec AS account_codec, a.payload AS account_payload,
                       a.payload_sha256 AS account_sha256,
                       a.revision AS account_revision, a.account_id AS observed_account_id,
                       g.grant_id AS observed_grant_id, g.payload_codec AS grant_codec,
                       g.payload AS grant_payload, g.payload_sha256 AS grant_sha256,
                       (SELECT renewal.outcome FROM responsibility_budget_renewals renewal
                        WHERE renewal.account_id = a.account_id AND renewal.run_id = g.run_id
                        ORDER BY renewal.decided_at DESC, renewal.renewal_id DESC LIMIT 1) AS last_renewal,
                       EXISTS (SELECT 1 FROM responsibility_budget_reservations pending
                               WHERE pending.account_id = a.account_id AND pending.status = 'uncertain') AS uncertain
                FROM responsibility_budget_accounts a
                JOIN responsibility_budget_grants g ON g.account_id = a.account_id AND g.run_id = a.owner_id
                JOIN runs run ON run.run_id = a.owner_id
                WHERE a.owner_kind = 'run' AND a.owner_id = ? AND run.status = 'running'
                  AND a.account_id = ? AND g.grant_id = ?
                  AND NOT EXISTS (SELECT 1 FROM responsibility_budget_adoptions adoption
                                  WHERE adoption.source_account_id = a.account_id)
                  AND NOT EXISTS (SELECT 1 FROM responsibility_run_links link WHERE link.run_id = run.run_id)
            )
            SELECT reservation.*, budget_scope.* FROM budget_scope
            LEFT JOIN responsibility_budget_reservations reservation
              ON reservation.account_id = budget_scope.observed_account_id
             AND reservation.grant_id = budget_scope.observed_grant_id
            """,
            (run_id, grant.account_id, grant.grant_id),
        )
        if not rows:
            return None
        row = rows[0]
        account = BudgetAccountSnapshot.model_validate(self._decode_payload(
            row, codec_column="account_codec", payload_column="account_payload",
            hash_column="account_sha256",
        ))
        persisted_grant = BudgetGrant.model_validate(self._decode_payload(
            row, codec_column="grant_codec", payload_column="grant_payload",
            hash_column="grant_sha256",
        ))
        if (account.owner_kind != BudgetOwnerKind.RUN or account.owner_id != run_id
                or account.account_id != grant.account_id or account.revision != row["account_revision"]
                or persisted_grant.run_id != run_id or persisted_grant != grant):
            raise HubRuntimeError(HUB_RESPONSIBILITY_CORRUPTED, "Observed Run budget does not match its owner.")
        return RunBudgetObservation(
            account=account,
            grant_available=self._remaining_grant(persisted_grant, (
                self._decode_reservation(item) for item in rows if item["reservation_id"] is not None
            )),
            account_available=self._account_available(account),
            last_renewal=row["last_renewal"],
            uncertain_reservation=bool(row["uncertain"]),
        )

    def get_budget_grant(self, grant_id: BudgetGrantId) -> BudgetGrant:
        row = self._database.read_one(
            "SELECT * FROM responsibility_budget_grants WHERE grant_id = ?",
            (grant_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Budget grant was not found.",
            )
        return self._decode_grant(row)

    def get_budget_reservation(
        self, reservation_id: BudgetReservationId
    ) -> BudgetReservation:
        row = self._database.read_one(
            """
            SELECT * FROM responsibility_budget_reservations
            WHERE reservation_id = ?
            """,
            (reservation_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Budget reservation was not found.",
            )
        return self._decode_reservation(row)

    def list_run_links(
        self,
        responsibility_id: ResponsibilityId,
        *,
        cursor: str | None = None,
        limit: int | None = None,
    ) -> tuple[tuple[ResponsibilityRunLink, ...], str | None]:
        page_size = self._bounded_page_size(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM responsibility_run_links
            WHERE responsibility_id = ? AND run_id > ?
            ORDER BY run_id LIMIT ?
            """,
            (responsibility_id, cursor or "", page_size + 1),
        )
        has_more = len(rows) > page_size
        visible = rows[:page_size]
        values = tuple(self._decode_run_link(row) for row in visible)
        return values, (values[-1].run_id if has_more else None)

    def get_run_closure(self, run_id: RunId) -> ResponsibilityRunClosure | None:
        row = self._database.read_one(
            "SELECT * FROM responsibility_run_closures WHERE run_id = ?",
            (run_id,),
        )
        return (
            ResponsibilityRunClosure.model_validate(self._decode_payload(row))
            if row is not None
            else None
        )

    def get_wait_closure(
        self, wait_id: ResponsibilityWaitId
    ) -> ResponsibilityWaitClosure | None:
        row = self._database.read_one(
            "SELECT * FROM responsibility_wait_closures WHERE wait_id = ?",
            (wait_id,),
        )
        return (
            ResponsibilityWaitClosure.model_validate(self._decode_payload(row))
            if row is not None
            else None
        )

    def list_budget_grants(
        self,
        account_id: BudgetAccountId,
        *,
        cursor: str | None = None,
        limit: int | None = None,
    ) -> tuple[tuple[BudgetGrant, ...], str | None]:
        page_size = self._bounded_page_size(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM responsibility_budget_grants
            WHERE account_id = ? AND grant_id > ?
            ORDER BY grant_id LIMIT ?
            """,
            (account_id, cursor or "", page_size + 1),
        )
        has_more = len(rows) > page_size
        visible = rows[:page_size]
        values = tuple(self._decode_grant(row) for row in visible)
        return values, (values[-1].grant_id if has_more else None)

    def list_budget_reservations(
        self,
        account_id: BudgetAccountId,
        *,
        cursor: str | None = None,
        limit: int | None = None,
    ) -> tuple[tuple[BudgetReservation, ...], str | None]:
        page_size = self._bounded_page_size(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM responsibility_budget_reservations
            WHERE account_id = ? AND reservation_id > ?
            ORDER BY reservation_id LIMIT ?
            """,
            (account_id, cursor or "", page_size + 1),
        )
        has_more = len(rows) > page_size
        visible = rows[:page_size]
        values = tuple(self._decode_reservation(row) for row in visible)
        return values, (values[-1].reservation_id if has_more else None)

    def list_budget_ledger(
        self,
        account_id: BudgetAccountId,
        *,
        after_entry_id: int = 0,
        limit: int | None = None,
    ) -> tuple[tuple[BudgetLedgerEntry, ...], int | None]:
        page_size = self._bounded_page_size(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM responsibility_budget_ledger
            WHERE account_id = ? AND entry_id > ?
            ORDER BY entry_id LIMIT ?
            """,
            (account_id, after_entry_id, page_size + 1),
        )
        has_more = len(rows) > page_size
        visible = rows[:page_size]
        values = tuple(
            BudgetLedgerEntry(
                entry_id=int(row["entry_id"]),
                account_id=str(row["account_id"]),
                run_id=str(row["run_id"]),
                reservation_id=row["reservation_id"],
                entry_kind=str(row["entry_kind"]),
                dimension=str(row["dimension"]),
                amount=int(row["amount"]),
                command_id=str(row["command_id"]),
                created_at=str(row["created_at"]),
            )
            for row in visible
        )
        return values, (values[-1].entry_id if has_more else None)

    def list_budget_renewals(
        self,
        account_id: BudgetAccountId,
        *,
        cursor: str | None = None,
        limit: int | None = None,
    ) -> tuple[tuple[BudgetRenewalRecord, ...], str | None]:
        page_size = self._bounded_page_size(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM responsibility_budget_renewals
            WHERE account_id = ? AND renewal_id > ?
            ORDER BY renewal_id LIMIT ?
            """,
            (account_id, cursor or "", page_size + 1),
        )
        has_more = len(rows) > page_size
        visible = rows[:page_size]
        values: list[BudgetRenewalRecord] = []
        for row in visible:
            request, decision = self._decode_renewal(row)
            grant_row = self._database.read_one(
                "SELECT grant_id FROM responsibility_budget_grants WHERE renewal_id = ?",
                (request.renewal_id,),
            )
            values.append(
                BudgetRenewalRecord(
                    request=request,
                    decision=decision,
                    grant_id=(str(grant_row["grant_id"]) if grant_row else None),
                )
            )
        result = tuple(values)
        return result, (result[-1].request.renewal_id if has_more else None)

    def get_budget_adoption_for_run(
        self, run_id: RunId
    ) -> BudgetAdoptionReceipt | None:
        row = self._database.read_one(
            "SELECT * FROM responsibility_budget_adoptions WHERE run_id = ?",
            (run_id,),
        )
        return self._decode_adoption(row) if row is not None else None

    def budget_progress_signature(
        self,
        account_id: BudgetAccountId,
        run_id: RunId,
    ) -> str:
        with self._database.transaction() as connection:
            account = self._require_account(connection, account_id)
            return self._budget_progress_signature(connection, account, run_id)

    def list_migration_candidates(
        self,
        *,
        status: MigrationCandidateStatus | None = None,
        cursor: str | None = None,
        limit: int | None = None,
    ) -> tuple[tuple[ResponsibilityMigrationCandidate, ...], str | None]:
        page_size = self._bounded_page_size(limit)
        clauses: list[str] = []
        parameters: list[Any] = []
        if cursor is not None:
            clauses.append("candidate_id > ?")
            parameters.append(cursor)
        if status is not None:
            clauses.append("status = ?")
            parameters.append(status.value)
        where = f"WHERE {' AND '.join(clauses)}" if clauses else ""
        rows = self._database.read_all(
            f"""
            SELECT * FROM responsibility_migration_candidates
            {where}
            ORDER BY candidate_id LIMIT ?
            """,
            (*parameters, page_size + 1),
        )
        has_more = len(rows) > page_size
        visible = rows[:page_size]
        values = tuple(self._decode_candidate(row) for row in visible)
        return values, (values[-1].candidate_id if has_more else None)

    def list_conflicts(
        self,
        *,
        after_observed_at: str | None = None,
        limit: int | None = None,
    ) -> tuple[ResponsibilityConflict, ...]:
        page_size = self._bounded_page_size(limit)
        if after_observed_at is None:
            rows = self._database.read_all(
                """
                SELECT * FROM responsibility_conflicts
                ORDER BY observed_at, conflict_id LIMIT ?
                """,
                (page_size,),
            )
        else:
            rows = self._database.read_all(
                """
                SELECT * FROM responsibility_conflicts
                WHERE observed_at > ?
                ORDER BY observed_at, conflict_id LIMIT ?
                """,
                (after_observed_at, page_size),
            )
        return tuple(self._decode_conflict(row) for row in rows)

    def page_conflicts(
        self,
        *,
        cursor: str | None = None,
        limit: int | None = None,
    ) -> tuple[tuple[ResponsibilityConflict, ...], str | None]:
        page_size = self._bounded_page_size(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM responsibility_conflicts
            WHERE conflict_id > ?
            ORDER BY conflict_id LIMIT ?
            """,
            (cursor or "", page_size + 1),
        )
        has_more = len(rows) > page_size
        visible = rows[:page_size]
        values = tuple(self._decode_conflict(row) for row in visible)
        return values, (values[-1].conflict_id if has_more else None)

    def prepare_legacy_progress_baselines(self) -> None:
        """Materialize pre-ledger facts before a migrated responsibility can run."""

        cursor = ""
        while True:
            rows = self._database.read_all(
                """
                SELECT responsibility_id
                FROM responsibility_progress_baseline_manifests
                WHERE state = 'pending' AND responsibility_id > ?
                ORDER BY responsibility_id LIMIT ?
                """,
                (cursor, self._config.max_page_size),
            )
            if not rows:
                return
            for row in rows:
                responsibility_id = str(row["responsibility_id"])
                try:
                    self._hydrate_legacy_progress_baseline(responsibility_id)
                except HubRuntimeError as exc:
                    if exc.code != HUB_RESPONSIBILITY_CORRUPTED:
                        raise
                    self._mark_legacy_progress_baseline_damaged(
                        responsibility_id,
                        failure_code=exc.code,
                    )
                cursor = responsibility_id

    def _hydrate_legacy_progress_baseline(
        self,
        responsibility_id: ResponsibilityId,
    ) -> None:
        with self._database.transaction() as connection:
            row = connection.execute(
                """
                SELECT manifest.state, baseline.checkpoint_id,
                       baseline.progress_signature,
                       baseline.migrated_from_schema
                FROM responsibility_progress_baseline_manifests AS manifest
                LEFT JOIN responsibility_progress_baselines AS baseline
                  ON baseline.responsibility_id = manifest.responsibility_id
                WHERE manifest.responsibility_id = ?
                """,
                (responsibility_id,),
            ).fetchone()
            if row is None or str(row["state"]) != "pending":
                return
            checkpoint_id = row["checkpoint_id"]
            try:
                migrated_from_schema = int(row["migrated_from_schema"])
            except (TypeError, ValueError) as exc:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Legacy progress baseline schema provenance is invalid.",
                ) from exc
            if checkpoint_id is None or migrated_from_schema != 6:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Legacy progress baseline metadata is incomplete.",
                )
            baseline = self._require_hydration_checkpoint(
                connection,
                str(checkpoint_id),
            )
            snapshot_row = connection.execute(
                "SELECT * FROM responsibilities WHERE responsibility_id = ?",
                (responsibility_id,),
            ).fetchone()
            if snapshot_row is None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Legacy progress baseline has no responsibility.",
                )
            snapshot = self._decode_snapshot(snapshot_row)
            if (
                baseline.responsibility_id != responsibility_id
                or baseline.progress_signature != str(row["progress_signature"])
                or baseline.sequence > snapshot.checkpoint_sequence
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Legacy progress baseline checkpoint is inconsistent.",
                )

            connection.execute(
                """
                DELETE FROM responsibility_progress_baseline_facts
                WHERE responsibility_id = ?
                """,
                (responsibility_id,),
            )
            checkpoint_cursor = connection.execute(
                """
                SELECT * FROM responsibility_checkpoints
                WHERE responsibility_id = ? AND sequence <= ?
                ORDER BY sequence
                """,
                (responsibility_id, baseline.sequence),
            )
            try:
                while checkpoint_rows := checkpoint_cursor.fetchmany(
                    self._config.max_page_size
                ):
                    for checkpoint_row in checkpoint_rows:
                        checkpoint = self._decode_checkpoint(checkpoint_row)
                        for progress in checkpoint.criterion_progress:
                            for reference in progress.evidence_references:
                                self._insert_baseline_progress_fact(
                                    connection,
                                    responsibility_id,
                                    _progress_fact(
                                        "criterion_evidence",
                                        {
                                            "criterion_id": progress.criterion_id,
                                            "evidence": reference.model_dump(
                                                mode="json"
                                            ),
                                        },
                                    ),
                                )
                        for reference in checkpoint.evidence_references:
                            self._insert_baseline_progress_fact(
                                connection,
                                responsibility_id,
                                _progress_fact(
                                    "evidence",
                                    reference.model_dump(mode="json"),
                                ),
                            )
                        if checkpoint.run_id is not None:
                            reservation_cursor = connection.execute(
                                """
                                SELECT * FROM responsibility_budget_reservations
                                WHERE account_id = ? AND run_id = ? AND status = ?
                                ORDER BY operation_fingerprint, reservation_id
                                """,
                                (
                                    snapshot.budget_account_id,
                                    checkpoint.run_id,
                                    BudgetReservationState.SETTLED.value,
                                ),
                            )
                            try:
                                while reservation_rows := (
                                    reservation_cursor.fetchmany(
                                        self._config.max_page_size
                                    )
                                ):
                                    for reservation_row in reservation_rows:
                                        reservation = self._decode_reservation(
                                            reservation_row
                                        )
                                        if any(
                                            amount > 0
                                            for amount in reservation.actual.values()
                                        ):
                                            self._insert_baseline_progress_fact(
                                                connection,
                                                responsibility_id,
                                                _progress_fact(
                                                    "settled_operation",
                                                    {
                                                        "operation_fingerprint": (
                                                            reservation.operation_fingerprint
                                                        ),
                                                        "actual": reservation.actual,
                                                    },
                                                ),
                                            )
                            finally:
                                reservation_cursor.close()
            finally:
                checkpoint_cursor.close()

            revision_cursor = connection.execute(
                """
                SELECT * FROM responsibility_revisions
                WHERE responsibility_id = ?
                ORDER BY revision
                """,
                (responsibility_id,),
            )
            previous_checkpoint_sequence = 0
            try:
                while revision_rows := revision_cursor.fetchmany(
                    self._config.max_page_size
                ):
                    for revision_row in revision_rows:
                        revision = self._decode_revision(revision_row)
                        revision_checkpoint_id = _checkpoint_revision_identity(
                            previous_checkpoint_sequence,
                            revision,
                        )
                        previous_checkpoint_sequence = (
                            revision.snapshot.checkpoint_sequence
                        )
                        if revision_checkpoint_id is None:
                            continue
                        revision_checkpoint = self._require_hydration_checkpoint(
                            connection,
                            revision_checkpoint_id,
                        )
                        if (
                            revision_checkpoint.responsibility_id
                            != responsibility_id
                            or revision.snapshot.checkpoint_sequence
                            != revision_checkpoint.sequence
                            or revision.snapshot.goal_revision
                            != revision_checkpoint.goal_revision
                        ):
                            raise HubRuntimeError(
                                HUB_RESPONSIBILITY_CORRUPTED,
                                "Checkpoint revision does not match its checkpoint.",
                            )
                        if revision_checkpoint.sequence > baseline.sequence:
                            continue
                        for effect in revision.snapshot.effects:
                            if effect.observation_reference is None:
                                continue
                            self._insert_baseline_progress_fact(
                                connection,
                                responsibility_id,
                                _progress_fact(
                                    "effect_observation",
                                    {
                                        "effect": effect.effect.model_dump(
                                            mode="json"
                                        ),
                                        "state": effect.state.value,
                                        "observation": (
                                            effect.observation_reference.model_dump(
                                                mode="json"
                                            )
                                        ),
                                    },
                                ),
                            )
            finally:
                revision_cursor.close()
            if previous_checkpoint_sequence != snapshot.checkpoint_sequence:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Revision history does not reach the current checkpoint sequence.",
                )

            fact_count, facts_sha256 = self._baseline_progress_fact_manifest(
                connection,
                responsibility_id,
            )
            timestamp = utc_now().isoformat()
            updated = connection.execute(
                """
                UPDATE responsibility_progress_baseline_manifests
                SET state = 'ready', fact_count = ?, facts_sha256 = ?,
                    hydrated_at = ?, failure_code = NULL, updated_at = ?
                WHERE responsibility_id = ? AND state = 'pending'
                """,
                (
                    fact_count,
                    facts_sha256,
                    timestamp,
                    timestamp,
                    responsibility_id,
                ),
            )
            if updated.rowcount != 1:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Legacy progress baseline changed during hydration.",
                )

    def _require_hydration_checkpoint(
        self,
        connection: Any,
        checkpoint_id: str,
    ) -> ResponsibilityCheckpoint:
        row = connection.execute(
            """
            SELECT * FROM responsibility_checkpoints WHERE checkpoint_id = ?
            """,
            (checkpoint_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Legacy progress history references a missing checkpoint.",
            )
        return self._decode_checkpoint(row)

    def _mark_legacy_progress_baseline_damaged(
        self,
        responsibility_id: ResponsibilityId,
        *,
        failure_code: str,
    ) -> None:
        with self._database.transaction() as connection:
            connection.execute(
                """
                DELETE FROM responsibility_progress_baseline_facts
                WHERE responsibility_id = ?
                """,
                (responsibility_id,),
            )
            timestamp = utc_now().isoformat()
            connection.execute(
                """
                UPDATE responsibility_progress_baseline_manifests
                SET state = 'damaged', fact_count = NULL, facts_sha256 = NULL,
                    hydrated_at = NULL, failure_code = ?, updated_at = ?
                WHERE responsibility_id = ? AND state = 'pending'
                """,
                (failure_code, timestamp, responsibility_id),
            )

    def recover_incomplete(self) -> ResponsibilityRecoverySnapshot:
        uncertain_ids: list[BudgetReservationId] = []
        budget_overrun_accounts: list[BudgetAccountId] = []
        damaged_budget_records: list[str] = []
        with self._database.transaction() as connection:
            cursor = connection.execute(
                """
                SELECT * FROM responsibility_budget_reservations
                WHERE status = ?
                ORDER BY reservation_id
                """,
                (BudgetReservationState.RESERVED.value,),
            )
            timestamp = utc_now()
            while rows := cursor.fetchmany(self._config.max_page_size):
                for row in rows:
                    try:
                        reservation = self._decode_reservation(row)
                    except Exception:
                        damaged_budget_records.append(str(row["reservation_id"]))
                        continue
                    updated = BudgetReservation.model_validate(
                        reservation.model_copy(
                            update={
                                "status": BudgetReservationState.UNCERTAIN,
                                "updated_at": timestamp,
                            }
                        ).model_dump(mode="json")
                    )
                    self._write_reservation(connection, reservation, updated)
                    uncertain_ids.append(updated.reservation_id)
            cursor.close()
            uncertain_cursor = connection.execute(
                """
                SELECT reservation_id FROM responsibility_budget_reservations
                WHERE status = ? ORDER BY reservation_id
                """,
                (BudgetReservationState.UNCERTAIN.value,),
            )
            uncertain_ids = []
            while rows := uncertain_cursor.fetchmany(self._config.max_page_size):
                uncertain_ids.extend(str(row["reservation_id"]) for row in rows)
            uncertain_cursor.close()
        for row in self._database.iter_rows(
            "SELECT * FROM responsibility_budget_accounts ORDER BY account_id",
            batch_size=self._config.max_page_size,
        ):
            try:
                account = self._decode_account(row)
            except Exception:
                damaged_budget_records.append(str(row["account_id"]))
                continue
            if account.overrun:
                budget_overrun_accounts.append(account.account_id)
        runnable: list[ResponsibilityId] = []
        active_runs: list[ResponsibilityId] = []
        waiting: list[ResponsibilityId] = []
        satisfied_waits: list[ResponsibilityWaitId] = []
        expired_waits: list[ResponsibilityWaitId] = []
        review_due_waits: list[ResponsibilityWaitId] = []
        paused: list[ResponsibilityId] = []
        blocked: list[ResponsibilityId] = []
        mismatches: list[ResponsibilityId] = []
        damaged: list[ResponsibilityId] = []
        for row in self._database.iter_rows(
            "SELECT * FROM responsibilities ORDER BY responsibility_id",
            batch_size=self._config.max_page_size,
        ):
            responsibility_id = str(row["responsibility_id"])
            try:
                snapshot = self._decode_snapshot(row)
                self._validate_recovery_references(
                    snapshot,
                    deep_history=True,
                )
            except Exception:
                damaged.append(responsibility_id)
                continue
            if snapshot.status == ResponsibilityStatus.ACTIVE:
                if snapshot.active_run_id is None:
                    runnable.append(snapshot.responsibility_id)
                elif not self._run_is_live(snapshot.active_run_id):
                    mismatches.append(snapshot.responsibility_id)
                else:
                    active_runs.append(snapshot.responsibility_id)
            elif snapshot.status in {
                ResponsibilityStatus.WAITING_FOR_USER,
                ResponsibilityStatus.WAITING_FOR_TIME,
                ResponsibilityStatus.WAITING_FOR_EXTERNAL,
            }:
                try:
                    if snapshot.active_wait_id is None:
                        raise ValueError("waiting responsibility has no wait ID")
                    wait = self.get_wait(snapshot.active_wait_id)
                except Exception:
                    damaged.append(snapshot.responsibility_id)
                    continue
                waiting.append(snapshot.responsibility_id)
                now = utc_now()
                if wait.expires_at is not None and now >= wait.expires_at:
                    expired_waits.append(wait.wait_id)
                elif (
                    wait.kind == ResponsibilityWaitKind.TIME
                    and wait.not_before is not None
                    and now >= wait.not_before
                ):
                    satisfied_waits.append(wait.wait_id)
                if wait.review_at is not None and now >= wait.review_at:
                    review_due_waits.append(wait.wait_id)
            elif snapshot.status == ResponsibilityStatus.PAUSED:
                paused.append(snapshot.responsibility_id)
            elif snapshot.status == ResponsibilityStatus.BLOCKED:
                blocked.append(snapshot.responsibility_id)
        self._damaged_responsibility_ids = set(damaged)
        return ResponsibilityRecoverySnapshot(
            runnable=tuple(runnable),
            active_runs=tuple(active_runs),
            waiting=tuple(waiting),
            satisfied_waits=tuple(satisfied_waits),
            expired_waits=tuple(expired_waits),
            review_due_waits=tuple(review_due_waits),
            paused=tuple(paused),
            blocked=tuple(blocked),
            active_run_mismatches=tuple(mismatches),
            uncertain_reservations=tuple(uncertain_ids),
            budget_overrun_accounts=tuple(budget_overrun_accounts),
            damaged_budget_records=tuple(damaged_budget_records),
            damaged=tuple(damaged),
        )

    def _validate_recovery_references(
        self,
        snapshot: ResponsibilitySnapshot,
        *,
        deep_history: bool = False,
    ) -> None:
        goal = self.get_goal(
            snapshot.responsibility_id,
            snapshot.goal_revision,
        )
        if goal.goal_id != snapshot.goal_id:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility goal identity does not match its snapshot.",
            )
        account = self.get_budget_account(snapshot.budget_account_id)
        if (
            account.owner_kind != BudgetOwnerKind.RESPONSIBILITY
            or account.owner_id != snapshot.responsibility_id
        ):
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility budget owner does not match its snapshot.",
            )
        if deep_history:
            for table, sequence_column, expected in (
                (
                    "responsibility_revisions",
                    "revision",
                    snapshot.revision,
                ),
                (
                    "responsibility_goals",
                    "revision",
                    snapshot.goal_revision,
                ),
                (
                    "responsibility_checkpoints",
                    "sequence",
                    snapshot.checkpoint_sequence,
                ),
            ):
                stats = self._database.read_one(
                    f"""
                    SELECT COUNT(*) AS item_count,
                           MIN({sequence_column}) AS first_sequence,
                           MAX({sequence_column}) AS last_sequence
                    FROM {table} WHERE responsibility_id = ?
                    """,
                    (snapshot.responsibility_id,),
                )
                count = int(stats["item_count"])
                first = stats["first_sequence"]
                last = stats["last_sequence"]
                if count != expected or (
                    expected > 0
                    and (int(first) != 1 or int(last) != expected)
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_CORRUPTED,
                        "Responsibility durable history contains a sequence gap.",
                    )
            self._validate_history_payloads(snapshot)
        latest_checkpoint_row = self._database.read_one(
            """
            SELECT * FROM responsibility_checkpoints
            WHERE responsibility_id = ?
            ORDER BY sequence DESC LIMIT 1
            """,
            (snapshot.responsibility_id,),
        )
        latest_checkpoint = (
            self._decode_checkpoint(latest_checkpoint_row)
            if latest_checkpoint_row is not None
            else None
        )
        if snapshot.checkpoint_sequence == 0:
            if latest_checkpoint is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Responsibility checkpoint history exceeds its snapshot.",
                )
        elif (
            latest_checkpoint is None
            or latest_checkpoint.sequence != snapshot.checkpoint_sequence
        ):
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility checkpoint history does not match its snapshot.",
            )
        elif snapshot.latest_checkpoint_id is None:
            if latest_checkpoint.goal_revision >= snapshot.goal_revision:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Only a newer goal may invalidate the latest checkpoint reference.",
                )
        elif (
            latest_checkpoint.checkpoint_id != snapshot.latest_checkpoint_id
            or latest_checkpoint.goal_revision != snapshot.goal_revision
        ):
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility checkpoint does not match its snapshot.",
            )
        progress_baseline_signature: str | None = None
        progress_baseline_sequence: int | None = None
        if deep_history:
            baseline_row = self._database.read_one(
                """
                SELECT baseline.checkpoint_id,
                       baseline.progress_signature,
                       baseline.migrated_from_schema,
                       checkpoint.responsibility_id AS checkpoint_owner,
                       checkpoint.sequence AS checkpoint_sequence,
                       checkpoint.progress_signature AS checkpoint_signature,
                       manifest.state AS manifest_state,
                       manifest.fact_count AS manifest_fact_count,
                       manifest.facts_sha256 AS manifest_facts_sha256,
                       manifest.hydrated_at AS manifest_hydrated_at,
                       manifest.failure_code AS manifest_failure_code
                FROM responsibility_progress_baselines AS baseline
                LEFT JOIN responsibility_checkpoints AS checkpoint
                  ON checkpoint.checkpoint_id = baseline.checkpoint_id
                LEFT JOIN responsibility_progress_baseline_manifests AS manifest
                  ON manifest.responsibility_id = baseline.responsibility_id
                WHERE baseline.responsibility_id = ?
                """,
                (snapshot.responsibility_id,),
            )
            if baseline_row is not None:
                progress_baseline_signature = str(
                    baseline_row["progress_signature"]
                )
                checkpoint_sequence = baseline_row["checkpoint_sequence"]
                if (
                    latest_checkpoint is None
                    or int(baseline_row["migrated_from_schema"]) != 6
                    or baseline_row["checkpoint_owner"]
                    != snapshot.responsibility_id
                    or baseline_row["checkpoint_signature"]
                    != progress_baseline_signature
                    or checkpoint_sequence is None
                    or int(checkpoint_sequence) < 1
                    or int(checkpoint_sequence) > latest_checkpoint.sequence
                    or baseline_row["manifest_state"] != "ready"
                    or baseline_row["manifest_fact_count"] is None
                    or baseline_row["manifest_facts_sha256"] is None
                    or baseline_row["manifest_hydrated_at"] is None
                    or baseline_row["manifest_failure_code"] is not None
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_CORRUPTED,
                        "Responsibility legacy progress baseline is corrupted.",
                    )
                progress_baseline_sequence = int(checkpoint_sequence)
                baseline_fact_count = 0

                def validated_baseline_fact_hashes() -> Iterable[str]:
                    nonlocal baseline_fact_count
                    for fact_row in self._database.iter_rows(
                        """
                        SELECT fact_hash, fact_kind, fact_payload
                        FROM responsibility_progress_baseline_facts
                        WHERE responsibility_id = ? ORDER BY fact_hash
                        """,
                        (snapshot.responsibility_id,),
                        batch_size=self._config.max_page_size,
                    ):
                        fact_payload = str(fact_row["fact_payload"])
                        try:
                            fact_document = json.loads(fact_payload)
                        except (
                            TypeError,
                            ValueError,
                            json.JSONDecodeError,
                        ) as exc:
                            raise HubRuntimeError(
                                HUB_RESPONSIBILITY_CORRUPTED,
                                "Legacy progress fact payload is invalid.",
                            ) from exc
                        fact_hash = str(fact_row["fact_hash"])
                        if (
                            hashlib.sha256(
                                fact_payload.encode("utf-8")
                            ).hexdigest()
                            != fact_hash
                            or _canonical_json(fact_document).decode("utf-8")
                            != fact_payload
                            or fact_document.get("kind")
                            != str(fact_row["fact_kind"])
                        ):
                            raise HubRuntimeError(
                                HUB_RESPONSIBILITY_CORRUPTED,
                                "Legacy progress fact is corrupted.",
                            )
                        baseline_fact_count += 1
                        yield fact_hash

                baseline_facts_sha256 = _progress_fact_signature(
                    snapshot.responsibility_id,
                    validated_baseline_fact_hashes(),
                )
                if (
                    baseline_fact_count
                    != int(baseline_row["manifest_fact_count"])
                    or baseline_facts_sha256
                    != str(baseline_row["manifest_facts_sha256"])
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_CORRUPTED,
                        "Legacy progress fact manifest is corrupted.",
                    )
            else:
                orphan_row = self._database.read_one(
                    """
                    SELECT
                      (SELECT COUNT(*)
                       FROM responsibility_progress_baseline_manifests
                       WHERE responsibility_id = ?) AS manifest_count,
                      (SELECT COUNT(*)
                       FROM responsibility_progress_baseline_facts
                       WHERE responsibility_id = ?) AS fact_count
                    """,
                    (snapshot.responsibility_id, snapshot.responsibility_id),
                )
                if (
                    orphan_row is not None
                    and (
                        int(orphan_row["manifest_count"]) != 0
                        or int(orphan_row["fact_count"]) != 0
                    )
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_CORRUPTED,
                        "Responsibility has orphaned legacy progress data.",
                    )
        if deep_history and latest_checkpoint is not None:
            def validated_fact_hashes() -> Iterable[str]:
                previous_hash: str | None = None
                for fact_row in self._database.iter_rows(
                    """
                    SELECT fact.fact_hash, fact.fact_kind, fact.fact_payload,
                           checkpoint.responsibility_id AS checkpoint_owner,
                           checkpoint.sequence AS checkpoint_sequence
                    FROM responsibility_progress_facts AS fact
                    LEFT JOIN responsibility_checkpoints AS checkpoint
                      ON checkpoint.checkpoint_id = fact.first_checkpoint_id
                    WHERE fact.responsibility_id = ?
                    ORDER BY fact.fact_hash, fact.goal_revision
                    """,
                    (snapshot.responsibility_id,),
                    batch_size=self._config.max_page_size,
                ):
                    fact_payload = str(fact_row["fact_payload"])
                    try:
                        fact_document = json.loads(fact_payload)
                    except (TypeError, ValueError, json.JSONDecodeError) as exc:
                        raise HubRuntimeError(
                            HUB_RESPONSIBILITY_CORRUPTED,
                            "Responsibility progress fact payload is invalid.",
                        ) from exc
                    fact_hash = str(fact_row["fact_hash"])
                    if (
                        hashlib.sha256(fact_payload.encode("utf-8")).hexdigest()
                        != fact_hash
                        or _canonical_json(fact_document).decode("utf-8")
                        != fact_payload
                        or fact_document.get("kind")
                        != str(fact_row["fact_kind"])
                        or fact_row["checkpoint_owner"]
                        != snapshot.responsibility_id
                        or (
                            progress_baseline_sequence is not None
                            and (
                                fact_row["checkpoint_sequence"] is None
                                or int(fact_row["checkpoint_sequence"])
                                <= progress_baseline_sequence
                            )
                        )
                    ):
                        raise HubRuntimeError(
                            HUB_RESPONSIBILITY_CORRUPTED,
                            "Responsibility progress fact is corrupted.",
                        )
                    if fact_hash != previous_hash:
                        yield fact_hash
                        previous_hash = fact_hash

            expected_signature = _progress_fact_signature(
                snapshot.responsibility_id,
                validated_fact_hashes(),
                baseline_signature=progress_baseline_signature,
            )
            if latest_checkpoint.progress_signature != expected_signature:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Responsibility progress signature does not match its fact ledger.",
                )
        if snapshot.active_wait_id is not None:
            wait = self.get_wait(snapshot.active_wait_id)
            expected_kind = {
                ResponsibilityStatus.WAITING_FOR_USER: ResponsibilityWaitKind.USER,
                ResponsibilityStatus.WAITING_FOR_TIME: ResponsibilityWaitKind.TIME,
                ResponsibilityStatus.WAITING_FOR_EXTERNAL: ResponsibilityWaitKind.EXTERNAL,
            }.get(snapshot.status)
            closure = self._database.read_one(
                "SELECT 1 FROM responsibility_wait_closures WHERE wait_id = ?",
                (snapshot.active_wait_id,),
            )
            if (
                wait.wait_id != snapshot.active_wait_id
                or wait.responsibility_id != snapshot.responsibility_id
                or wait.responsibility_revision != snapshot.revision
                or wait.kind != expected_kind
                or wait.checkpoint_id != snapshot.latest_checkpoint_id
                or latest_checkpoint is None
                or wait.run_id != latest_checkpoint.run_id
                or closure is not None
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Responsibility active wait does not match its snapshot.",
                )
        if snapshot.active_run_id is not None:
            row = self._database.read_one(
                """
                SELECT * FROM responsibility_run_links
                WHERE run_id = ? AND responsibility_id = ?
                """,
                (snapshot.active_run_id, snapshot.responsibility_id),
            )
            closure = self._database.read_one(
                "SELECT 1 FROM responsibility_run_closures WHERE run_id = ?",
                (snapshot.active_run_id,),
            )
            if row is None or closure is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Responsibility active Run has no durable link.",
                )
            link = self._decode_run_link(row)
            grant = self.get_budget_grant(link.grant_id)
            if (
                link.run_id != snapshot.active_run_id
                or link.responsibility_id != snapshot.responsibility_id
                or grant.account_id != snapshot.budget_account_id
                or grant.run_id != snapshot.active_run_id
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Responsibility active Run grant does not match its link.",
                )

    def _validate_history_payloads(
        self,
        snapshot: ResponsibilitySnapshot,
    ) -> None:
        expected_revision = 1
        previous_checkpoint_sequence = 0
        latest_revision_snapshot: ResponsibilitySnapshot | None = None
        for row in self._database.iter_rows(
            """
            SELECT * FROM responsibility_revisions
            WHERE responsibility_id = ? ORDER BY revision
            """,
            (snapshot.responsibility_id,),
            batch_size=self._config.max_page_size,
        ):
            record = self._decode_revision(row)
            if record.revision != expected_revision:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Responsibility revision history is not continuous.",
                )
            checkpoint_id = _checkpoint_revision_identity(
                previous_checkpoint_sequence,
                record,
            )
            previous_checkpoint_sequence = record.snapshot.checkpoint_sequence
            if checkpoint_id is not None:
                checkpoint_row = self._database.read_one(
                    """
                    SELECT * FROM responsibility_checkpoints
                    WHERE checkpoint_id = ?
                    """,
                    (checkpoint_id,),
                )
                if checkpoint_row is None:
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_CORRUPTED,
                        "Checkpoint revision references missing history.",
                    )
                checkpoint = self._decode_checkpoint(checkpoint_row)
                if (
                    checkpoint.responsibility_id != snapshot.responsibility_id
                    or checkpoint.sequence != record.snapshot.checkpoint_sequence
                    or checkpoint.goal_revision != record.snapshot.goal_revision
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_CORRUPTED,
                        "Checkpoint revision does not match checkpoint history.",
                    )
            latest_revision_snapshot = record.snapshot
            expected_revision += 1
        if (
            latest_revision_snapshot is None
            or latest_revision_snapshot.model_dump(mode="json")
            != snapshot.model_dump(mode="json")
        ):
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility current state does not match its latest revision.",
            )

        expected_goal_revision = 1
        for row in self._database.iter_rows(
            """
            SELECT * FROM responsibility_goals
            WHERE responsibility_id = ? ORDER BY revision
            """,
            (snapshot.responsibility_id,),
            batch_size=self._config.max_page_size,
        ):
            goal = self._decode_goal(row)
            if goal.revision != expected_goal_revision:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Responsibility goal history is not continuous.",
                )
            expected_goal_revision += 1

        expected_checkpoint_sequence = 1
        for row in self._database.iter_rows(
            """
            SELECT * FROM responsibility_checkpoints
            WHERE responsibility_id = ? ORDER BY sequence
            """,
            (snapshot.responsibility_id,),
            batch_size=self._config.max_page_size,
        ):
            checkpoint = self._decode_checkpoint(row)
            if checkpoint.sequence != expected_checkpoint_sequence:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Responsibility checkpoint history is not continuous.",
                )
            expected_checkpoint_sequence += 1

    def _execute_command(
        self,
        *,
        producer_id: str,
        idempotency_key: str,
        operation: str,
        payload: Any,
        mutate: Callable[[Any, str], tuple[T, ResponsibilityCommandReceipt]],
        duplicate_loader: Callable[
            [Any, ResponsibilityCommandReceipt], T
        ],
    ) -> tuple[T, ResponsibilityCommandReceipt, bool]:
        command_document = {"operation": operation, "payload": _as_json(payload)}
        encoded_command = _canonical_json(command_document)
        command_hash = hashlib.sha256(encoded_command).hexdigest()
        try:
            with self._database.transaction() as connection:
                existing = connection.execute(
                    """
                    SELECT * FROM responsibility_commands
                    WHERE producer_id = ? AND idempotency_key = ?
                    """,
                    (producer_id, idempotency_key),
                ).fetchone()
                if existing is not None:
                    receipt = self._decode_command_receipt(existing)
                    if str(existing["command_hash"]) != command_hash:
                        raise _CommandConflict(
                            _CommandConflictData(
                                producer_id=producer_id,
                                idempotency_key=idempotency_key,
                                original_command_id=str(existing["command_id"]),
                                original_hash=str(existing["command_hash"]),
                                attempted_hash=command_hash,
                            )
                        )
                    return duplicate_loader(connection, receipt), receipt, True
                if len(encoded_command) > self._config.max_command_payload_bytes:
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_PAYLOAD_TOO_LARGE,
                        "The responsibility command is too large.",
                    )
                value, receipt = mutate(connection, command_hash)
                self._insert_command(connection, receipt)
                return value, receipt, False
        except _CommandConflict as exc:
            conflict = ResponsibilityConflict(
                conflict_id=new_responsibility_conflict_id(),
                producer_id=exc.data.producer_id,
                idempotency_key=exc.data.idempotency_key,
                original_command_id=exc.data.original_command_id,
                original_hash=exc.data.original_hash,
                attempted_hash=exc.data.attempted_hash,
            )
            with self._database.transaction() as connection:
                self._insert_conflict(connection, conflict)
                stored = connection.execute(
                    """
                    SELECT * FROM responsibility_conflicts
                    WHERE producer_id = ? AND idempotency_key = ? AND attempted_hash = ?
                    """,
                    (
                        conflict.producer_id,
                        conflict.idempotency_key,
                        conflict.attempted_hash,
                    ),
                ).fetchone()
                if stored is not None:
                    conflict = self._decode_conflict(stored)
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_IDEMPOTENCY_CONFLICT,
                "The idempotency key was reused for another responsibility command.",
                details={"conflict_id": conflict.conflict_id},
            ) from exc

    def _receipt(
        self,
        *,
        producer_id: str,
        idempotency_key: str,
        command_hash: str,
        operation: str,
        responsibility_id: ResponsibilityId | None,
        previous_revision: int | None,
        new_revision: int | None,
        result_kind: str,
        result_id: str,
        result_version: str,
    ) -> ResponsibilityCommandReceipt:
        return ResponsibilityCommandReceipt(
            command_id=new_responsibility_command_id(),
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            command_hash=command_hash,
            operation=operation,
            responsibility_id=responsibility_id,
            previous_revision=previous_revision,
            new_revision=new_revision,
            result_reference=StableObjectReference(
                owner_module="beichen_hub.responsibility",
                reference_kind=result_kind,
                reference_id=result_id,
                version_id=result_version,
            ),
        )

    def _simple_transition(
        self,
        responsibility_id: ResponsibilityId,
        *,
        expected_revision: int,
        producer_id: str,
        idempotency_key: str,
        operation: str,
        allowed: set[ResponsibilityStatus],
        target: ResponsibilityStatus,
        reason: str,
        details: dict[str, Any],
        evidence_required_from: set[ResponsibilityStatus] | None = None,
    ) -> ResponsibilityMutationResult:
        command_payload = {
            "responsibility_id": responsibility_id,
            "expected_revision": expected_revision,
            "target": target.value,
            "reason": reason,
            "details": details,
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            current = self._require_current(
                connection, responsibility_id, expected_revision
            )
            if current.status not in allowed:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    f"Responsibility cannot perform {operation} from its current state.",
                )
            if (
                evidence_required_from is not None
                and current.status in evidence_required_from
                and not details.get("evidence_reference")
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Resuming a blocked responsibility requires change evidence.",
                )
            if operation == "cancel":
                disposition = details.get("effect_disposition")
                if (
                    not isinstance(disposition, str)
                    or not disposition.strip()
                    or len(disposition) > self._config.max_summary_chars
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_INVALID_TRANSITION,
                        "Cancellation requires a bounded unresolved-effect disposition.",
                    )
            self._require_idle(current)
            timestamp = utc_now()
            updated = ResponsibilitySnapshot.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "status": target,
                        "state_reason": reason,
                        "updated_at": timestamp,
                        "terminal_at": timestamp if target.terminal else None,
                    }
                ).model_dump(mode="json")
            )
            self._write_snapshot(connection, current, updated)
            self._insert_revision(
                connection,
                updated,
                operation=operation,
                details=details,
            )
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation=operation,
                responsibility_id=responsibility_id,
                previous_revision=current.revision,
                new_revision=updated.revision,
                result_kind="responsibility",
                result_id=responsibility_id,
                result_version=str(updated.revision),
            )
            return updated, receipt

        snapshot, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation=operation,
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_snapshot,
        )
        return ResponsibilityMutationResult(
            snapshot=snapshot,
            receipt=receipt,
            duplicate=duplicate,
        )

    def _require_snapshot(
        self, connection: Any, responsibility_id: ResponsibilityId
    ) -> ResponsibilitySnapshot:
        row = connection.execute(
            "SELECT * FROM responsibilities WHERE responsibility_id = ?",
            (responsibility_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Responsibility was not found.",
                details={"responsibility_id": responsibility_id},
            )
        if responsibility_id in self._damaged_responsibility_ids:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility history or references are damaged.",
                details={"responsibility_id": responsibility_id},
            )
        snapshot = self._decode_snapshot(row)
        self._validate_recovery_references(snapshot)
        return snapshot

    def _require_current(
        self,
        connection: Any,
        responsibility_id: ResponsibilityId,
        expected_revision: int,
    ) -> ResponsibilitySnapshot:
        snapshot = self._require_snapshot(connection, responsibility_id)
        if snapshot.revision != expected_revision:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CONFLICT,
                "Responsibility revision changed before the command committed.",
                retryable=True,
                details={
                    "responsibility_id": responsibility_id,
                    "expected_revision": expected_revision,
                    "actual_revision": snapshot.revision,
                },
            )
        return snapshot

    @staticmethod
    def _require_nonterminal(snapshot: ResponsibilitySnapshot) -> None:
        if snapshot.status.terminal:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_INVALID_TRANSITION,
                "A terminal responsibility cannot change.",
            )

    @staticmethod
    def _require_idle(
        snapshot: ResponsibilitySnapshot,
        *,
        completion: bool = False,
    ) -> None:
        if snapshot.active_run_id is not None or snapshot.active_wait_id is not None:
            code = (
                HUB_RESPONSIBILITY_COMPLETION_REJECTED
                if completion
                else HUB_RESPONSIBILITY_INVALID_TRANSITION
            )
            raise HubRuntimeError(
                code,
                "Close the active Run or wait before changing responsibility state.",
            )

    def _require_goal(
        self,
        connection: Any,
        responsibility_id: ResponsibilityId,
        revision: int,
    ) -> GoalRevision:
        row = connection.execute(
            """
            SELECT * FROM responsibility_goals
            WHERE responsibility_id = ? AND revision = ?
            """,
            (responsibility_id, revision),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "The responsibility goal revision is missing.",
            )
        return self._decode_goal(row)

    def _require_checkpoint(
        self, connection: Any, checkpoint_id: str
    ) -> ResponsibilityCheckpoint:
        row = connection.execute(
            "SELECT * FROM responsibility_checkpoints WHERE checkpoint_id = ?",
            (checkpoint_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Responsibility checkpoint was not found.",
            )
        return self._decode_checkpoint(row)

    def _require_wait(
        self, connection: Any, wait_id: ResponsibilityWaitId
    ) -> ResponsibilityWait:
        row = connection.execute(
            "SELECT * FROM responsibility_waits WHERE wait_id = ?", (wait_id,)
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Responsibility wait was not found.",
            )
        return self._decode_wait(row)

    def _require_account(
        self, connection: Any, account_id: BudgetAccountId
    ) -> BudgetAccountSnapshot:
        row = connection.execute(
            "SELECT * FROM responsibility_budget_accounts WHERE account_id = ?",
            (account_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Budget account was not found.",
            )
        return self._decode_account(row)

    def _require_grant(self, connection: Any, grant_id: BudgetGrantId) -> BudgetGrant:
        row = connection.execute(
            "SELECT * FROM responsibility_budget_grants WHERE grant_id = ?",
            (grant_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Budget grant was not found.",
            )
        return self._decode_grant(row)

    def _require_reservation(
        self, connection: Any, reservation_id: BudgetReservationId
    ) -> BudgetReservation:
        row = connection.execute(
            """
            SELECT * FROM responsibility_budget_reservations
            WHERE reservation_id = ?
            """,
            (reservation_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Budget reservation was not found.",
            )
        return self._decode_reservation(row)

    def _require_candidate(
        self, connection: Any, candidate_id: str
    ) -> ResponsibilityMigrationCandidate:
        row = connection.execute(
            """
            SELECT * FROM responsibility_migration_candidates
            WHERE candidate_id = ?
            """,
            (candidate_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_NOT_FOUND,
                "Responsibility migration candidate was not found.",
            )
        return self._decode_candidate(row)

    def _insert_snapshot(
        self, connection: Any, snapshot: ResponsibilitySnapshot
    ) -> None:
        encoded = self._codec.encode(snapshot.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibilities(
                responsibility_id, status, revision, goal_id, goal_revision,
                checkpoint_sequence, active_wait_id, active_run_id,
                budget_account_id, parent_responsibility_id,
                payload_codec, payload, payload_sha256, payload_bytes,
                created_at, updated_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                snapshot.responsibility_id,
                snapshot.status.value,
                snapshot.revision,
                snapshot.goal_id,
                snapshot.goal_revision,
                snapshot.checkpoint_sequence,
                snapshot.active_wait_id,
                snapshot.active_run_id,
                snapshot.budget_account_id,
                snapshot.parent_responsibility_id,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                snapshot.created_at.isoformat(),
                snapshot.updated_at.isoformat(),
            ),
        )

    def _write_snapshot(
        self,
        connection: Any,
        previous: ResponsibilitySnapshot,
        updated: ResponsibilitySnapshot,
    ) -> None:
        encoded = self._codec.encode(updated.model_dump(mode="json"))
        cursor = connection.execute(
            """
            UPDATE responsibilities SET
                status = ?, revision = ?, goal_id = ?, goal_revision = ?,
                checkpoint_sequence = ?, active_wait_id = ?, active_run_id = ?,
                budget_account_id = ?, parent_responsibility_id = ?,
                payload_codec = ?, payload = ?, payload_sha256 = ?,
                payload_bytes = ?, updated_at = ?
            WHERE responsibility_id = ? AND revision = ?
            """,
            (
                updated.status.value,
                updated.revision,
                updated.goal_id,
                updated.goal_revision,
                updated.checkpoint_sequence,
                updated.active_wait_id,
                updated.active_run_id,
                updated.budget_account_id,
                updated.parent_responsibility_id,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                updated.updated_at.isoformat(),
                previous.responsibility_id,
                previous.revision,
            ),
        )
        if cursor.rowcount != 1:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CONFLICT,
                "Responsibility revision changed during commit.",
                retryable=True,
            )

    def _insert_revision(
        self,
        connection: Any,
        snapshot: ResponsibilitySnapshot,
        *,
        operation: str,
        details: dict[str, Any],
    ) -> None:
        encoded = self._codec.encode(
            {
                "snapshot": snapshot.model_dump(mode="json"),
                "details": _as_json(details),
            }
        )
        connection.execute(
            """
            INSERT INTO responsibility_revisions(
                responsibility_id, revision, operation,
                payload_codec, payload, payload_sha256, payload_bytes,
                created_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                snapshot.responsibility_id,
                snapshot.revision,
                operation,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                snapshot.updated_at.isoformat(),
            ),
        )

    def _insert_goal(self, connection: Any, goal: GoalRevision) -> None:
        encoded = self._codec.encode(goal.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_goals(
                responsibility_id, goal_id, revision,
                payload_codec, payload, payload_sha256, payload_bytes,
                created_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                goal.responsibility_id,
                goal.goal_id,
                goal.revision,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                goal.created_at.isoformat(),
            ),
        )

    def _insert_checkpoint(
        self, connection: Any, checkpoint: ResponsibilityCheckpoint
    ) -> None:
        encoded = self._codec.encode(checkpoint.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_checkpoints(
                checkpoint_id, responsibility_id, sequence, run_id,
                progress_signature, payload_codec, payload, payload_sha256,
                payload_bytes, created_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                checkpoint.checkpoint_id,
                checkpoint.responsibility_id,
                checkpoint.sequence,
                checkpoint.run_id,
                checkpoint.progress_signature,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                checkpoint.created_at.isoformat(),
            ),
        )

    def _insert_wait(self, connection: Any, wait: ResponsibilityWait) -> None:
        encoded = self._codec.encode(wait.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_waits(
                wait_id, responsibility_id, responsibility_revision, kind,
                payload_codec, payload, payload_sha256, payload_bytes, created_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                wait.wait_id,
                wait.responsibility_id,
                wait.responsibility_revision,
                wait.kind.value,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                wait.created_at.isoformat(),
            ),
        )

    def _insert_wait_closure(
        self, connection: Any, closure: ResponsibilityWaitClosure
    ) -> None:
        encoded = self._codec.encode(closure.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_wait_closures(
                wait_id, responsibility_id, payload_codec, payload,
                payload_sha256, payload_bytes, closed_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?)
            """,
            (
                closure.wait_id,
                closure.responsibility_id,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                closure.closed_at.isoformat(),
            ),
        )

    def _insert_run_link(
        self, connection: Any, link: ResponsibilityRunLink
    ) -> None:
        encoded = self._codec.encode(link.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_run_links(
                run_id, responsibility_id, grant_id,
                payload_codec, payload, payload_sha256, payload_bytes, linked_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                link.run_id,
                link.responsibility_id,
                link.grant_id,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                link.linked_at.isoformat(),
            ),
        )

    def _insert_run_closure(
        self, connection: Any, closure: ResponsibilityRunClosure
    ) -> None:
        encoded = self._codec.encode(closure.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_run_closures(
                run_id, responsibility_id, payload_codec, payload,
                payload_sha256, payload_bytes, closed_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?)
            """,
            (
                closure.run_id,
                closure.responsibility_id,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                closure.closed_at.isoformat(),
            ),
        )

    def _insert_account(
        self, connection: Any, account: BudgetAccountSnapshot
    ) -> None:
        encoded = self._codec.encode(account.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_budget_accounts(
                account_id, owner_kind, owner_id, revision,
                payload_codec, payload, payload_sha256, payload_bytes,
                created_at, updated_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                account.account_id,
                account.owner_kind.value,
                account.owner_id,
                account.revision,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                account.created_at.isoformat(),
                account.updated_at.isoformat(),
            ),
        )

    def _write_account(
        self,
        connection: Any,
        previous: BudgetAccountSnapshot,
        updated: BudgetAccountSnapshot,
    ) -> None:
        encoded = self._codec.encode(updated.model_dump(mode="json"))
        cursor = connection.execute(
            """
            UPDATE responsibility_budget_accounts SET
                revision = ?, payload_codec = ?, payload = ?,
                payload_sha256 = ?, payload_bytes = ?, updated_at = ?
            WHERE account_id = ? AND revision = ?
            """,
            (
                updated.revision,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                updated.updated_at.isoformat(),
                previous.account_id,
                previous.revision,
            ),
        )
        if cursor.rowcount != 1:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                "Budget account revision changed during commit.",
                retryable=True,
            )

    def _insert_grant(self, connection: Any, grant: BudgetGrant) -> None:
        encoded = self._codec.encode(grant.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_budget_grants(
                grant_id, account_id, run_id, renewal_id,
                payload_codec, payload, payload_sha256, payload_bytes, created_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                grant.grant_id,
                grant.account_id,
                grant.run_id,
                grant.renewal_id,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                grant.created_at.isoformat(),
            ),
        )

    def _insert_reservation(
        self, connection: Any, reservation: BudgetReservation
    ) -> None:
        encoded = self._codec.encode(reservation.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_budget_reservations(
                reservation_id, account_id, grant_id, run_id,
                operation_fingerprint, status, payload_codec, payload,
                payload_sha256, payload_bytes, created_at, updated_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                reservation.reservation_id,
                reservation.account_id,
                reservation.grant_id,
                reservation.run_id,
                reservation.operation_fingerprint,
                reservation.status.value,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                reservation.created_at.isoformat(),
                reservation.updated_at.isoformat(),
            ),
        )

    def _write_reservation(
        self,
        connection: Any,
        previous: BudgetReservation,
        updated: BudgetReservation,
    ) -> None:
        encoded = self._codec.encode(updated.model_dump(mode="json"))
        cursor = connection.execute(
            """
            UPDATE responsibility_budget_reservations SET
                status = ?, payload_codec = ?, payload = ?, payload_sha256 = ?,
                payload_bytes = ?, updated_at = ?
            WHERE reservation_id = ? AND status = ?
            """,
            (
                updated.status.value,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                updated.updated_at.isoformat(),
                previous.reservation_id,
                previous.status.value,
            ),
        )
        if cursor.rowcount != 1:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                "Budget reservation changed during commit.",
                retryable=True,
            )

    @staticmethod
    def _insert_ledger(
        connection: Any,
        *,
        account_id: BudgetAccountId,
        run_id: RunId,
        reservation_id: BudgetReservationId | None,
        entry_kind: str,
        amounts: Mapping[BudgetDimension, int],
        command_id: str,
        created_at: datetime,
    ) -> None:
        connection.executemany(
            """
            INSERT INTO responsibility_budget_ledger(
                account_id, run_id, reservation_id, entry_kind,
                dimension, amount, command_id, created_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?)
            """,
            [
                (
                    account_id,
                    run_id,
                    reservation_id,
                    entry_kind,
                    dimension.value,
                    amount,
                    command_id,
                    created_at.isoformat(),
                )
                for dimension, amount in amounts.items()
                if amount != 0
            ],
        )

    def _insert_renewal(
        self,
        connection: Any,
        request: BudgetRenewalRequest,
        decision: BudgetRenewalDecision,
    ) -> None:
        encoded_request = self._codec.encode(request.model_dump(mode="json"))
        encoded_decision = self._codec.encode(decision.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_budget_renewals(
                renewal_id, account_id, run_id, outcome,
                request_codec, request_payload, request_sha256, request_bytes,
                decision_codec, decision_payload, decision_sha256, decision_bytes,
                decided_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                request.renewal_id,
                request.account_id,
                request.run_id,
                decision.outcome.value,
                encoded_request.codec,
                encoded_request.payload,
                encoded_request.sha256,
                encoded_request.uncompressed_bytes,
                encoded_decision.codec,
                encoded_decision.payload,
                encoded_decision.sha256,
                encoded_decision.uncompressed_bytes,
                decision.decided_at.isoformat(),
            ),
        )

    def _insert_adoption(
        self,
        connection: Any,
        adoption: BudgetAdoptionReceipt,
    ) -> None:
        encoded = self._codec.encode(adoption.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_budget_adoptions(
                adoption_id, run_id, source_account_id, responsibility_id,
                target_account_id, payload_codec, payload, payload_sha256,
                payload_bytes, created_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                adoption.adoption_id,
                adoption.run_id,
                adoption.source_account_id,
                adoption.responsibility_id,
                adoption.target_account_id,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                adoption.created_at.isoformat(),
            ),
        )

    def _insert_candidate(
        self,
        connection: Any,
        candidate: ResponsibilityMigrationCandidate,
    ) -> None:
        encoded = self._codec.encode(candidate.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_migration_candidates(
                candidate_id, source_owner, source_id, status,
                payload_codec, payload, payload_sha256, payload_bytes,
                created_at, updated_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                candidate.candidate_id,
                candidate.source_reference.owner_module,
                candidate.source_reference.reference_id,
                candidate.status.value,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                candidate.created_at.isoformat(),
                candidate.updated_at.isoformat(),
            ),
        )

    def _write_candidate(
        self,
        connection: Any,
        previous: ResponsibilityMigrationCandidate,
        updated: ResponsibilityMigrationCandidate,
    ) -> None:
        encoded = self._codec.encode(updated.model_dump(mode="json"))
        cursor = connection.execute(
            """
            UPDATE responsibility_migration_candidates SET
                status = ?, payload_codec = ?, payload = ?, payload_sha256 = ?,
                payload_bytes = ?, updated_at = ?
            WHERE candidate_id = ? AND status = ?
            """,
            (
                updated.status.value,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                updated.updated_at.isoformat(),
                previous.candidate_id,
                previous.status.value,
            ),
        )
        if cursor.rowcount != 1:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CONFLICT,
                "Migration candidate changed during review.",
                retryable=True,
            )

    def _insert_command(
        self, connection: Any, receipt: ResponsibilityCommandReceipt
    ) -> None:
        encoded = self._codec.encode(receipt.model_dump(mode="json"))
        connection.execute(
            """
            INSERT INTO responsibility_commands(
                command_id, producer_id, idempotency_key, command_hash,
                operation, receipt_codec, receipt_payload, receipt_sha256,
                receipt_bytes, committed_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                receipt.command_id,
                receipt.producer_id,
                receipt.idempotency_key,
                receipt.command_hash,
                receipt.operation,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                receipt.committed_at.isoformat(),
            ),
        )

    def _insert_conflict(
        self, connection: Any, conflict: ResponsibilityConflict
    ) -> None:
        encoded = self._codec.encode(conflict.model_dump(mode="json"))
        connection.execute(
            """
            INSERT OR IGNORE INTO responsibility_conflicts(
                conflict_id, producer_id, idempotency_key, original_command_id,
                original_hash, attempted_hash, payload_codec, payload,
                payload_sha256, payload_bytes, observed_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                conflict.conflict_id,
                conflict.producer_id,
                conflict.idempotency_key,
                conflict.original_command_id,
                conflict.original_hash,
                conflict.attempted_hash,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                conflict.observed_at.isoformat(),
            ),
        )

    def _decode_payload(
        self,
        row: Any,
        *,
        codec_column: str = "payload_codec",
        payload_column: str = "payload",
        hash_column: str = "payload_sha256",
    ) -> Any:
        return self._codec.decode(
            codec=str(row[codec_column]),
            payload=bytes(row[payload_column]),
            sha256=str(row[hash_column]),
        )

    def _decode_snapshot(self, row: Any) -> ResponsibilitySnapshot:
        try:
            snapshot = ResponsibilitySnapshot.model_validate(self._decode_payload(row))
            if (
                snapshot.responsibility_id != str(row["responsibility_id"])
                or snapshot.status.value != str(row["status"])
                or snapshot.revision != int(row["revision"])
                or snapshot.goal_revision != int(row["goal_revision"])
                or snapshot.checkpoint_sequence != int(row["checkpoint_sequence"])
                or snapshot.active_wait_id != row["active_wait_id"]
                or snapshot.active_run_id != row["active_run_id"]
                or snapshot.budget_account_id != str(row["budget_account_id"])
            ):
                raise ValueError("responsibility projection does not match payload")
            return snapshot
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Stored responsibility state is corrupted.",
                details={"responsibility_id": str(row["responsibility_id"])},
            ) from exc

    def _decode_revision(self, row: Any) -> ResponsibilityRevisionRecord:
        try:
            payload = self._decode_payload(row)
            record = ResponsibilityRevisionRecord(
                responsibility_id=str(row["responsibility_id"]),
                revision=int(row["revision"]),
                operation=str(row["operation"]),
                snapshot=ResponsibilitySnapshot.model_validate(payload["snapshot"]),
                details=dict(payload.get("details", {})),
                created_at=str(row["created_at"]),
            )
            if (
                record.snapshot.responsibility_id != record.responsibility_id
                or record.snapshot.revision != record.revision
            ):
                raise ValueError("revision snapshot mismatch")
            return record
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility revision does not match its payload.",
            ) from exc

    def _decode_goal(self, row: Any) -> GoalRevision:
        try:
            goal = GoalRevision.model_validate(self._decode_payload(row))
            if (
                goal.responsibility_id != str(row["responsibility_id"])
                or goal.goal_id != str(row["goal_id"])
                or goal.revision != int(row["revision"])
            ):
                raise ValueError("goal projection mismatch")
            return goal
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility goal projection does not match its payload.",
            ) from exc

    def _decode_checkpoint(self, row: Any) -> ResponsibilityCheckpoint:
        try:
            checkpoint = ResponsibilityCheckpoint.model_validate(
                self._decode_payload(row)
            )
            if (
                checkpoint.checkpoint_id != str(row["checkpoint_id"])
                or checkpoint.responsibility_id != str(row["responsibility_id"])
                or checkpoint.sequence != int(row["sequence"])
                or checkpoint.run_id != row["run_id"]
                or checkpoint.progress_signature != str(row["progress_signature"])
            ):
                raise ValueError("checkpoint projection mismatch")
            return checkpoint
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility checkpoint projection does not match its payload.",
            ) from exc

    def _decode_wait(self, row: Any) -> ResponsibilityWait:
        try:
            wait = ResponsibilityWait.model_validate(self._decode_payload(row))
            if (
                wait.wait_id != str(row["wait_id"])
                or wait.responsibility_id != str(row["responsibility_id"])
                or wait.responsibility_revision != int(row["responsibility_revision"])
                or wait.kind.value != str(row["kind"])
            ):
                raise ValueError("wait projection mismatch")
            return wait
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility wait projection does not match its payload.",
            ) from exc

    def _decode_run_link(self, row: Any) -> ResponsibilityRunLink:
        try:
            link = ResponsibilityRunLink.model_validate(self._decode_payload(row))
            if (
                link.run_id != str(row["run_id"])
                or link.responsibility_id != str(row["responsibility_id"])
                or link.grant_id != str(row["grant_id"])
            ):
                raise ValueError("Run link projection mismatch")
            return link
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility Run link does not match its payload.",
            ) from exc

    def _decode_account(self, row: Any) -> BudgetAccountSnapshot:
        try:
            account = BudgetAccountSnapshot.model_validate(self._decode_payload(row))
            if (
                account.account_id != str(row["account_id"])
                or account.owner_kind.value != str(row["owner_kind"])
                or account.owner_id != str(row["owner_id"])
                or account.revision != int(row["revision"])
            ):
                raise ValueError("budget account projection mismatch")
            return account
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Budget account projection does not match its payload.",
            ) from exc

    def _decode_grant(self, row: Any) -> BudgetGrant:
        try:
            grant = BudgetGrant.model_validate(self._decode_payload(row))
            if (
                grant.grant_id != str(row["grant_id"])
                or grant.account_id != str(row["account_id"])
                or grant.run_id != str(row["run_id"])
                or grant.renewal_id != row["renewal_id"]
            ):
                raise ValueError("budget grant projection mismatch")
            return grant
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Budget grant projection does not match its payload.",
            ) from exc

    def _decode_reservation(self, row: Any) -> BudgetReservation:
        try:
            reservation = BudgetReservation.model_validate(self._decode_payload(row))
            if (
                reservation.reservation_id != str(row["reservation_id"])
                or reservation.account_id != str(row["account_id"])
                or reservation.grant_id != str(row["grant_id"])
                or reservation.run_id != str(row["run_id"])
                or reservation.operation_fingerprint
                != str(row["operation_fingerprint"])
                or reservation.status.value != str(row["status"])
            ):
                raise ValueError("budget reservation projection mismatch")
            return reservation
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Budget reservation projection does not match its payload.",
            ) from exc

    def _decode_candidate(self, row: Any) -> ResponsibilityMigrationCandidate:
        return ResponsibilityMigrationCandidate.model_validate(self._decode_payload(row))

    def _decode_conflict(self, row: Any) -> ResponsibilityConflict:
        return ResponsibilityConflict.model_validate(self._decode_payload(row))

    def _decode_command_receipt(self, row: Any) -> ResponsibilityCommandReceipt:
        return ResponsibilityCommandReceipt.model_validate(
            self._decode_payload(
                row,
                codec_column="receipt_codec",
                payload_column="receipt_payload",
                hash_column="receipt_sha256",
            )
        )

    def _decode_renewal(
        self, row: Any
    ) -> tuple[BudgetRenewalRequest, BudgetRenewalDecision]:
        try:
            request = BudgetRenewalRequest.model_validate(
                self._decode_payload(
                    row,
                    codec_column="request_codec",
                    payload_column="request_payload",
                    hash_column="request_sha256",
                )
            )
            decision = BudgetRenewalDecision.model_validate(
                self._decode_payload(
                    row,
                    codec_column="decision_codec",
                    payload_column="decision_payload",
                    hash_column="decision_sha256",
                )
            )
            if (
                request.renewal_id != str(row["renewal_id"])
                or request.account_id != str(row["account_id"])
                or request.run_id != str(row["run_id"])
                or decision.renewal_id != request.renewal_id
                or decision.outcome.value != str(row["outcome"])
            ):
                raise ValueError("budget renewal projection mismatch")
            return request, decision
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Budget renewal projection does not match its payload.",
            ) from exc

    def _decode_adoption(self, row: Any) -> BudgetAdoptionReceipt:
        try:
            adoption = BudgetAdoptionReceipt.model_validate(self._decode_payload(row))
            if (
                adoption.adoption_id != str(row["adoption_id"])
                or adoption.run_id != str(row["run_id"])
                or adoption.source_account_id != str(row["source_account_id"])
                or adoption.responsibility_id != str(row["responsibility_id"])
                or adoption.target_account_id != str(row["target_account_id"])
            ):
                raise ValueError("budget adoption projection mismatch")
            return adoption
        except Exception as exc:
            if isinstance(exc, HubRuntimeError) and exc.code == HUB_RESPONSIBILITY_CORRUPTED:
                raise
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Budget adoption projection does not match its payload.",
            ) from exc

    def _snapshot_at_revision(
        self,
        connection: Any,
        responsibility_id: ResponsibilityId,
        revision: int | None,
    ) -> ResponsibilitySnapshot:
        if revision is None:
            return self._require_snapshot(connection, responsibility_id)
        row = connection.execute(
            """
            SELECT * FROM responsibility_revisions
            WHERE responsibility_id = ? AND revision = ?
            """,
            (responsibility_id, revision),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "The command's responsibility revision is missing.",
            )
        return self._decode_revision(row).snapshot

    @staticmethod
    def _result_reference(receipt: ResponsibilityCommandReceipt) -> StableObjectReference:
        if receipt.result_reference is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility command receipt has no result reference.",
            )
        return receipt.result_reference

    def _duplicate_snapshot(
        self, connection: Any, receipt: ResponsibilityCommandReceipt
    ) -> ResponsibilitySnapshot:
        if receipt.responsibility_id is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Responsibility command receipt has no owner.",
            )
        return self._snapshot_at_revision(
            connection,
            receipt.responsibility_id,
            receipt.new_revision,
        )

    def _duplicate_checkpoint(
        self, connection: Any, receipt: ResponsibilityCommandReceipt
    ) -> tuple[ResponsibilitySnapshot, ResponsibilityCheckpoint]:
        reference = self._result_reference(receipt)
        checkpoint = self._require_checkpoint(connection, reference.reference_id)
        snapshot = self._duplicate_snapshot(connection, receipt)
        return snapshot, checkpoint

    def _duplicate_wait(
        self, connection: Any, receipt: ResponsibilityCommandReceipt
    ) -> tuple[ResponsibilitySnapshot, ResponsibilityWait]:
        reference = self._result_reference(receipt)
        wait = self._require_wait(connection, reference.reference_id)
        snapshot = self._duplicate_snapshot(connection, receipt)
        return snapshot, wait

    def _duplicate_run_link(
        self, connection: Any, receipt: ResponsibilityCommandReceipt
    ) -> tuple[ResponsibilitySnapshot, BudgetGrant]:
        reference = self._result_reference(receipt)
        row = connection.execute(
            "SELECT * FROM responsibility_run_links WHERE run_id = ?",
            (reference.reference_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "The command's Run link is missing.",
            )
        link = self._decode_run_link(row)
        grant = self._require_grant(connection, link.grant_id)
        return self._duplicate_snapshot(connection, receipt), grant

    def _duplicate_budget_account(
        self, connection: Any, receipt: ResponsibilityCommandReceipt
    ) -> tuple[BudgetAccountSnapshot, BudgetGrant | None]:
        reference = self._result_reference(receipt)
        account = self._require_account(connection, reference.reference_id)
        row = connection.execute(
            """
            SELECT * FROM responsibility_budget_grants
            WHERE account_id = ? ORDER BY created_at, grant_id LIMIT 1
            """,
            (account.account_id,),
        ).fetchone()
        return account, (self._decode_grant(row) if row is not None else None)

    def _duplicate_reservation(
        self, connection: Any, receipt: ResponsibilityCommandReceipt
    ) -> tuple[BudgetAccountSnapshot, BudgetReservation]:
        reference = self._result_reference(receipt)
        reservation = self._require_reservation(connection, reference.reference_id)
        account = self._require_account(connection, reservation.account_id)
        return account, reservation

    def _duplicate_renewal(
        self, connection: Any, receipt: ResponsibilityCommandReceipt
    ) -> tuple[BudgetAccountSnapshot, BudgetGrant | None, BudgetRenewalDecision]:
        reference = self._result_reference(receipt)
        row = connection.execute(
            "SELECT * FROM responsibility_budget_renewals WHERE renewal_id = ?",
            (reference.reference_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "The command's renewal decision is missing.",
            )
        request, decision = self._decode_renewal(row)
        account = self._require_account(connection, request.account_id)
        grant_row = connection.execute(
            "SELECT * FROM responsibility_budget_grants WHERE renewal_id = ?",
            (request.renewal_id,),
        ).fetchone()
        grant = self._decode_grant(grant_row) if grant_row is not None else None
        return account, grant, decision

    def _duplicate_adoption(
        self, connection: Any, receipt: ResponsibilityCommandReceipt
    ) -> tuple[BudgetAccountSnapshot, BudgetAdoptionReceipt]:
        reference = self._result_reference(receipt)
        row = connection.execute(
            "SELECT * FROM responsibility_budget_adoptions WHERE adoption_id = ?",
            (reference.reference_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "The command's budget adoption receipt is missing.",
            )
        adoption = self._decode_adoption(row)
        account = self._require_account(connection, adoption.target_account_id)
        return account, adoption

    def _duplicate_candidate(
        self, connection: Any, receipt: ResponsibilityCommandReceipt
    ) -> ResponsibilityMigrationCandidate:
        reference = self._result_reference(receipt)
        return self._require_candidate(connection, reference.reference_id)

    def _validate_summary_bounds(self, *values: str) -> None:
        if any(len(value) > self._config.max_summary_chars for value in values):
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_PAYLOAD_TOO_LARGE,
                "Responsibility summary exceeds the configured limit.",
            )

    def _validate_checkpoint_bounds(
        self,
        *,
        summary: str,
        progress: tuple[str, ...],
        criterion_progress: tuple[CriterionProgress, ...],
        evidence_references: tuple[EvidenceReference, ...],
        open_questions: tuple[str, ...],
        next_steps: tuple[str, ...],
        operation_fingerprints: tuple[str, ...],
        effects: tuple[EffectReference, ...] | None,
    ) -> None:
        self._validate_summary_bounds(summary)
        for name, values in (
            ("progress", progress),
            ("criterion_progress", criterion_progress),
            ("open_questions", open_questions),
            ("next_steps", next_steps),
            ("operation_fingerprints", operation_fingerprints),
        ):
            if len(values) > self._config.max_checkpoint_items:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_PAYLOAD_TOO_LARGE,
                    f"Checkpoint {name} exceeds the configured item limit.",
                )
        if len(evidence_references) > self._config.max_evidence_references:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_PAYLOAD_TOO_LARGE,
                "Checkpoint evidence exceeds the configured reference limit.",
            )
        if effects is not None and len(effects) > self._config.max_effect_references:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_PAYLOAD_TOO_LARGE,
                "Checkpoint effects exceed the configured reference limit.",
            )

    @staticmethod
    def _merge_effects(
        current: tuple[EffectReference, ...],
        updates: tuple[EffectReference, ...] | None,
    ) -> tuple[EffectReference, ...]:
        if updates is None:
            return current
        merged = {item.effect.identity(): item for item in current}
        order = [item.effect.identity() for item in current]
        for update in updates:
            identity = update.effect.identity()
            previous = merged.get(identity)
            if previous is None:
                merged[identity] = update
                order.append(identity)
                continue
            if update.observed_at < previous.observed_at:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Effect observations cannot move backwards.",
                )
            if previous.state == EffectState.CLOSED and update != previous:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "A closed effect cannot be reopened or rewritten.",
                )
            if previous.state == update.state:
                if (
                    previous.observation_reference
                    == update.observation_reference
                ):
                    continue
                if update.observation_reference is None:
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_INVALID_TRANSITION,
                        "Effect observation evidence cannot be removed.",
                    )
                merged[identity] = update
                continue
            if (
                previous.state != update.state
                and (
                    update.observation_reference is None
                    or update.observation_reference
                    == previous.observation_reference
                )
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_INVALID_TRANSITION,
                    "Changing an effect state requires new observation evidence.",
                )
            merged[identity] = update
        return tuple(merged[identity] for identity in order)

    def _checkpoint_progress_facts(
        self,
        connection: Any,
        snapshot: ResponsibilitySnapshot,
        *,
        run_id: RunId | None,
        criterion_progress: tuple[CriterionProgress, ...],
        evidence_references: tuple[EvidenceReference, ...],
        effect_updates: tuple[EffectReference, ...],
        effective_effects: tuple[EffectReference, ...],
    ) -> tuple[tuple[str, str, str], ...]:
        facts: dict[str, tuple[str, str, str]] = {}

        def add_fact(kind: str, payload: Any) -> None:
            fact_kind, fact_hash, fact_payload = _progress_fact(kind, payload)
            existing = facts.get(fact_hash)
            fact = (fact_kind, fact_hash, fact_payload)
            if existing is not None and existing != fact:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Observable progress fact hash collision detected.",
                )
            facts[fact_hash] = fact

        for item in criterion_progress:
            for reference in item.evidence_references:
                add_fact(
                    "criterion_evidence",
                    {
                        "criterion_id": item.criterion_id,
                        "evidence": reference.model_dump(mode="json"),
                    },
                )
        for reference in evidence_references:
            add_fact("evidence", reference.model_dump(mode="json"))

        effective_by_identity = {
            item.effect.identity(): item for item in effective_effects
        }
        for update in effect_updates:
            effective = effective_by_identity[update.effect.identity()]
            if effective.observation_reference is None:
                continue
            add_fact(
                "effect_observation",
                {
                    "effect": effective.effect.model_dump(mode="json"),
                    "state": effective.state.value,
                    "observation": effective.observation_reference.model_dump(
                        mode="json"
                    ),
                },
            )

        if run_id is not None:
            rows = connection.execute(
                """
                SELECT * FROM responsibility_budget_reservations
                WHERE account_id = ? AND run_id = ? AND status = ?
                ORDER BY operation_fingerprint, reservation_id
                """,
                (
                    snapshot.budget_account_id,
                    run_id,
                    BudgetReservationState.SETTLED.value,
                ),
            ).fetchall()
            for row in rows:
                reservation = self._decode_reservation(row)
                if not any(amount > 0 for amount in reservation.actual.values()):
                    continue
                add_fact(
                    "settled_operation",
                    {
                        "operation_fingerprint": reservation.operation_fingerprint,
                        "actual": reservation.actual,
                    },
                )
        return tuple(facts[key] for key in sorted(facts))

    def _record_progress_facts(
        self,
        connection: Any,
        snapshot: ResponsibilitySnapshot,
        *,
        checkpoint_id: str,
        facts: tuple[tuple[str, str, str], ...],
        timestamp: datetime,
    ) -> None:
        baseline_state = connection.execute(
            """
            SELECT manifest.state
            FROM responsibility_progress_baselines AS baseline
            LEFT JOIN responsibility_progress_baseline_manifests AS manifest
              ON manifest.responsibility_id = baseline.responsibility_id
            WHERE baseline.responsibility_id = ?
            """,
            (snapshot.responsibility_id,),
        ).fetchone()
        if baseline_state is not None and baseline_state["state"] != "ready":
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_CORRUPTED,
                "Legacy progress facts are not ready for mutation.",
            )
        for fact_kind, fact_hash, fact_payload in facts:
            row = connection.execute(
                """
                SELECT fact_kind, fact_payload
                FROM responsibility_progress_facts
                WHERE responsibility_id = ? AND goal_revision = ? AND fact_hash = ?
                """,
                (
                    snapshot.responsibility_id,
                    snapshot.goal_revision,
                    fact_hash,
                ),
            ).fetchone()
            if row is not None:
                if (
                    str(row["fact_kind"]) != fact_kind
                    or str(row["fact_payload"]) != fact_payload
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_CORRUPTED,
                        "Stored observable progress fact does not match its hash.",
                    )
                continue
            baseline_row = connection.execute(
                """
                SELECT fact_kind, fact_payload
                FROM responsibility_progress_baseline_facts
                WHERE responsibility_id = ? AND fact_hash = ?
                """,
                (snapshot.responsibility_id, fact_hash),
            ).fetchone()
            if baseline_row is not None:
                if (
                    str(baseline_row["fact_kind"]) != fact_kind
                    or str(baseline_row["fact_payload"]) != fact_payload
                ):
                    raise HubRuntimeError(
                        HUB_RESPONSIBILITY_CORRUPTED,
                        "Legacy observable progress fact does not match its hash.",
                    )
                continue
            connection.execute(
                """
                INSERT INTO responsibility_progress_facts(
                    responsibility_id, goal_revision, fact_hash, fact_kind,
                    fact_payload, first_checkpoint_id, created_at
                ) VALUES(?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    snapshot.responsibility_id,
                    snapshot.goal_revision,
                    fact_hash,
                    fact_kind,
                    fact_payload,
                    checkpoint_id,
                    timestamp.isoformat(),
                ),
            )

    @staticmethod
    def _insert_baseline_progress_fact(
        connection: Any,
        responsibility_id: ResponsibilityId,
        fact: tuple[str, str, str],
    ) -> None:
        fact_kind, fact_hash, fact_payload = fact
        existing = connection.execute(
            """
            SELECT fact_kind, fact_payload
            FROM responsibility_progress_baseline_facts
            WHERE responsibility_id = ? AND fact_hash = ?
            """,
            (responsibility_id, fact_hash),
        ).fetchone()
        if existing is not None:
            if (
                str(existing["fact_kind"]) != fact_kind
                or str(existing["fact_payload"]) != fact_payload
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_CORRUPTED,
                    "Legacy observable progress fact hash collision detected.",
                )
            return
        connection.execute(
            """
            INSERT INTO responsibility_progress_baseline_facts(
                responsibility_id, fact_hash, fact_kind, fact_payload
            ) VALUES(?, ?, ?, ?)
            """,
            (responsibility_id, fact_hash, fact_kind, fact_payload),
        )

    @staticmethod
    def _baseline_progress_fact_manifest(
        connection: Any,
        responsibility_id: ResponsibilityId,
    ) -> tuple[int, str]:
        cursor = connection.execute(
            """
            SELECT fact_hash
            FROM responsibility_progress_baseline_facts
            WHERE responsibility_id = ? ORDER BY fact_hash
            """,
            (responsibility_id,),
        )
        fact_count = 0
        try:
            def hashes() -> Iterable[str]:
                nonlocal fact_count
                while rows := cursor.fetchmany(128):
                    for row in rows:
                        fact_count += 1
                        yield str(row["fact_hash"])

            signature = _progress_fact_signature(responsibility_id, hashes())
        finally:
            cursor.close()
        return fact_count, signature

    @staticmethod
    def _responsibility_progress_signature(
        connection: Any,
        responsibility_id: ResponsibilityId,
    ) -> str:
        baseline_cursor = connection.execute(
            """
            SELECT progress_signature
            FROM responsibility_progress_baselines
            WHERE responsibility_id = ?
            """,
            (responsibility_id,),
        )
        try:
            baseline_row = baseline_cursor.fetchone()
            baseline_signature = (
                str(baseline_row["progress_signature"])
                if baseline_row is not None
                else None
            )
        finally:
            baseline_cursor.close()
        cursor = connection.execute(
            """
            SELECT DISTINCT fact_hash FROM responsibility_progress_facts
            WHERE responsibility_id = ?
            ORDER BY fact_hash
            """,
            (responsibility_id,),
        )
        try:
            def hashes() -> Iterable[str]:
                while rows := cursor.fetchmany(128):
                    yield from (str(row["fact_hash"]) for row in rows)

            return _progress_fact_signature(
                responsibility_id,
                hashes(),
                baseline_signature=baseline_signature,
            )
        finally:
            cursor.close()

    @staticmethod
    def _normalize_budget_vector(
        value: Mapping[Any, int],
        *,
        allow_empty: bool,
        allow_zero: bool,
        field_name: str,
    ) -> BudgetVector:
        normalized: BudgetVector = {}
        for raw_dimension, amount in value.items():
            dimension = (
                raw_dimension
                if isinstance(raw_dimension, BudgetDimension)
                else BudgetDimension(raw_dimension)
            )
            if dimension in normalized:
                raise ValueError(f"{field_name} contains a duplicate dimension")
            normalized[dimension] = amount
        if not normalized and allow_empty:
            return {}
        return validate_budget_vector(
            normalized,
            allow_zero=allow_zero,
            field_name=field_name,
        )

    def _initial_grant_vector(self) -> BudgetVector:
        return {
            BudgetDimension(dimension): amount
            for dimension, amount in self._config.initial_grant().items()
            if amount > 0
        }

    @staticmethod
    def _vector_contains(
        available: Mapping[BudgetDimension, int],
        requested: Mapping[BudgetDimension, int],
    ) -> bool:
        return all(available.get(dimension, 0) >= amount for dimension, amount in requested.items())

    @staticmethod
    def _account_available(account: BudgetAccountSnapshot) -> BudgetVector:
        available: BudgetVector = {}
        for dimension, granted in account.granted.items():
            remaining = (
                granted
                - account.reserved.get(dimension, 0)
                - account.consumed.get(dimension, 0)
            )
            if remaining > 0:
                available[dimension] = remaining
        return available

    def _grant_available(self, connection: Any, grant: BudgetGrant) -> BudgetVector:
        rows = connection.execute(
            """
            SELECT * FROM responsibility_budget_reservations
            WHERE grant_id = ?
            """,
            (grant.grant_id,),
        ).fetchall()
        return self._remaining_grant(grant, (self._decode_reservation(row) for row in rows))

    @staticmethod
    def _remaining_grant(grant: BudgetGrant, reservations: Iterable[BudgetReservation]) -> BudgetVector:
        used: BudgetVector = {}
        for reservation in reservations:
            if reservation.status in {
                BudgetReservationState.RESERVED,
                BudgetReservationState.UNCERTAIN,
            }:
                used = _add_vectors(used, reservation.requested)
            elif reservation.status == BudgetReservationState.SETTLED:
                used = _add_vectors(used, reservation.actual)
        available: BudgetVector = {}
        for dimension, amount in grant.amounts.items():
            remaining = amount - used.get(dimension, 0)
            if remaining > 0:
                available[dimension] = remaining
        return available

    @staticmethod
    def _clip_grant(
        account: BudgetAccountSnapshot,
        requested: Mapping[BudgetDimension, int],
    ) -> BudgetVector:
        approved: BudgetVector = {}
        for dimension, amount in requested.items():
            if amount <= 0:
                continue
            hard_limit = account.hard_limits.get(dimension)
            if hard_limit is None:
                allowed = amount
            else:
                allowed = min(
                    amount,
                    max(0, hard_limit - account.granted.get(dimension, 0)),
                )
            if allowed > 0:
                approved[dimension] = allowed
        return approved

    @staticmethod
    def _grant_account(
        account: BudgetAccountSnapshot,
        amounts: Mapping[BudgetDimension, int],
        timestamp: datetime,
    ) -> BudgetAccountSnapshot:
        granted = _add_vectors(account.granted, amounts)
        return BudgetAccountSnapshot.model_validate(
            account.model_copy(
                update={
                    "revision": account.revision + 1,
                    "granted": granted,
                    "overrun": SQLiteResponsibilityRepository._budget_overrun(
                        granted,
                        account.reserved,
                        account.consumed,
                    ),
                    "updated_at": timestamp,
                }
            ).model_dump(mode="json")
        )

    @staticmethod
    def _update_account_vectors(
        account: BudgetAccountSnapshot,
        *,
        reserved: BudgetVector,
        consumed: BudgetVector,
        timestamp: datetime,
    ) -> BudgetAccountSnapshot:
        return BudgetAccountSnapshot.model_validate(
            account.model_copy(
                update={
                    "revision": account.revision + 1,
                    "reserved": reserved,
                    "consumed": consumed,
                    "overrun": SQLiteResponsibilityRepository._budget_overrun(
                        account.granted,
                        reserved,
                        consumed,
                    ),
                    "updated_at": timestamp,
                }
            ).model_dump(mode="json")
        )

    @staticmethod
    def _budget_overrun(
        granted: Mapping[BudgetDimension, int],
        reserved: Mapping[BudgetDimension, int],
        consumed: Mapping[BudgetDimension, int],
    ) -> BudgetVector:
        overrun: BudgetVector = {}
        for dimension in set(granted) | set(reserved) | set(consumed):
            amount = (
                reserved.get(dimension, 0)
                + consumed.get(dimension, 0)
                - granted.get(dimension, 0)
            )
            if amount > 0:
                overrun[dimension] = amount
        return overrun

    def _finish_reservation(
        self,
        reservation_id: BudgetReservationId,
        *,
        producer_id: str,
        idempotency_key: str,
        operation: str,
        target: BudgetReservationState,
        actual: BudgetVector,
        allowed_sources: set[BudgetReservationState],
        reconciliation_reference: EvidenceReference | None,
    ) -> BudgetMutationResult:
        command_payload = {
            "reservation_id": reservation_id,
            "target": target.value,
            "actual": _as_json(actual),
            "reconciliation_reference": _as_json(reconciliation_reference),
        }

        def mutate(connection: Any, command_hash: str) -> tuple[Any, Any]:
            reservation = self._require_reservation(connection, reservation_id)
            account = self._require_account(connection, reservation.account_id)
            if reservation.status == target:
                if (
                    (target != BudgetReservationState.SETTLED or reservation.actual == actual)
                    and reservation.reconciliation_reference
                    == reconciliation_reference
                ):
                    receipt = self._receipt(
                        producer_id=producer_id,
                        idempotency_key=idempotency_key,
                        command_hash=command_hash,
                        operation=operation,
                        responsibility_id=self._account_responsibility_id(account),
                        previous_revision=account.revision,
                        new_revision=account.revision,
                        result_kind="budget_reservation",
                        result_id=reservation_id,
                        result_version=target.value,
                    )
                    return (account, reservation), receipt
            if reservation.status not in allowed_sources:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "The budget reservation is already closed differently.",
                )
            if target == BudgetReservationState.SETTLED:
                consumed = _add_vectors(account.consumed, actual)
            else:
                consumed = account.consumed
            reserved = _subtract_vectors(account.reserved, reservation.requested)
            timestamp = utc_now()
            updated_account = self._update_account_vectors(
                account,
                reserved=reserved,
                consumed=consumed,
                timestamp=timestamp,
            )
            updated_reservation = BudgetReservation.model_validate(
                reservation.model_copy(
                    update={
                        "status": target,
                        "actual": actual if target == BudgetReservationState.SETTLED else {},
                        "reconciliation_reference": reconciliation_reference,
                        "updated_at": timestamp,
                    }
                ).model_dump(mode="json")
            )
            self._write_account(connection, account, updated_account)
            self._write_reservation(connection, reservation, updated_reservation)
            receipt = self._receipt(
                producer_id=producer_id,
                idempotency_key=idempotency_key,
                command_hash=command_hash,
                operation=operation,
                responsibility_id=self._account_responsibility_id(account),
                previous_revision=account.revision,
                new_revision=updated_account.revision,
                result_kind="budget_reservation",
                result_id=reservation_id,
                result_version=target.value,
            )
            if target == BudgetReservationState.SETTLED:
                self._insert_ledger(
                    connection,
                    account_id=account.account_id,
                    run_id=reservation.run_id,
                    reservation_id=reservation_id,
                    entry_kind="settle",
                    amounts=actual,
                    command_id=receipt.command_id,
                    created_at=timestamp,
                )
                released = {
                    dimension: amount - actual.get(dimension, 0)
                    for dimension, amount in reservation.requested.items()
                    if amount - actual.get(dimension, 0) > 0
                }
                self._insert_ledger(
                    connection,
                    account_id=account.account_id,
                    run_id=reservation.run_id,
                    reservation_id=reservation_id,
                    entry_kind="release_unused",
                    amounts=released,
                    command_id=receipt.command_id,
                    created_at=timestamp,
                )
                overrun = {
                    dimension: amount - reservation.requested.get(dimension, 0)
                    for dimension, amount in actual.items()
                    if amount > reservation.requested.get(dimension, 0)
                }
                self._insert_ledger(
                    connection,
                    account_id=account.account_id,
                    run_id=reservation.run_id,
                    reservation_id=reservation_id,
                    entry_kind="overrun",
                    amounts=overrun,
                    command_id=receipt.command_id,
                    created_at=timestamp,
                )
            else:
                self._insert_ledger(
                    connection,
                    account_id=account.account_id,
                    run_id=reservation.run_id,
                    reservation_id=reservation_id,
                    entry_kind="release",
                    amounts=reservation.requested,
                    command_id=receipt.command_id,
                    created_at=timestamp,
                )
            return (updated_account, updated_reservation), receipt

        value, receipt, duplicate = self._execute_command(
            producer_id=producer_id,
            idempotency_key=idempotency_key,
            operation=operation,
            payload=command_payload,
            mutate=mutate,
            duplicate_loader=self._duplicate_reservation,
        )
        account, reservation = value
        return BudgetMutationResult(
            account=account,
            reservation=reservation,
            receipt=receipt,
            duplicate=duplicate,
        )

    @staticmethod
    def _account_responsibility_id(
        account: BudgetAccountSnapshot,
    ) -> ResponsibilityId | None:
        return (
            account.owner_id
            if account.owner_kind == BudgetOwnerKind.RESPONSIBILITY
            else None
        )

    def _validate_renewal_owner(
        self,
        connection: Any,
        account: BudgetAccountSnapshot,
        request: BudgetRenewalRequest,
    ) -> None:
        self._validate_budget_run_usage(
            connection,
            account,
            request.run_id,
            allow_overrun=True,
        )
        if connection.execute(
            """
            SELECT 1 FROM responsibility_budget_grants
            WHERE account_id = ? AND run_id = ?
            """,
            (account.account_id, request.run_id),
        ).fetchone() is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                "The renewal Run has no grant from this account.",
            )
        if account.owner_kind == BudgetOwnerKind.RUN:
            if connection.execute(
                """
                SELECT 1 FROM responsibility_budget_adoptions
                WHERE source_account_id = ?
                """,
                (account.account_id,),
            ).fetchone() is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "An adopted standalone Run account cannot receive renewal.",
                )
            if account.owner_id != request.run_id or request.checkpoint_id is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "Standalone Run renewal has an invalid owner or checkpoint.",
                )
            if request.progress_signature != self._budget_progress_signature(
                connection,
                account,
                request.run_id,
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "Standalone Run renewal must use the host progress signature.",
                )
            return
        snapshot = self._require_snapshot(connection, account.owner_id)
        if snapshot.active_run_id != request.run_id or request.checkpoint_id is None:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                "Responsibility renewal must belong to its active Run and checkpoint.",
            )
        checkpoint = self._require_checkpoint(connection, request.checkpoint_id)
        if (
            checkpoint.responsibility_id != snapshot.responsibility_id
            or checkpoint.checkpoint_id != snapshot.latest_checkpoint_id
            or checkpoint.sequence != snapshot.checkpoint_sequence
            or checkpoint.goal_revision != snapshot.goal_revision
            or checkpoint.run_id != request.run_id
            or checkpoint.progress_signature != request.progress_signature
        ):
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                "Responsibility renewal must use the latest progress signature.",
            )

    def _budget_progress_signature(
        self,
        connection: Any,
        account: BudgetAccountSnapshot,
        run_id: RunId,
    ) -> str:
        if account.owner_kind == BudgetOwnerKind.RESPONSIBILITY:
            snapshot = self._require_snapshot(connection, account.owner_id)
            if snapshot.active_run_id != run_id:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "Responsibility progress belongs to another active Run.",
                )
            if snapshot.latest_checkpoint_id is None:
                return _canonical_hash(
                    {
                        "account_id": account.account_id,
                        "run_id": run_id,
                        "goal_revision": snapshot.goal_revision,
                        "checkpoint": None,
                    }
                )
            checkpoint = self._require_checkpoint(
                connection,
                snapshot.latest_checkpoint_id,
            )
            if (
                checkpoint.responsibility_id != snapshot.responsibility_id
                or checkpoint.sequence != snapshot.checkpoint_sequence
                or checkpoint.goal_revision != snapshot.goal_revision
                or checkpoint.run_id != run_id
            ):
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "Responsibility progress must come from the current Run and goal.",
                )
            return checkpoint.progress_signature
        rows = connection.execute(
            """
            SELECT * FROM responsibility_budget_reservations
            WHERE account_id = ? AND run_id = ? AND status = ?
            ORDER BY operation_fingerprint, reservation_id
            """,
            (
                account.account_id,
                run_id,
                BudgetReservationState.SETTLED.value,
            ),
        ).fetchall()
        settled = [self._decode_reservation(row) for row in rows]
        return _canonical_hash(
            {
                "account_id": account.account_id,
                "run_id": run_id,
                "consumed": _as_json(account.consumed),
                "settled_operations": [
                    {
                        "fingerprint": item.operation_fingerprint,
                        "actual": _as_json(item.actual),
                    }
                    for item in settled
                ],
            }
        )

    def _validate_budget_run_usage(
        self,
        connection: Any,
        account: BudgetAccountSnapshot,
        run_id: RunId,
        *,
        allow_overrun: bool = False,
    ) -> None:
        if account.overrun and not allow_overrun:
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_BUDGET_EXHAUSTED,
                "Budget overrun fused further operations pending review.",
            )
        run_row = connection.execute(
            "SELECT status FROM runs WHERE run_id = ?",
            (run_id,),
        ).fetchone()
        if run_row is None or str(run_row["status"]) != "running":
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                "Budget may be consumed only by its currently running Run.",
            )
        if account.owner_kind == BudgetOwnerKind.RUN:
            if account.owner_id != run_id:
                self._validate_managed_budget_lineage(connection, run_id, account.owner_id)
            if connection.execute(
                "SELECT 1 FROM responsibility_run_links WHERE run_id = ?",
                (run_id,),
            ).fetchone() is not None:
                raise HubRuntimeError(
                    HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                    "A responsibility-linked Run cannot consume a standalone budget.",
                )
            return
        snapshot = self._require_snapshot(connection, account.owner_id)
        link = connection.execute(
            """
            SELECT responsibility_id FROM responsibility_run_links
            WHERE run_id = ?
            """,
            (run_id,),
        ).fetchone()
        if (
            snapshot.status != ResponsibilityStatus.ACTIVE
            or snapshot.active_run_id != run_id
            or link is None
            or str(link["responsibility_id"]) != snapshot.responsibility_id
            or connection.execute(
                "SELECT 1 FROM responsibility_run_closures WHERE run_id = ?",
                (run_id,),
            ).fetchone()
            is not None
        ):
            raise HubRuntimeError(
                HUB_RESPONSIBILITY_BUDGET_CONFLICT,
                "The responsibility budget is not owned by an active Run.",
            )

    def _validate_managed_budget_lineage(self, connection: Any, run_id: RunId, owner_run_id: RunId) -> None:
        current_id = run_id
        seen: set[str] = set()
        while current_id != owner_run_id:
            if current_id in seen or len(seen) >= 64:
                raise HubRuntimeError(HUB_RESPONSIBILITY_BUDGET_CONFLICT, "Managed budget lineage is cyclic or too deep.")
            seen.add(current_id)
            child_row = connection.execute("SELECT * FROM runs WHERE run_id = ?", (current_id,)).fetchone()
            if child_row is None or str(child_row["status"]) not in {"running", "queued"}:
                raise HubRuntimeError(HUB_RESPONSIBILITY_BUDGET_CONFLICT, "Managed budget child is unavailable.")
            if current_id == run_id and (
                str(child_row["status"]) != "running" or child_row["lease_generation"] is None
            ):
                raise HubRuntimeError(HUB_RESPONSIBILITY_BUDGET_CONFLICT, "Managed budget requires an actual running child generation.")
            child_payload = self._decode_payload(child_row)
            raw_binding = child_payload.get("managed_child_binding")
            if raw_binding is None:
                raise HubRuntimeError(HUB_RESPONSIBILITY_BUDGET_CONFLICT, "Managed budget has no durable child admission.")
            binding = ManagedChildBinding.model_validate(raw_binding)
            parent_row = connection.execute("SELECT * FROM runs WHERE run_id = ?", (binding.parent_run_id,)).fetchone()
            if parent_row is None or str(parent_row["status"]) not in {"queued", "running"}:
                raise HubRuntimeError(HUB_RESPONSIBILITY_BUDGET_CONFLICT, "Managed budget parent is terminal or unavailable.")
            parent_payload = self._decode_payload(parent_row)
            if (
                binding.budget_owner_run_id != owner_run_id
                or current_id not in parent_payload.get("managed_child_run_ids", ())
                or any(child_payload["root_event"][field] != parent_payload["root_event"][field]
                       for field in ("actor", "source", "session", "execution"))
            ):
                raise HubRuntimeError(HUB_RESPONSIBILITY_BUDGET_CONFLICT, "Managed budget does not match its exact original parent.")
            current_id = binding.parent_run_id
        owner = connection.execute("SELECT status FROM runs WHERE run_id = ?", (owner_run_id,)).fetchone()
        if owner is None or str(owner["status"]) not in {"running", "queued"}:
            raise HubRuntimeError(HUB_RESPONSIBILITY_BUDGET_CONFLICT, "The original budget owner is terminal or unavailable.")

    def _latest_renewal_request(
        self, connection: Any, account_id: BudgetAccountId
    ) -> BudgetRenewalRequest | None:
        row = connection.execute(
            """
            SELECT * FROM responsibility_budget_renewals
            WHERE account_id = ? ORDER BY decided_at DESC, renewal_id DESC LIMIT 1
            """,
            (account_id,),
        ).fetchone()
        return self._decode_renewal(row)[0] if row is not None else None

    def _account_has_uncertain(
        self, connection: Any, account_id: BudgetAccountId
    ) -> bool:
        return connection.execute(
            """
            SELECT 1 FROM responsibility_budget_reservations
            WHERE account_id = ? AND status = ? LIMIT 1
            """,
            (account_id, BudgetReservationState.UNCERTAIN.value),
        ).fetchone() is not None

    def _account_has_uncertain_effect(
        self,
        connection: Any,
        account: BudgetAccountSnapshot,
    ) -> bool:
        if account.owner_kind != BudgetOwnerKind.RESPONSIBILITY:
            return False
        snapshot = self._require_snapshot(connection, account.owner_id)
        return any(
            effect.state == EffectState.UNCERTAIN for effect in snapshot.effects
        )

    def _run_is_live(self, run_id: RunId) -> bool:
        row = self._database.read_one(
            "SELECT status FROM runs WHERE run_id = ?", (run_id,)
        )
        return row is not None and str(row["status"]) in {
            "queued",
            "running",
            "waiting_for_input",
            "waiting_for_confirmation",
        }

    def _bounded_page_size(self, requested: int | None) -> int:
        if requested is None:
            return self._config.default_page_size
        if isinstance(requested, bool) or requested < 1:
            raise ValueError("page size must be positive")
        return min(requested, self._config.max_page_size)

    @staticmethod
    def _damage_descriptor(
        row: Any, exc: Exception
    ) -> ResponsibilityDamageDescriptor:
        code = (
            exc.code
            if isinstance(exc, HubRuntimeError)
            else HUB_RESPONSIBILITY_CORRUPTED
        )
        try:
            raw_hash_value = row["payload_sha256"]
        except Exception:
            raw_hash_value = None
        raw_hash = str(raw_hash_value) if raw_hash_value is not None else ""
        try:
            raw_revision = row["revision"]
            revision = int(raw_revision) if raw_revision is not None else None
        except (KeyError, IndexError, TypeError, ValueError):
            revision = None
        try:
            raw_responsibility_id = row["responsibility_id"]
        except Exception:
            raw_responsibility_id = None
        responsibility_id = str(raw_responsibility_id or "damaged-record")[:128]
        try:
            raw_status = row["status"]
        except Exception:
            raw_status = None
        return ResponsibilityDamageDescriptor(
            responsibility_id=responsibility_id,
            status_hint=(
                str(raw_status)[:64] if raw_status is not None else None
            ),
            revision_hint=revision if revision is not None and revision >= 0 else None,
            expected_payload_hash=(
                raw_hash
                if len(raw_hash) == 64
                and all(character in "0123456789abcdef" for character in raw_hash)
                else None
            ),
            error_code=code,
            error_summary="Stored responsibility state could not be decoded.",
        )
