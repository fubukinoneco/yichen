from __future__ import annotations

import threading
from copy import deepcopy
from dataclasses import dataclass
from datetime import datetime
from typing import Protocol

from ..contracts import (
    CapabilityInvocationGrant,
    RunId,
    ToolCallId,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
    canonical_json_hash,
)
from ..errors import (
    HUB_CAPABILITY_EXECUTION_IN_PROGRESS,
    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
    HubRuntimeError,
)
from ..tool_failure_diagnostics import failure_output
from .execution_evidence import (
    ToolEffectReceipt,
    ToolEffectStage,
    ToolEvidenceProjection,
    ToolEvidenceTier,
    ToolExecutionCallerBinding,
    ToolResultDeliveryReceipt,
    build_safe_t0,
    render_projection,
)


class ToolExecutionRepository(Protocol):
    def lookup(
        self,
        request: ToolExecutionRequest,
    ) -> ToolExecutionResult | None:
        ...

    def lookup_by_identity(
        self,
        run_id: RunId,
        tool_call_id: ToolCallId,
    ) -> ToolExecutionResult | None:
        """Read a prior execution without rebuilding its catalog fingerprint."""
        ...

    def reserve(
        self,
        request: ToolExecutionRequest,
        *,
        binding: ToolExecutionCallerBinding | None = None,
    ) -> None:
        ...

    def reserve_granted(
        self,
        request: ToolExecutionRequest,
        *,
        binding: ToolExecutionCallerBinding,
        grant: CapabilityInvocationGrant,
        admitted_at: datetime,
    ) -> CapabilityInvocationGrant: ...

    def validate_confirmation_disclosure(
        self,
        request: ToolExecutionRequest,
        *,
        grant: CapabilityInvocationGrant,
        admitted_at: datetime,
        require_consumed: bool = False,
    ) -> None: ...

    def record_effect_stage(
        self,
        request: ToolExecutionRequest,
        stage: ToolEffectStage,
        *,
        receipt: ToolEffectReceipt | None = None,
    ) -> None: ...

    def record_late_result(
        self,
        request: ToolExecutionRequest,
        payload: dict[str, object],
    ) -> None:
        """Keep one exact late observation, even before terminalization."""
        ...

    def mark_provider_delivery(
        self,
        receipt: ToolResultDeliveryReceipt,
    ) -> None: ...

    def project_evidence(
        self,
        execution_id: str,
        tier: ToolEvidenceTier,
        *,
        max_bytes: int = 8_192,
        offset: int = 0,
    ) -> ToolEvidenceProjection: ...

    def complete(
        self,
        request: ToolExecutionRequest,
        result: ToolExecutionResult,
    ) -> None:
        ...

    def resolve_confirmation(
        self,
        expected: ToolExecutionResult,
        resolved: ToolExecutionResult,
    ) -> tuple[ToolExecutionResult, bool]:
        ...

    def reopen_confirmation_batch(
        self,
        requests: list[ToolExecutionRequest],
        *,
        confirmation_index: int,
    ) -> None:
        ...


@dataclass(slots=True)
class _ExecutionRecord:
    fingerprint: str
    execution_id: str
    request: ToolExecutionRequest
    binding: ToolExecutionCallerBinding | None = None
    effect_stage: ToolEffectStage = ToolEffectStage.RESERVED
    effect_receipt: ToolEffectReceipt | None = None
    invocation_grant: CapabilityInvocationGrant | None = None
    late_result: dict[str, object] | None = None
    delivery_receipt: ToolResultDeliveryReceipt | None = None
    evidence: dict[str, object] | None = None
    result: ToolExecutionResult | None = None


