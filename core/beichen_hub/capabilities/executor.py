from __future__ import annotations

import json
import threading
import time
from collections.abc import Callable, Mapping
from concurrent.futures import (
    CancelledError,
    Future,
    ThreadPoolExecutor,
    TimeoutError as FutureTimeoutError,
)
from dataclasses import replace
from datetime import datetime
from typing import Any, Protocol

from jsonschema import Draft202012Validator  # type: ignore[import-untyped]

from ..contracts import (
    AttachmentReference,
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    CapabilityFailurePolicy,
    CapabilityInvocationGrant,
    CapabilityProtocolInvocationProjection,
    CapabilityPolicyOutcome,
    CapabilitySideEffect,
    InboundEvent,
    ToolCallItem,
    ToolExecutionBatchResult,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
    canonical_json_hash,
    utc_now,
)
from ..contracts.capability import (
    ToolModelAttachment,
    YichenCaptureToolId,
    build_protocol_invocation_projection,
    can_supply_model_attachments,
)
from ..contracts.protocol_continuation import ProtocolToolContinuation
from ..diagnostic_evidence import collect_safe_exception_evidence, valid_safe_diagnostic_code
from ..errors import (
    HUB_CAPABILITY_ARGUMENTS_INVALID,
    HUB_CAPABILITY_CATALOG_MISMATCH,
    HUB_CAPABILITY_CATALOG_STALE,
    HUB_CAPABILITY_CONFIRMATION_REQUIRED,
    HUB_CAPABILITY_EXECUTION_CANCELLED,
    HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED,
    HUB_CAPABILITY_EXECUTION_SKIPPED,
    HUB_CAPABILITY_EXECUTION_TIMEOUT,
    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
    HUB_CAPABILITY_EXECUTOR_DEGRADED,
    HUB_CAPABILITY_EXECUTOR_NOT_RUNNING,
    HUB_CAPABILITY_HANDLER_FAILED,
    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
    HUB_CAPABILITY_POLICY_DENIED,
    HUB_CAPABILITY_RESULT_INVALID,
    HUB_CAPABILITY_RESULT_TOO_LARGE,
    HUB_XINGSHI_TRACE_WRITE_FAILED,
    HubRuntimeError,
)
from ..recovery.self_repair_policy import (
    RecoveryStateProvider,
    active_self_repair_state,
    is_self_repair_capability,
)
from .config import CapabilitiesConfig
from .execution_repository import (
    InMemoryToolExecutionRepository,
    ToolExecutionRepository,
)
from .execution_evidence import (
    ToolEffectStage,
    ToolEvidenceProjection,
    ToolEvidenceTier,
    ToolExecutionCallerBinding,
    ToolResultDeliveryReceipt,
)
from .policy import AllowAllCapabilityPolicy, CapabilityPolicy
from .provider import (
    CapabilityHandlerResult,
    CapabilityRegistration,
    ToolExecutionContext,
)
from .registry import CapabilityRegistry
from .approval_review import REVIEW_REQUIRED, ToolApprovalReviews, conversation_binding


class ToolExecutionRecorder(Protocol):
    def record_tool_execution_request(
        self,
        request: ToolExecutionRequest,
        *,
        root_event: InboundEvent | None,
        replayed: bool = False,
    ) -> None: ...

    def record_tool_execution_result(
        self,
        result: ToolExecutionResult,
        *,
        root_event: InboundEvent | None,
        internal_error: dict[str, Any] | None = None,
    ) -> None: ...

    def record_tool_late_result(
        self,
        request: ToolExecutionRequest,
        payload: dict[str, Any],
        *,
        root_event: InboundEvent | None,
    ) -> None: ...