class InMemoryToolExecutionRepository:
    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._records: dict[
            tuple[RunId, ToolCallId],
            _ExecutionRecord,
        ] = {}
        self._invocation_grants: dict[str, CapabilityInvocationGrant] = {}

    def lookup(
        self,
        request: ToolExecutionRequest,
    ) -> ToolExecutionResult | None:
        key = (request.run_id, request.tool_call_id)
        fingerprint = request.idempotency_fingerprint()
        with self._lock:
            record = self._records.get(key)
            if record is None:
                return None
            if record.fingerprint != fingerprint:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The tool call ID was reused with different arguments.",
                )
            if record.result is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_EXECUTION_IN_PROGRESS,
                    "The idempotent tool execution is still in progress.",
                    retryable=True,
                )
            return record.result

    def lookup_by_identity(
        self,
        run_id: RunId,
        tool_call_id: ToolCallId,
    ) -> ToolExecutionResult | None:
        with self._lock:
            record = self._records.get((run_id, tool_call_id))
            if record is None:
                return None
            if record.result is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_EXECUTION_IN_PROGRESS,
                    "The idempotent tool execution is still in progress.",
                    retryable=True,
                )
            return record.result

    def reserve(
        self,
        request: ToolExecutionRequest,
        *,
        binding: ToolExecutionCallerBinding | None = None,
    ) -> None:
        key = (request.run_id, request.tool_call_id)
        fingerprint = request.idempotency_fingerprint()
        with self._lock:
            record = self._records.get(key)
            if record is None:
                self._records[key] = _ExecutionRecord(
                    fingerprint=fingerprint,
                    execution_id=request.execution_id,
                    request=request,
                    binding=binding,
                )
                return
            if record.fingerprint != fingerprint:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The tool call ID was reused with different arguments.",
                )
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_IN_PROGRESS,
                "The idempotent tool execution is already reserved.",
                retryable=True,
            )

    def reserve_granted(
        self,
        request: ToolExecutionRequest,
        *,
        binding: ToolExecutionCallerBinding,
        grant: CapabilityInvocationGrant,
        admitted_at: datetime,
    ) -> CapabilityInvocationGrant:
        if request.provider_call_id is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "A granted execution requires a provider call ID.",
            )
        if not (grant.issued_at <= admitted_at < grant.expires_at):
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The invocation grant is not active at provider admission.",
                details=failure_output("invocation_grant", "grant_expired" if grant.expires_at <= admitted_at else "unknown"),
            )
        key = (request.run_id, request.tool_call_id)
        fingerprint = request.idempotency_fingerprint()
        with self._lock:
            if key in self._records:
                record = self._records[key]
                if (
                    record.fingerprint == fingerprint
                    and record.request == request
                    and record.binding == binding
                    and record.invocation_grant is not None
                    and _same_invocation_grant_scope(record.invocation_grant, grant)
                ):
                    return record.invocation_grant
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The granted execution reservation already exists.",
                )
            durable = self._invocation_grants.get(grant.grant_id)
            if durable is None:
                durable = grant
            elif (
                not _same_invocation_grant_scope(durable, grant)
                or grant.used_count > durable.used_count
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The invocation grant no longer matches its durable scope.",
                    details=failure_output("invocation_grant", "unknown"),
                )
            if durable.used_count >= durable.max_uses:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The invocation grant has exhausted its bounded uses.",
                    details=failure_output("invocation_grant", "grant_use_limit"),
                )
            consumed = durable.model_copy(
                update={"used_count": durable.used_count + 1}
            )
            self._invocation_grants[grant.grant_id] = consumed
            self._records[key] = _ExecutionRecord(
                fingerprint=fingerprint,
                execution_id=request.execution_id,
                request=request,
                binding=binding,
                invocation_grant=consumed,
            )
            return consumed

    def validate_confirmation_disclosure(
        self,
        request: ToolExecutionRequest,
        *,
        grant: CapabilityInvocationGrant,
        admitted_at: datetime,
        require_consumed: bool = False,
    ) -> None:
        if require_consumed:
            with self._lock:
                record = self._records.get((request.run_id, request.tool_call_id))
                consumed = record.invocation_grant if record is not None else None
                if (record is not None and record.request == request and consumed is not None
                        and consumed.used_count > 0 and _same_invocation_grant_scope(consumed, grant)
                        and grant.issued_at <= admitted_at < grant.expires_at):
                    return
            raise HubRuntimeError(HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The confirmed command has no original provider admission.",
                details=failure_output("invocation_grant", "grant_missing"))
        raise HubRuntimeError(
            HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
            "Protocol confirmation requires a durable definition receipt store.",
        )

    def complete(
        self,
        request: ToolExecutionRequest,
        result: ToolExecutionResult,
    ) -> None:
        key = (request.run_id, request.tool_call_id)
        fingerprint = request.idempotency_fingerprint()
        with self._lock:
            record = self._records.get(key)
            if (
                record is None
                or record.fingerprint != fingerprint
                or record.execution_id != request.execution_id
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The tool execution reservation no longer matches.",
                )
            record.result = result
            record.effect_stage = _completed_effect_stage(request, result, record.effect_stage)
            record.evidence = build_safe_t0(
                request,
                result,
                binding=record.binding,
                effect_stage=record.effect_stage,
                effect_receipt=record.effect_receipt,
                invocation_grant=record.invocation_grant,
                delivery_receipt=record.delivery_receipt,
                late_result=record.late_result,
            )

    def record_effect_stage(
        self,
        request: ToolExecutionRequest,
        stage: ToolEffectStage,
        *,
        receipt: ToolEffectReceipt | None = None,
    ) -> None:
        key = (request.run_id, request.tool_call_id)
        with self._lock:
            record = self._records.get(key)
            if record is None or record.execution_id != request.execution_id:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The effect stage does not match its execution reservation.",
                )
            _validate_effect_transition(record.effect_stage, stage, receipt)
            record.effect_stage = stage
            if receipt is not None:
                record.effect_receipt = receipt

    def record_late_result(
        self,
        request: ToolExecutionRequest,
        payload: dict[str, object],
    ) -> None:
        key = (request.run_id, request.tool_call_id)
        with self._lock:
            record = self._records.get(key)
            if record is None or record.request != request:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The late result does not match its execution reservation.",
                )
            if record.late_result is not None:
                if canonical_json_hash(record.late_result) == canonical_json_hash(payload):
                    return
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The execution already has different late evidence.",
                )
            record.late_result = deepcopy(payload)
            if record.result is not None:
                record.evidence = build_safe_t0(
                    record.request,
                    record.result,
                    binding=record.binding,
                    effect_stage=record.effect_stage,
                    effect_receipt=record.effect_receipt,
                    invocation_grant=record.invocation_grant,
                    delivery_receipt=record.delivery_receipt,
                    late_result=payload,
                )

    def mark_provider_delivery(
        self,
        receipt: ToolResultDeliveryReceipt,
    ) -> None:
        with self._lock:
            record = next(
                (
                    item
                    for item in self._records.values()
                    if item.execution_id == receipt.execution_id
                ),
                None,
            )
            if record is None or record.result is None:
                raise KeyError(receipt.execution_id)
            _validate_delivery_receipt(record.request, receipt)
            if record.delivery_receipt is not None:
                if record.delivery_receipt != receipt:
                    raise HubRuntimeError(
                        HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                        "The execution already has a different delivery receipt.",
                    )
                return
            record.delivery_receipt = receipt
            record.evidence = build_safe_t0(
                record.request,
                record.result,
                binding=record.binding,
                effect_stage=record.effect_stage,
                effect_receipt=record.effect_receipt,
                invocation_grant=record.invocation_grant,
                delivery_receipt=receipt,
                late_result=record.late_result,
            )

    def project_evidence(
        self,
        execution_id: str,
        tier: ToolEvidenceTier,
        *,
        max_bytes: int = 8_192,
        offset: int = 0,
    ) -> ToolEvidenceProjection:
        with self._lock:
            record = next(
                (
                    item
                    for item in self._records.values()
                    if item.execution_id == execution_id
                ),
                None,
            )
            if record is None or record.evidence is None:
                raise KeyError(execution_id)
            return render_projection(
                record.evidence,
                tier,
                max_bytes=max_bytes,
                offset=offset,
            )

    def resolve_confirmation(
        self,
        expected: ToolExecutionResult,
        resolved: ToolExecutionResult,
    ) -> tuple[ToolExecutionResult, bool]:
        key = (expected.run_id, expected.tool_call_id)
        with self._lock:
            record = self._records.get(key)
            if (
                record is not None
                and record.result is not None
                and _same_confirmation_resolution(record.result, resolved)
            ):
                return record.result, False
            if (
                record is None
                or record.execution_id != expected.execution_id
                or record.result != expected
                or expected.status.value != "confirmation_required"
                or resolved.execution_id != expected.execution_id
                or resolved.run_id != expected.run_id
                or resolved.tool_call_id != expected.tool_call_id
                or resolved.status.value == "confirmation_required"
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The confirmation result no longer matches its durable record.",
                )
            record.result = resolved
            record.evidence = build_safe_t0(
                record.request,
                resolved,
                binding=record.binding,
                effect_stage=record.effect_stage,
                effect_receipt=record.effect_receipt,
                invocation_grant=record.invocation_grant,
                delivery_receipt=record.delivery_receipt,
                late_result=record.late_result,
            )
            return resolved, True

    def reopen_confirmation_batch(
        self,
        requests: list[ToolExecutionRequest],
        *,
        confirmation_index: int,
    ) -> None:
        if (
            not requests
            or confirmation_index < 0
            or confirmation_index >= len(requests)
        ):
            raise ValueError("invalid confirmation batch")
        with self._lock:
            records: list[tuple[tuple[RunId, ToolCallId], _ExecutionRecord]] = []
            for request in requests[confirmation_index:]:
                key = (request.run_id, request.tool_call_id)
                record = self._records.get(key)
                if (
                    record is None
                    or record.fingerprint
                    != request.idempotency_fingerprint()
                    or record.result is None
                ):
                    raise HubRuntimeError(
                        HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                        "The confirmation batch no longer matches its execution records.",
                    )
                records.append((key, record))
            target = records[0][1].result
            if (
                target is None
                or target.status.value != "confirmation_required"
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The confirmation target is no longer pending confirmation.",
                )
            if any(
                record.result is None
                or record.result.status.value != "skipped"
                for _, record in records[1:]
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The skipped confirmation tail no longer matches.",
                )
            for (key, record), request in zip(
                records,
                requests[confirmation_index:],
                strict=True,
            ):
                self._records[key] = _ExecutionRecord(
                    fingerprint=record.fingerprint,
                    execution_id=request.execution_id,
                    request=request,
                    binding=record.binding,
                    invocation_grant=record.invocation_grant,
                )


def _same_confirmation_resolution(
    left: ToolExecutionResult,
    right: ToolExecutionResult,
) -> bool:
    left_payload = left.model_dump(mode="json")
    right_payload = right.model_dump(mode="json")
    left_payload.pop("finished_at", None)
    right_payload.pop("finished_at", None)
    return left_payload == right_payload


def _same_invocation_grant_scope(
    left: CapabilityInvocationGrant,
    right: CapabilityInvocationGrant,
) -> bool:
    """Compare immutable D3 authority while ignoring its durable use counter."""

    return left.model_copy(update={"used_count": 0}) == right.model_copy(
        update={"used_count": 0}
    )


def _completed_effect_stage(request: ToolExecutionRequest, result: ToolExecutionResult,
                            current: ToolEffectStage) -> ToolEffectStage:
    if current != ToolEffectStage.STARTED or result.status == ToolExecutionStatus.SUCCEEDED:
        return ToolEffectStage.RESULT_RECORDED
    output = result.output
    # For this trusted host adapter STARTED means the handler was dispatched,
    # not necessarily that the suspended Windows process reached resume.
    if (request.is_host_command() and result.status == ToolExecutionStatus.FAILED and isinstance(output, dict)
            and output.get("execution") in {"sandboxed", "unsandboxed"} and output.get("outcome") == "not_started"
            and output.get("disposition") == "no_effect"):
        return ToolEffectStage.RESULT_RECORDED
    return ToolEffectStage.UNCERTAIN