class CapabilityExecutor:
    component_name = "capability_executor"

    def __init__(
        self,
        *,
        registry: CapabilityRegistry,
        recorder: ToolExecutionRecorder,
        config: CapabilitiesConfig | None = None,
        policy: CapabilityPolicy | None = None,
        repository: ToolExecutionRepository | None = None,
        recovery_state_provider: RecoveryStateProvider | None = None,
        automatic_tool_approval: Callable[[ToolExecutionContext], bool] | None = None,
        approval_reviews: ToolApprovalReviews | None = None,
        execution_outcome_observer: Callable[[ToolExecutionRequest, ToolExecutionResult], None] | None = None,
        protocol_continuation_validator: Callable[
            [ProtocolToolContinuation, ToolExecutionContext], ProtocolToolContinuation
        ] | None = None,
    ) -> None:
        self._registry = registry
        self._recorder = recorder
        self._config = config
        self._policy = policy or AllowAllCapabilityPolicy()
        self._repository = repository or InMemoryToolExecutionRepository()
        self._recovery_state_provider = recovery_state_provider
        self._automatic_tool_approval = automatic_tool_approval
        self._approval_reviews = approval_reviews or ToolApprovalReviews()
        self._execution_outcome_observer = execution_outcome_observer
        self._protocol_continuation_validator = protocol_continuation_validator
        self._lock = threading.RLock()
        self._executor: ThreadPoolExecutor | None = None
        self._accepting = False
        self._active = 0
        self._abandoned = 0
        self._abandoned_running = 0
        self._quarantined_capabilities: dict[str, int] = {}
        self._late_results = 0
        self._late_trace_failures = 0
        self._skipped_trace_failures = 0

    @property
    def config(self) -> CapabilitiesConfig:
        return self._config or self._registry.config

    def mark_provider_delivery(
        self,
        receipt: ToolResultDeliveryReceipt,
    ) -> None:
        """Promote a completed tool result to T1 after provider delivery."""

        self._repository.mark_provider_delivery(receipt)

    def project_execution_evidence(
        self,
        execution_id: str,
        tier: ToolEvidenceTier,
        *,
        max_bytes: int = 8_192,
        offset: int = 0,
    ) -> ToolEvidenceProjection:
        return self._repository.project_evidence(
            execution_id,
            tier,
            max_bytes=max_bytes,
            offset=offset,
        )

    def lookup_existing(
        self,
        run_id: str,
        tool_call_id: str,
    ) -> ToolExecutionResult | None:
        """Read a prior terminal result for crash reconciliation only."""

        return self._repository.lookup_by_identity(run_id, tool_call_id)

    def start(self) -> None:
        with self._lock:
            if self._accepting:
                return
            self._executor = ThreadPoolExecutor(
                max_workers=self.config.worker_threads,
                thread_name_prefix="beichen-capability",
            )
            self._accepting = True

    def stop(self) -> None:
        with self._lock:
            executor = self._executor
            self._accepting = False
            self._executor = None
        deadline = time.monotonic() + self.config.shutdown_wait_seconds
        while time.monotonic() < deadline:
            with self._lock:
                if self._active == 0:
                    break
            time.sleep(min(self.config.cancellation_poll_seconds, 0.05))
        if executor is not None:
            executor.shutdown(wait=False, cancel_futures=True)

    def health(self) -> Mapping[str, Any]:
        with self._lock:
            return {
                "status": (
                    "degraded"
                    if self._accepting and self._abandoned_running > 0
                    else "healthy"
                    if self._accepting
                    else "stopped"
                ),
                "accepting": self._accepting,
                "active_executions": self._active,
                "abandoned_executions": self._abandoned,
                "abandoned_running_executions": self._abandoned_running,
                "quarantined_capabilities": len(self._quarantined_capabilities),
                "execution_isolation": "bounded_thread_pool",
                "degraded": self._abandoned_running > 0,
                "late_results": self._late_results,
                "late_trace_failures": self._late_trace_failures,
                "skipped_trace_failures": self._skipped_trace_failures,
            }

    def execute_ordered(
        self,
        calls: list[ToolCallItem],
        *,
        catalog: CapabilityCatalogSnapshot,
        context: ToolExecutionContext,
        prepared_requests: list[ToolExecutionRequest] | None = None,
        prepared_from_index: int | None = None,
    ) -> ToolExecutionBatchResult:
        self._ensure_running()
        self._validate_catalog_context(catalog, context)
        if (prepared_requests is None) != (prepared_from_index is None):
            raise ValueError("prepared requests and start index must be supplied together")
        if prepared_requests is not None and (
            len(prepared_requests) != len(calls)
            or prepared_from_index is None
            or not 0 <= prepared_from_index < len(calls)
        ):
            raise ValueError("prepared confirmation requests do not align with calls")

        results: list[ToolExecutionResult] = []
        stop_code: str | None = None
        for item_index, call in enumerate(calls):
            prepared_request = (
                prepared_requests[item_index]
                if prepared_requests is not None
                and prepared_from_index is not None
                and item_index >= prepared_from_index
                else None
            )
            if stop_code is not None:
                results.append(
                    self._skipped_result(
                        call,
                        item_index=item_index,
                        context=context,
                        catalog=catalog,
                        stop_code=stop_code,
                        prepared_request=prepared_request,
                    )
                )
                continue
            result, should_stop = self._execute_one(
                call,
                item_index=item_index,
                context=context,
                catalog=catalog,
                prepared_request=prepared_request,
            )
            results.append(result)
            if should_stop:
                stop_code = result.error_code
        return ToolExecutionBatchResult(
            results=results,
            stopped=stop_code is not None,
            stop_code=stop_code,
        )

    def reopen_confirmation_batch(
        self,
        calls: list[ToolCallItem],
        *,
        confirmation_index: int,
        catalog: CapabilityCatalogSnapshot,
        context: ToolExecutionContext,
    ) -> list[ToolExecutionRequest]:
        self._validate_catalog_context(catalog, context)
        requests = [
            self._request_for(
                call,
                item_index=item_index,
                context=context,
                catalog=catalog,
            )
            for item_index, call in enumerate(calls)
        ]
        self._repository.reopen_confirmation_batch(
            requests,
            confirmation_index=confirmation_index,
        )
        return requests

    def reject_ordered(
        self,
        calls: list[ToolCallItem],
        *,
        catalog: CapabilityCatalogSnapshot,
        context: ToolExecutionContext,
        status: ToolExecutionStatus,
        code: str,
        message: str,
    ) -> ToolExecutionBatchResult:
        self._validate_catalog_context(catalog, context)
        results: list[ToolExecutionResult] = []
        for item_index, call in enumerate(calls):
            request = self._request_for(
                call,
                item_index=item_index,
                context=context,
                catalog=catalog,
            )
            existing = self._repository.lookup(request)
            if existing is not None:
                if existing.protocol_continuation is not None:
                    try:
                        self._validated_continuation(existing.protocol_continuation, context)
                    except Exception:
                        results.append(self._trace_uncertain(request))
                        continue
                results.append(existing)
                continue
            self._repository.reserve(
                request,
                binding=context.execution_caller_binding(),
            )
            try:
                self._recorder.record_tool_execution_request(
                    request,
                    root_event=context.root_event,
                )
            except Exception:
                uncertain = self._trace_uncertain(request)
                self._repository.complete(request, uncertain)
                results.append(uncertain)
                continue
            result = self._error_result(
                request,
                status=status,
                code=code,
                message=message,
            )
            finished, _ = self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=True,
            )
            results.append(finished)
        return ToolExecutionBatchResult(
            results=results,
            stopped=True,
            stop_code=code,
        )

    def resolve_confirmation_without_execution(
        self,
        initial_results: list[ToolExecutionResult],
        *,
        confirmation_index: int,
        code: str,
        message: str,
        root_event: InboundEvent | None = None,
    ) -> ToolExecutionBatchResult:
        if (
            not initial_results
            or confirmation_index < 0
            or confirmation_index >= len(initial_results)
        ):
            raise ValueError("invalid confirmation result batch")
        results = list(initial_results)
        target = results[confirmation_index]
        replacement = target.model_copy(
            update={
                "status": ToolExecutionStatus.DENIED,
                "error_code": code,
                "error_message": message,
                "confirmation_subject": None,
                "finished_at": utc_now(),
            }
        )
        proposed = ToolExecutionResult.model_validate(replacement)
        resolved, changed = self._repository.resolve_confirmation(target, proposed)
        if changed:
            self._recorder.record_tool_execution_result(
                resolved,
                root_event=root_event,
            )
        results[confirmation_index] = resolved
        return ToolExecutionBatchResult(
            results=results,
            stopped=True,
            stop_code=code,
        )

    def _execute_one(
        self,
        call: ToolCallItem,
        *,
        item_index: int,
        context: ToolExecutionContext,
        catalog: CapabilityCatalogSnapshot,
        prepared_request: ToolExecutionRequest | None = None,
    ) -> tuple[ToolExecutionResult, bool]:
        registration: CapabilityRegistration | None = None
        resolution_error: HubRuntimeError | None = None
        grant_error: HubRuntimeError | None = None
        try:
            registration = self._registry.resolve(
                catalog,
                call.tool_name,
            )
        except HubRuntimeError as exc:
            resolution_error = exc

        capability_id = (
            registration.definition.capability_id
            if registration is not None
            else None
        )
        request = prepared_request or self._request_for(
            call,
            item_index=item_index,
            context=context,
            catalog=catalog,
            capability_id=capability_id,
        )

        if prepared_request is not None:
            self._validate_prepared_request(
                request,
                call,
                item_index=item_index,
                context=context,
                catalog=catalog,
                capability_id=capability_id,
            )
            if (
                registration is not None
                and capability_id == "beichen.sequence.run_protocol"
                and context.execution_caller_binding().origin_kind.value == "model"
                and not context.allow_legacy_model_without_invocation_grant
            ):
                grant = (context.invocation_grants or {}).get(request.llm_name)
                if grant is None or not isinstance(
                    grant.invocation_projection, CapabilityProtocolInvocationProjection
                ):
                    grant_error = HubRuntimeError(
                        HUB_CAPABILITY_CATALOG_MISMATCH,
                        "This legacy protocol confirmation has no frozen target projection. "
                        "Describe the protocol again and start a new tool call.",
                    )
                else:
                    try:
                        self._validate_protocol_projection_call(
                            grant, request, registration.definition, context
                        )
                        admitted_at = context.provider_invocation_admitted_at
                        if admitted_at is None:
                            raise HubRuntimeError(
                                HUB_CAPABILITY_CATALOG_MISMATCH,
                                "This protocol confirmation has no original provider admission "
                                "evidence. Describe the protocol again and start a new tool call.",
                            )
                        self._repository.validate_confirmation_disclosure(
                            request, grant=grant, admitted_at=admitted_at
                        )
                    except HubRuntimeError as exc:
                        grant_error = exc
        else:
            existing = self._repository.lookup(request)
            if existing is not None:
                if existing.protocol_continuation is not None:
                    try:
                        self._validated_continuation(existing.protocol_continuation, context)
                    except Exception:
                        return self._trace_uncertain(request), True
                try:
                    self._recorder.record_tool_execution_request(
                        request,
                        root_event=context.root_event,
                        replayed=True,
                    )
                    self._recorder.record_tool_execution_result(
                        existing,
                        root_event=context.root_event,
                    )
                except Exception:
                    return self._trace_uncertain(request), True
                return existing, self._result_stops(existing, registration)
            binding = context.execution_caller_binding()
            # The owner-controlled repair surface is already disclosed in full.
            # Only its two fixed tools skip D3; live policy still runs below.
            if (
                registration is not None
                and binding.origin_kind.value == "model"
                and not registration.definition.foundational
                and not context.allow_legacy_model_without_invocation_grant
                and not (
                    is_self_repair_capability(registration.definition)
                    and active_self_repair_state(self._recovery_state_provider) is not None
                )
            ):
                try:
                    self._reserve_with_invocation_grant(
                        request,
                        registration.definition,
                        context,
                        binding,
                    )
                except HubRuntimeError as exc:
                    grant_error = exc
                    self._repository.reserve(request, binding=binding)
            else:
                self._repository.reserve(request, binding=binding)

        try:
            self._recorder.record_tool_execution_request(
                request,
                root_event=context.root_event,
            )
        except Exception:
            uncertain = self._trace_uncertain(request)
            self._repository.complete(request, uncertain)
            return uncertain, True

        if context.is_cancelled():
            result = self._error_result(
                request,
                status=ToolExecutionStatus.CANCELLED,
                code=HUB_CAPABILITY_EXECUTION_CANCELLED,
                message="The run cancelled before capability execution.",
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=True,
            )

        if grant_error is not None:
            result = self._error_result(
                request,
                status=ToolExecutionStatus.DENIED,
                code=grant_error.code,
                message=grant_error.message,
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=True,
            )

        if resolution_error is not None:
            result = self._error_result(
                request,
                status=ToolExecutionStatus.FAILED,
                code=resolution_error.code,
                message=resolution_error.message,
            )
            critical = resolution_error.code in {
                HUB_CAPABILITY_CATALOG_STALE,
                HUB_CAPABILITY_CATALOG_MISMATCH,
            }
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=critical,
            )
        if registration is None:
            raise AssertionError("capability resolution lost its result")

        definition = registration.definition
        argument_error = self._schema_error(
            definition.input_schema,
            request.arguments,
        )
        if argument_error is not None:
            result = self._error_result(
                request,
                status=ToolExecutionStatus.FAILED,
                code=HUB_CAPABILITY_ARGUMENTS_INVALID,
                message=argument_error,
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=definition.failure_policy == CapabilityFailurePolicy.STOP,
            )

        try:
            decision = (
                registration.guard.evaluate(
                    request,
                    definition,
                    context,
                )
                if registration.guard is not None
                else None
            )
            if decision is None or decision.outcome != CapabilityPolicyOutcome.DENY:
                policy_decision = self._policy.evaluate(
                    request,
                    definition,
                    context,
                )
                # A handler's confirmation request must never mask a hard deny.
                if (
                    decision is None
                    or decision.outcome == CapabilityPolicyOutcome.ALLOW
                    or policy_decision.outcome == CapabilityPolicyOutcome.DENY
                ):
                    decision = policy_decision
        except Exception as exc:
            gateway_failure = isinstance(exc, HubRuntimeError)
            result = self._error_result(
                request,
                status=(
                    ToolExecutionStatus.FAILED
                    if gateway_failure
                    else ToolExecutionStatus.DENIED
                ),
                code=(exc.code if gateway_failure else HUB_CAPABILITY_POLICY_DENIED),
                message=(
                    exc.message
                    if gateway_failure
                    else "Capability policy evaluation failed."
                ),
                output=(exc.details if gateway_failure and exc.details else None),
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=True,
                internal_error={
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                },
            )
        if decision.outcome == CapabilityPolicyOutcome.DENY:
            result = self._error_result(
                request,
                status=ToolExecutionStatus.DENIED,
                code=decision.code or HUB_CAPABILITY_POLICY_DENIED,
                message=decision.message or "Capability policy denied execution.",
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=definition.failure_policy == CapabilityFailurePolicy.STOP,
            )
        if decision.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION:
            try:
                review_reference = (self._approval_reviews.validate_record(request.arguments, context)
                    if definition.capability_id == "beichen.tool_approval.review"
                    else self._approval_reviews.claim(request, definition, context))
            except HubRuntimeError as exc:
                return self._finish(request, self._error_result(request,
                    status=ToolExecutionStatus.FAILED, code=exc.code, message=str(exc)),
                    root_event=context.root_event, stop=True)
            if not review_reference:
                result = self._error_result(request, status=ToolExecutionStatus.FAILED,
                    code=REVIEW_REQUIRED,
                    message="No effect was started. This approval request needs a caller-bound self-review before any human or automatic approval.",
                    output=self._approval_reviews.require(request, definition, context))
                return self._finish(request, result, root_event=context.root_event, stop=True)
            automatic = False
            if self._automatic_tool_approval is not None:
                try:
                    automatic = self._automatic_tool_approval(context) is True
                except Exception:
                    # Unavailable authority never silently grants consent.
                    automatic = False
            if automatic:
                return self._run_approved_handler(request, registration,
                    replace(context, automatic_confirmation_approved=True), review_reference, automatic=True)
            if context.authorize_confirmation(request):
                return self._run_approved_handler(request, registration, context, review_reference, automatic=False)
            result = self._error_result(
                request,
                status=ToolExecutionStatus.CONFIRMATION_REQUIRED,
                code=(decision.code or HUB_CAPABILITY_CONFIRMATION_REQUIRED),
                message=(
                    decision.message or "Capability execution requires confirmation."
                ),
                confirmation_subject=decision.confirmation_subject,
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=True,
            )

        return self._run_handler(
            request,
            registration,
            context,
        )

    def _run_approved_handler(self, request: ToolExecutionRequest, registration: CapabilityRegistration,
            context: ToolExecutionContext, review_reference: str, *, automatic: bool) -> tuple[ToolExecutionResult, bool]:
        formal_trace = (context.source.adapter == "xingshi_formal"
            or (context.root_event is not None and context.root_event.source.adapter == "xingshi_formal"))
        unavailable_message = (
            "Formal-task debug traces cannot supply the required durable approval audit. No effect was started. Request any necessary approved operation separately from a native conversation."
            if formal_trace else
            "The approval decision could not be durably recorded. No effect was started; request and review the target again.")
        try:
            if formal_trace:
                raise RuntimeError("Formal-task approval audit is unavailable.")
            record_decision = getattr(self._recorder, "record_process_event", None)
            if not callable(record_decision):
                raise RuntimeError("The approval audit recorder is unavailable.")
            record_decision({
                "event":"tool.approval.decided", "component":"beichen.capability_executor",
                "decision_id":f"{request.execution_id}:approval", "execution_id":str(request.execution_id),
                "run_id":str(request.run_id), "invocation_id":str(request.invocation_id),
                "tool_call_id":str(request.tool_call_id), "capability_id":request.capability_id,
                "catalog_generation":request.catalog_generation, "catalog_hash":request.catalog_hash,
                "arguments_sha256":canonical_json_hash(request.arguments),
                "review_reference":review_reference, "approval_mode":"automatic" if automatic else "human",
                "approved":True, "caller":list(conversation_binding(context)),
                "effect_started":False, "execution_receipt_required":True,
            })
        except Exception as exc:
            result = self._error_result(request, status=ToolExecutionStatus.FAILED,
                code="HUB-CAPABILITY-APPROVAL-AUDIT-UNAVAILABLE",
                message=unavailable_message,
                output={"effect_started":False})
            return self._finish(request, result, root_event=context.root_event, stop=True,
                internal_error={"exception_type":type(exc).__name__})
        return self._run_handler(request, registration, context)

    def _reserve_with_invocation_grant(
        self,
        request: ToolExecutionRequest,
        definition: CapabilityDefinition,
        context: ToolExecutionContext,
        binding: ToolExecutionCallerBinding,
    ) -> None:
        grants = context.invocation_grants
        if grants is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "The model tool call did not carry a durable invocation grant.",
            )
        grant = grants.get(request.llm_name)
        if grant is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "The provider tool call did not carry its invocation grant.",
            )
        admitted_at = context.provider_invocation_admitted_at
        if admitted_at is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "The invocation grant lacks provider admission evidence.",
            )
        self._validate_invocation_grant(
            grant,
            request,
            definition,
            context,
            admitted_at=admitted_at,
        )
        if request.provider_call_id is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "A granted provider tool call requires a provider call ID.",
            )
        consumed = self._repository.reserve_granted(
            request,
            binding=binding,
            grant=grant,
            admitted_at=admitted_at,
        )
        self._validate_invocation_grant(
            consumed,
            request,
            definition,
            context,
            admitted_at=admitted_at,
        )
        if consumed.used_count <= grant.used_count:
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The invocation grant was not durably consumed.",
            )

    @staticmethod
    def _validate_invocation_grant(
        grant: CapabilityInvocationGrant,
        request: ToolExecutionRequest,
        definition: CapabilityDefinition,
        context: ToolExecutionContext,
        *,
        admitted_at: datetime,
    ) -> None:
        thread = context.logical_work_thread
        route = (
            context.execution_context.model_route
            if context.execution_context is not None
            else None
        )
        mismatch = (
            grant.capability_id != definition.capability_id
            or grant.llm_name != definition.llm_name
            or grant.definition_hash != definition.definition_hash
            or grant.catalog_generation != request.catalog_generation
            or grant.catalog_hash != request.catalog_hash
            or grant.work_mode_id != context.work_mode.definition.mode_id
            or grant.control_mode != context.control_mode
            or grant.run_id != request.run_id
            or grant.invocation_id != request.invocation_id
            or grant.logical_work_thread_id
            != (thread.thread_id if thread is not None else None)
            or grant.logical_work_thread_generation
            != (thread.generation if thread is not None else None)
            or not (grant.issued_at <= admitted_at < grant.expires_at)
            or grant.model_generation
            != (
                context.model_generation
                if context.model_generation is not None
                else context.runtime_generation
            )
            or grant.configuration_revision
            != (context.model_configuration_revision or 0)
            or (
                route is not None
                and (
                    grant.provider_id != route.channel_id
                    or grant.model_id != route.model_id
                )
            )
        )
        if mismatch:
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "The invocation grant did not match the frozen execution context.",
            )
        projection = grant.invocation_projection
        if isinstance(projection, CapabilityProtocolInvocationProjection):
            CapabilityExecutor._validate_protocol_projection_call(
                grant, request, definition, context
            )

    @staticmethod
    def _validate_protocol_projection_call(
        grant: CapabilityInvocationGrant,
        request: ToolExecutionRequest,
        definition: CapabilityDefinition,
        context: ToolExecutionContext,
    ) -> None:
        projection = grant.invocation_projection
        thread = context.logical_work_thread
        if isinstance(projection, CapabilityProtocolInvocationProjection):
            provider_tool = next(
                (tool for tool in context.catalog_snapshot.tools if tool.name == grant.llm_name),
                None,
            )
            if (
                grant.capability_id != definition.capability_id
                or grant.llm_name != definition.llm_name
                or grant.definition_hash != definition.definition_hash
                or grant.catalog_generation != request.catalog_generation
                or grant.catalog_hash != request.catalog_hash
                or grant.work_mode_id != context.work_mode.definition.mode_id
                or grant.control_mode != context.control_mode
                or grant.run_id != request.run_id
                or grant.invocation_id != request.invocation_id
                or grant.logical_work_thread_id
                != (thread.thread_id if thread is not None else None)
                or grant.logical_work_thread_generation
                != (thread.generation if thread is not None else None)
                or not any(
                    target.protocol_id == request.arguments.get("protocol_id")
                    and target.protocol_pin is not None
                    for target in projection.protocol_targets
                )
                or build_protocol_invocation_projection(
                    definition=definition, targets=projection.protocol_targets
                )
                != projection
                or provider_tool != projection.provider_tool
                or CapabilityExecutor._schema_error(
                    projection.provider_tool.parameters, request.arguments
                )
                is not None
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_CATALOG_MISMATCH,
                    "The provider call did not match its frozen protocol schema.",
                )

    def _run_handler(
        self,
        request: ToolExecutionRequest,
        registration: CapabilityRegistration,
        context: ToolExecutionContext,
    ) -> tuple[ToolExecutionResult, bool]:
        safe_boundary_reason = context.begin_effect()
        if safe_boundary_reason is not None:
            result = self._error_result(
                request,
                status=ToolExecutionStatus.CANCELLED,
                code=HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED,
                message=(
                    "Tool execution was deferred at a runtime safe boundary before "
                    "the handler started. This tool was not run."
                ),
                output={"safe_boundary_reason": safe_boundary_reason},
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=True,
            )
        effectful = registration.definition.side_effect not in {
            CapabilitySideEffect.NONE,
            CapabilitySideEffect.READ,
        }
        try:
            self._repository.record_effect_stage(
                request,
                (
                    ToolEffectStage.PREPARED
                    if effectful
                    else ToolEffectStage.NOT_APPLICABLE
                ),
            )
        except Exception:
            uncertain = self._trace_uncertain(request)
            return self._finish(
                request,
                uncertain,
                root_event=context.root_event,
                stop=True,
            )
        started_at = utc_now()
        terminal_response_text: str | None = None
        effect_receipt = None
        capture_tool_id: YichenCaptureToolId | None = None
        protocol_continuation: ProtocolToolContinuation | None = None
        model_attachments: tuple[ToolModelAttachment, ...] = ()
        with self._lock:
            executor = self._executor
            if not self._accepting or executor is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_EXECUTOR_NOT_RUNNING,
                    "The capability executor is not running.",
                    retryable=True,
                )
            quarantined = request.capability_id in self._quarantined_capabilities
            saturated = self._active + self._abandoned_running >= self.config.worker_threads
            if quarantined or saturated:
                future = None
            else:
                if effectful:
                    try:
                        self._repository.record_effect_stage(
                            request,
                            ToolEffectStage.STARTED,
                        )
                    except Exception:
                        uncertain = self._trace_uncertain(request)
                        return self._finish(
                            request,
                            uncertain,
                            root_event=context.root_event,
                            stop=True,
                        )
                future = executor.submit(
                    registration.handler.execute,
                    request.arguments,
                    replace(context, current_execution_id=request.execution_id),
                )
                self._active += 1
        if quarantined or saturated:
            result = self._error_result(
                request,
                status=ToolExecutionStatus.FAILED,
                code=HUB_CAPABILITY_EXECUTOR_DEGRADED,
                message=(
                    "The capability is temporarily quarantined after an "
                    "unresponsive execution. No handler was dispatched."
                    if quarantined
                    else "Capability execution capacity is temporarily unavailable. "
                    "No handler was dispatched."
                ),
                started_at=started_at,
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=True,
            )
        assert future is not None
        timeout_seconds = (
            registration.definition.timeout_seconds
            or self.config.default_timeout_seconds
        )
        deadline = time.monotonic() + timeout_seconds
        slot_transferred = False
        try:
            while True:
                if context.is_cancelled():
                    slot_transferred = self._abandon(
                        request,
                        future,
                        "cancelled",
                        root_event=context.root_event,
                    )
                    result = self._error_result(
                        request,
                        status=ToolExecutionStatus.CANCELLED,
                        code=HUB_CAPABILITY_EXECUTION_CANCELLED,
                        message="The run stopped waiting for the capability.",
                        started_at=started_at,
                    )
                    return self._finish(
                        request,
                        result,
                        root_event=context.root_event,
                        stop=True,
                    )
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    slot_transferred = self._abandon(
                        request,
                        future,
                        "timed_out",
                        root_event=context.root_event,
                    )
                    result = self._error_result(
                        request,
                        status=ToolExecutionStatus.TIMED_OUT,
                        code=HUB_CAPABILITY_EXECUTION_TIMEOUT,
                        message="The capability exceeded its execution timeout.",
                        started_at=started_at,
                    )
                    return self._finish(
                        request,
                        result,
                        root_event=context.root_event,
                        stop=True,
                    )
                try:
                    output = future.result(
                        timeout=min(
                            remaining,
                            self.config.cancellation_poll_seconds,
                        )
                    )
                    break
                except FutureTimeoutError:
                    continue
        except Exception as exc:
            uncertain_handler_outcome = (
                isinstance(exc, HubRuntimeError)
                and exc.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
            )
            evidence = collect_safe_exception_evidence(exc)
            diagnostic_code = evidence.diagnostic_code
            if diagnostic_code is None and type(exc) is ValueError and len(exc.args) == 1:
                diagnostic_code = exc.args[0] if valid_safe_diagnostic_code(exc.args[0]) else None
            safe_error = {
                "exception_type": evidence.exception_type,
                "diagnostic_code": diagnostic_code,
                "os_error": evidence.os_error,
                "sqlite_error_name": evidence.sqlite_error_name,
                "diagnostic_stack_fingerprint": evidence.diagnostic_stack_fingerprint,
                "origin_module": evidence.origin.module_basename if evidence.origin else None,
                "origin_function": evidence.origin.function if evidence.origin else None,
                "origin_line": evidence.origin.line if evidence.origin else None,
            }
            result = self._error_result(
                request,
                status=(
                    ToolExecutionStatus.UNCERTAIN
                    if uncertain_handler_outcome
                    else ToolExecutionStatus.FAILED
                ),
                code=(
                    exc.code
                    if isinstance(exc, HubRuntimeError)
                    else HUB_CAPABILITY_HANDLER_FAILED
                ),
                message=(
                    exc.message
                    if isinstance(exc, HubRuntimeError)
                    else "The capability handler failed."
                ),
                output=(
                    exc.details
                    if isinstance(exc, HubRuntimeError) and exc.details
                    else None
                ),
                started_at=started_at,
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=(
                    uncertain_handler_outcome
                    or registration.definition.failure_policy
                    == CapabilityFailurePolicy.STOP
                ),
                internal_error={
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                    "safe_evidence": safe_error,
                },
            )
        finally:
            if not slot_transferred:
                with self._lock:
                    self._active -= 1

        if isinstance(output, CapabilityHandlerResult):
            terminal_response_text = output.terminal_response_text
            effect_receipt = output.effect_receipt
            capture_tool_id = output.capture_tool_id
            protocol_continuation = output.protocol_continuation
            model_attachments = output.model_attachments
            output = output.output

        try:
            encoded_handler_output = self._canonical_bytes(output)
        except (TypeError, ValueError):
            encoded_handler_output = b""
        if not encoded_handler_output:
            validation_error = (
                HUB_CAPABILITY_RESULT_INVALID,
                "The capability returned a non-JSON result.",
            )
            response_attachments: list[AttachmentReference] = []
        elif len(encoded_handler_output) > self.config.max_result_bytes:
            validation_error = (
                HUB_CAPABILITY_RESULT_TOO_LARGE,
                "The capability result exceeded the configured size limit.",
            )
            response_attachments = []
        else:
            try:
                output, response_attachments = self._separate_response_attachments(
                    output
                )
            except (TypeError, ValueError):
                validation_error = (
                    HUB_CAPABILITY_RESULT_INVALID,
                    "The capability returned invalid response attachments.",
                )
                response_attachments = []
            else:
                validation_error = self._validate_output(
                    registration.definition,
                    output,
                )
                if validation_error is None and model_attachments and (
                    response_attachments
                    or not can_supply_model_attachments(registration.definition.capability_id, output, len(model_attachments))
                ):
                    validation_error = (
                        HUB_CAPABILITY_RESULT_INVALID,
                        "The capability is not a trusted producer of these model attachments.",
                    )
                if validation_error is None and capture_tool_id is not None and (
                    registration.definition.capability_id != "beichen.yichen.invoke_tool"
                    or not isinstance(output, dict)
                    or output.get("status") != "succeeded"
                    or output.get("tool_id") != capture_tool_id
                    or len(response_attachments) != 1
                ):
                    validation_error = (
                        HUB_CAPABILITY_RESULT_INVALID,
                        "The capability returned an invalid trusted capture binding.",
                    )
        if validation_error is None and protocol_continuation is not None:
            try:
                protocol_continuation = self._validated_continuation(protocol_continuation, context)
                if (not isinstance(output, dict) or output.get("status") != "awaiting_child"
                        or output.get("protocol_invocation_id") != protocol_continuation.protocol_invocation_id
                        or "output" in output):
                    raise ValueError("a continuation is admission evidence, not a completed business value")
            except Exception:
                uncertain = self._trace_uncertain(request)
                return self._finish(request, uncertain, root_event=context.root_event, stop=True)
        if validation_error is not None:
            if protocol_continuation is not None:
                uncertain = self._trace_uncertain(request)
                return self._finish(request, uncertain, root_event=context.root_event, stop=True)
            result = self._error_result(
                request,
                status=ToolExecutionStatus.FAILED,
                code=validation_error[0],
                message=validation_error[1],
                started_at=started_at,
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=registration.definition.failure_policy
                == CapabilityFailurePolicy.STOP,
            )
        if effect_receipt is not None:
            if not effectful:
                result = self._error_result(
                    request,
                    status=ToolExecutionStatus.FAILED,
                    code=HUB_CAPABILITY_RESULT_INVALID,
                    message="A read-only capability returned an effect receipt.",
                    started_at=started_at,
                )
                return self._finish(
                    request,
                    result,
                    root_event=context.root_event,
                    stop=True,
                )
            try:
                self._repository.record_effect_stage(
                    request,
                    ToolEffectStage.RECEIPT_RECORDED,
                    receipt=effect_receipt,
                )
            except Exception:
                uncertain = self._trace_uncertain(request)
                return self._finish(
                    request,
                    uncertain,
                    root_event=context.root_event,
                    stop=True,
                )
        encoded = self._canonical_bytes(output)
        result = ToolExecutionResult(
            execution_id=request.execution_id,
            run_id=request.run_id,
            invocation_id=request.invocation_id,
            tool_call_id=request.tool_call_id,
            provider_call_id=request.provider_call_id,
            item_index=request.item_index,
            capability_id=request.capability_id,
            llm_name=request.llm_name,
            status=ToolExecutionStatus.SUCCEEDED,
            output=output,
            response_attachments=response_attachments,
            model_attachments=model_attachments,
            capture_tool_id=capture_tool_id,
            protocol_continuation=protocol_continuation,
            terminal_response_text=terminal_response_text,
            result_bytes=len(encoded),
            catalog_generation=request.catalog_generation,
            catalog_hash=request.catalog_hash,
            started_at=started_at,
            finished_at=utc_now(),
        )
        return self._finish(
            request,
            result,
            root_event=context.root_event,
            stop=False,
        )

    def _validated_continuation(
        self, value: ProtocolToolContinuation, context: ToolExecutionContext,
    ) -> ProtocolToolContinuation:
        if self._protocol_continuation_validator is None:
            raise ValueError("the protocol continuation owner is not installed")
        checked = self._protocol_continuation_validator(value, context)
        if not isinstance(checked, ProtocolToolContinuation) or not checked.host_issued or checked != value:
            raise ValueError("the original protocol admission could not be verified")
        return checked

    def _finish(
        self,
        request: ToolExecutionRequest,
        result: ToolExecutionResult,
        *,
        root_event: InboundEvent | None,
        stop: bool,
        internal_error: dict[str, Any] | None = None,
    ) -> tuple[ToolExecutionResult, bool]:
        try:
            self._recorder.record_tool_execution_result(
                result,
                root_event=root_event,
                internal_error=internal_error,
            )
        except Exception:
            uncertain = self._trace_uncertain(request)
            self._repository.complete(request, uncertain)
            self._observe_completed(request, uncertain)
            return uncertain, True
        self._repository.complete(request, result)
        self._observe_completed(request, result)
        return result, stop

    def _observe_completed(self, request: ToolExecutionRequest, result: ToolExecutionResult) -> None:
        self._approval_reviews.finish(request, result.status.value)
        if self._execution_outcome_observer is not None:
            try:
                self._execution_outcome_observer(request, result)
            except Exception:
                # Bookkeeping may withhold a temporary lease, never turn an
                # unknown/failed effect into an authorization or renewal.
                pass

    def _abandon(
        self,
        request: ToolExecutionRequest,
        future: Future[Any],
        reason: str,
        *,
        root_event: InboundEvent | None,
    ) -> bool:
        cancelled_before_start = future.cancel()
        running_abandoned = not cancelled_before_start and not future.done()
        with self._lock:
            # Transfer one occupied slot; do not count its waiter and worker twice.
            self._active -= 1
            self._abandoned += 1
            if running_abandoned:
                self._abandoned_running += 1
                capability_id = request.capability_id
                if capability_id is not None:
                    self._quarantined_capabilities[capability_id] = (
                        self._quarantined_capabilities.get(capability_id, 0) + 1
                    )

        def record_late(completed: Future[Any]) -> None:
            if running_abandoned:
                with self._lock:
                    self._abandoned_running = max(
                        0, self._abandoned_running - 1
                    )
                    capability_id = request.capability_id
                    if capability_id is not None:
                        remaining = self._quarantined_capabilities.get(
                            capability_id, 0
                        ) - 1
                        if remaining > 0:
                            self._quarantined_capabilities[capability_id] = remaining
                        else:
                            self._quarantined_capabilities.pop(capability_id, None)
            if completed.cancelled():
                return
            try:
                output = completed.result()
                if isinstance(output, CapabilityHandlerResult):
                    output = output.output
                payload = {
                    "reason": reason,
                    "outcome": "completed",
                    "output": output,
                }
            except CancelledError:
                return
            except Exception as exc:
                payload = {
                    "reason": reason,
                    "outcome": "failed",
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                }
            try:
                self._recorder.record_tool_late_result(
                    request,
                    payload,
                    root_event=root_event,
                )
                self._repository.record_late_result(request, payload)
                with self._lock:
                    self._late_results += 1
            except Exception:
                with self._lock:
                    self._late_trace_failures += 1

        future.add_done_callback(record_late)
        return True

    def _validate_output(
        self,
        definition: CapabilityDefinition,
        output: Any,
    ) -> tuple[str, str] | None:
        try:
            encoded = self._canonical_bytes(output)
        except (TypeError, ValueError):
            return (
                HUB_CAPABILITY_RESULT_INVALID,
                "The capability returned a non-JSON result.",
            )
        if len(encoded) > self.config.max_result_bytes:
            return (
                HUB_CAPABILITY_RESULT_TOO_LARGE,
                "The capability result exceeded the configured size limit.",
            )
        if definition.output_schema is not None:
            error = self._schema_error(definition.output_schema, output)
            if error is not None:
                return (
                    HUB_CAPABILITY_RESULT_INVALID,
                    "The capability result did not match its schema.",
                )
        return None

    @staticmethod
    def _schema_error(schema: dict[str, Any], value: Any) -> str | None:
        errors = sorted(
            Draft202012Validator(schema).iter_errors(value),
            key=lambda item: tuple(str(part) for part in item.absolute_path),
        )
        if not errors:
            return None
        path = ".".join(str(part) for part in errors[0].absolute_path)
        location = f" at {path}" if path else ""
        return f"Capability arguments were invalid{location}."

    @staticmethod
    def _canonical_bytes(value: Any) -> bytes:
        return json.dumps(
            value,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")

    @staticmethod
    def _separate_response_attachments(
        output: Any,
    ) -> tuple[Any, list[AttachmentReference]]:
        if not isinstance(output, dict) or "_response_attachments" not in output:
            return output, []
        public_output = dict(output)
        raw = public_output.pop("_response_attachments")
        if not isinstance(raw, list) or len(raw) > 16:
            raise ValueError("response attachments must be a bounded list")
        return public_output, [AttachmentReference.model_validate(item) for item in raw]

    @staticmethod
    def _error_result(
        request: ToolExecutionRequest,
        *,
        status: ToolExecutionStatus,
        code: str,
        message: str,
        confirmation_subject: str | None = None,
        output: Any = None,
        started_at: datetime | None = None,
    ) -> ToolExecutionResult:
        return ToolExecutionResult(
            execution_id=request.execution_id,
            run_id=request.run_id,
            invocation_id=request.invocation_id,
            tool_call_id=request.tool_call_id,
            provider_call_id=request.provider_call_id,
            item_index=request.item_index,
            capability_id=request.capability_id,
            llm_name=request.llm_name,
            status=status,
            output=output,
            error_code=code,
            error_message=message,
            confirmation_subject=confirmation_subject,
            catalog_generation=request.catalog_generation,
            catalog_hash=request.catalog_hash,
            started_at=started_at or utc_now(),
            finished_at=utc_now(),
        )

    def _trace_uncertain(
        self,
        request: ToolExecutionRequest,
    ) -> ToolExecutionResult:
        return self._error_result(
            request,
            status=ToolExecutionStatus.UNCERTAIN,
            code=HUB_CAPABILITY_EXECUTION_UNCERTAIN,
            message=(
                f"{HUB_XINGSHI_TRACE_WRITE_FAILED}: capability audit persistence failed"
            ),
        )

    def _skipped_result(
        self,
        call: ToolCallItem,
        *,
        item_index: int,
        context: ToolExecutionContext,
        catalog: CapabilityCatalogSnapshot,
        stop_code: str,
        prepared_request: ToolExecutionRequest | None = None,
    ) -> ToolExecutionResult:
        definition = next(
            (item for item in catalog.capabilities if item.llm_name == call.tool_name),
            None,
        )
        capability_id = definition.capability_id if definition is not None else None
        request = prepared_request or self._request_for(
            call,
            item_index=item_index,
            context=context,
            catalog=catalog,
            capability_id=capability_id,
        )
        if prepared_request is not None:
            self._validate_prepared_request(
                request,
                call,
                item_index=item_index,
                context=context,
                catalog=catalog,
                capability_id=capability_id,
            )
        result = self._error_result(
            request,
            status=ToolExecutionStatus.SKIPPED,
            code=HUB_CAPABILITY_EXECUTION_SKIPPED,
            message=(
                "This tool was not run because an earlier call stopped this batch: "
                f"{stop_code}."
            ),
        )
        if prepared_request is None:
            existing = self._repository.lookup(request)
            if existing is not None:
                return existing
            self._repository.reserve(
                request,
                binding=context.execution_caller_binding(),
            )
        try:
            self._recorder.record_tool_execution_request(
                request,
                root_event=context.root_event,
            )
            self._recorder.record_tool_execution_result(
                result,
                root_event=context.root_event,
            )
        except Exception:
            self._repository.complete(request, result)
            with self._lock:
                self._skipped_trace_failures += 1
            return result
        self._repository.complete(request, result)
        return result

    def _validate_prepared_request(
        self,
        request: ToolExecutionRequest,
        call: ToolCallItem,
        *,
        item_index: int,
        context: ToolExecutionContext,
        catalog: CapabilityCatalogSnapshot,
        capability_id: str | None,
    ) -> None:
        expected = self._request_for(
            call,
            item_index=item_index,
            context=context,
            catalog=catalog,
            capability_id=capability_id,
        )
        request_payload = request.model_dump(mode="json")
        expected_payload = expected.model_dump(mode="json")
        request_payload.pop("execution_id", None)
        expected_payload.pop("execution_id", None)
        if request_payload != expected_payload:
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The prepared confirmation request no longer matches execution.",
            )

    @staticmethod
    def _result_stops(
        result: ToolExecutionResult,
        registration: CapabilityRegistration | None,
    ) -> bool:
        if result.status in {
            ToolExecutionStatus.CANCELLED,
            ToolExecutionStatus.CONFIRMATION_REQUIRED,
            ToolExecutionStatus.TIMED_OUT,
            ToolExecutionStatus.UNCERTAIN,
        }:
            return True
        return (
            result.status != ToolExecutionStatus.SUCCEEDED
            and registration is not None
            and registration.definition.failure_policy == CapabilityFailurePolicy.STOP
        )

    def _validate_catalog_context(
        self,
        catalog: CapabilityCatalogSnapshot,
        context: ToolExecutionContext,
    ) -> None:
        if context.catalog_snapshot != catalog:
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "The execution context did not use the supplied catalog.",
            )
        if catalog.work_mode_id != context.work_mode.definition.mode_id:
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "The catalog work mode did not match the execution context.",
            )
        if catalog.control_mode != context.control_mode:
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "The catalog control mode did not match the execution context.",
            )

    @staticmethod
    def _request_for(
        call: ToolCallItem,
        *,
        item_index: int,
        context: ToolExecutionContext,
        catalog: CapabilityCatalogSnapshot,
        capability_id: str | None = None,
    ) -> ToolExecutionRequest:
        definition = next(
            (item for item in catalog.capabilities if item.llm_name == call.tool_name),
            None,
        )
        if capability_id is None:
            capability_id = definition.capability_id if definition is not None else None
        return ToolExecutionRequest(
            run_id=context.run_id,
            invocation_id=context.invocation_id,
            tool_call_id=call.tool_call_id,
            provider_call_id=call.provider_call_id,
            item_index=item_index,
            capability_id=capability_id,
            llm_name=call.tool_name,
            side_effect=(definition.side_effect if definition is not None else None),
            arguments=call.arguments,
            arguments_hash=canonical_json_hash(call.arguments),
            catalog_generation=catalog.generation,
            catalog_hash=catalog.catalog_hash,
            runtime_generation=context.runtime_generation,
        )

    def _ensure_running(self) -> None:
        with self._lock:
            if not self._accepting or self._executor is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_EXECUTOR_NOT_RUNNING,
                    "The capability executor is not running.",
                    retryable=True,
                )

    def _require_executor(self) -> ThreadPoolExecutor:
        with self._lock:
            if self._executor is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_EXECUTOR_NOT_RUNNING,
                    "The capability executor is not running.",
                    retryable=True,
                )
            return self._executor