def _validate_effect_transition(
    current: ToolEffectStage,
    target: ToolEffectStage,
    receipt: ToolEffectReceipt | None,
) -> None:
    allowed = {
        ToolEffectStage.RESERVED: {
            ToolEffectStage.NOT_APPLICABLE,
            ToolEffectStage.PREPARED,
        },
        ToolEffectStage.PREPARED: {ToolEffectStage.STARTED},
        ToolEffectStage.STARTED: {
            ToolEffectStage.RECEIPT_RECORDED,
            ToolEffectStage.UNCERTAIN,
        },
        ToolEffectStage.RECEIPT_RECORDED: {ToolEffectStage.UNCERTAIN},
    }
    if target not in allowed.get(current, set()):
        raise HubRuntimeError(
            HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
            f"Invalid effect stage transition: {current.value} -> {target.value}.",
        )
    if (target == ToolEffectStage.RECEIPT_RECORDED) != (receipt is not None):
        raise HubRuntimeError(
            HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
            "Only receipt_recorded may carry an effect receipt.",
        )


def _validate_delivery_receipt(
    request: ToolExecutionRequest,
    receipt: ToolResultDeliveryReceipt,
) -> None:
    if (
        receipt.execution_id != request.execution_id
        or receipt.source_run_id != request.run_id
        or receipt.source_invocation_id != request.invocation_id
        or receipt.delivered_invocation_id == request.invocation_id
    ):
        raise HubRuntimeError(
            HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
            "The provider delivery receipt does not match its source execution.",
        )
