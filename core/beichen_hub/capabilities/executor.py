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
from contextlib import contextmanager
from datetime import datetime
from typing import Any, Protocol

from jsonschema import Draft202012Validator  # type: ignore[import-untyped]

from core.shared.windows_mxc import MxcNotStarted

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
    HostCommandPlan,
    TERMINAL_CAPABILITIES,
    TERMINAL_SANDBOX_CAPABILITY,
    ToolModelAttachment,
    YichenCaptureToolId,
    build_protocol_invocation_projection,
    can_supply_model_attachments,
    matches_yichen_capture_binding,
)
from ..contracts.protocol_continuation import ProtocolToolContinuation
from ..archive_diagnostics import safe_zip_error_details
from ..diagnostic_evidence import collect_safe_exception_evidence, valid_safe_diagnostic_code
from ..errors import (
    HUB_AGENT_CONFIRMATION_EXPIRED,
    HUB_AGENT_CONFIRMATION_REJECTED,
    HUB_AGENT_CONFIRMATION_APPROVED_FOLLOWUP,
    HUB_AGENT_REPEATED_TOOL_CALL,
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
    HUB_CAPABILITY_UNKNOWN,
    HUB_ENGINEERING_MANAGED_STATE_DENIED,
    HUB_ENGINEERING_HOST_CONFIRMATION_REQUIRED,
    HUB_ENGINEERING_HOST_LOCAL_REQUIRED,
    HUB_ENGINEERING_PATH_OUTSIDE_ROOT,
    HUB_ENGINEERING_REPARSE_POINT_DENIED,
    HUB_ENGINEERING_ROOT_ACCESS_EXPIRED,
    HUB_ENGINEERING_ROOT_ACCESS_REQUIRED,
    HUB_ENGINEERING_ROOT_APPROVAL_UNAVAILABLE,
    HUB_ENGINEERING_ROOT_CORE_APPROVAL_REQUIRED,
    HUB_ENGINEERING_ROOT_READ_ONLY,
    HUB_ENGINEERING_ROOT_REQUEST_INVALID,
    HUB_SEQUENCE_PROTOCOL_UNKNOWN,
    HUB_XINGSHI_TRACE_WRITE_FAILED,
    HubRuntimeError,
)
from ..recovery.self_repair_policy import (
    RecoveryStateProvider,
    active_self_repair_state,
    is_self_repair_capability,
)
from ..public_media import PUBLIC_MEDIA_DISCOVER
from ..public_web import PUBLIC_WEB_CAPABILITY, PUBLIC_WEB_CONVERSATION_CONFIRMATION, PUBLIC_WEB_CONVERSATION_SUBJECT
from ..tool_failure_diagnostics import FAILURE_OUTPUT_FIELDS, failure_output, safe_failure_metadata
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
    ToolExecutionOriginKind,
    ToolResultDeliveryReceipt,
)
from .policy import AllowAllCapabilityPolicy, CapabilityPolicy
from .provider import (
    CapabilityHandlerResult,
    CapabilityRegistration,
    ToolExecutionContext,
)
from .registry import CapabilityRegistry
from ..vision_observer import VISION_OBSERVER_CAPABILITY_IDS, is_vision_observer_context, vision_observer_context_scope
from .approval_review import REVIEW_REQUIRED, ToolApprovalReviews, conversation_binding
from .host_command_approval import (
    TERMINAL_APPROVAL_SCOPE, TerminalApprovalLeases, has_full_host_approval, has_native_host_confirmation,
    is_local_core_approver, local_host_command_scope, pending_host_command_plan,
)
from .public_web import PublicWebApprovals, PublicWebProvider


_DIRECTORY_FAILURE_REASONS = {
    HUB_ENGINEERING_PATH_OUTSIDE_ROOT: "outside_root",
    HUB_ENGINEERING_ROOT_ACCESS_EXPIRED: "lease_expired",
    HUB_ENGINEERING_ROOT_ACCESS_REQUIRED: "lease_required",
    HUB_ENGINEERING_ROOT_APPROVAL_UNAVAILABLE: "native_approval_unavailable",
    HUB_ENGINEERING_ROOT_CORE_APPROVAL_REQUIRED: "native_authority_required",
    HUB_ENGINEERING_ROOT_READ_ONLY: "lease_read_only",
    HUB_ENGINEERING_REPARSE_POINT_DENIED: "reparse_point_denied",
    HUB_ENGINEERING_MANAGED_STATE_DENIED: "managed_state_denied",
}
_ZIP_CAPABILITIES = frozenset({
    "engineering.fs.list_zip", "engineering.fs.read_zip_text", "engineering.fs.extract_zip",
})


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
        host_command_approval_authority: Callable[[ToolExecutionContext], Mapping[str, Any]] | None = None,
        native_host_command_operator: Callable[[ToolExecutionContext], bool] | None = None,
        terminal_software_authorizer: Callable[[], bool] | None = None,
        terminal_approval_clock: Callable[[], float] = time.monotonic,
        approval_reviews: ToolApprovalReviews | None = None,
        execution_outcome_observer: Callable[[ToolExecutionRequest, ToolExecutionResult], None] | None = None,
        tool_group_observer=None,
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
        self._host_command_approval_authority = host_command_approval_authority
        self._native_host_command_operator = native_host_command_operator
        self._terminal_software_authorizer = terminal_software_authorizer
        self._terminal_approvals = TerminalApprovalLeases(terminal_approval_clock)
        self._public_web_approvals = PublicWebApprovals()
        self._approval_reviews = approval_reviews or ToolApprovalReviews()
        self._execution_outcome_observer = execution_outcome_observer
        self._tool_group_observer = tool_group_observer
        self._observed_group_attempts: dict[ExecutionId, tuple[Any, float]] = {}
        self._protocol_continuation_validator = protocol_continuation_validator
        self._lock = threading.RLock()
        self._executor: ThreadPoolExecutor | None = None
        self._accepting = False
        self._active = 0
        self._abandoned = 0
        self._abandoned_running = 0
        self._quarantined_capabilities: dict[str, int] = {}
        self._project_creates: dict[ExecutionId, ToolExecutionRequest] = {}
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
            self._terminal_approvals.clear()
            self._public_web_approvals.clear()
            self._project_creates.clear()
        deadline = time.monotonic() + self.config.shutdown_wait_seconds
        while time.monotonic() < deadline:
            with self._lock:
                if self._active == 0:
                    break
            time.sleep(min(self.config.cancellation_poll_seconds, 0.05))
        if executor is not None:
            executor.shutdown(wait=False, cancel_futures=True)

    def revoke_public_web_approval(self, owner: str, workspace: str, conversation: str) -> None:
        self._public_web_approvals.revoke(owner, workspace, conversation)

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
        repeated_call_ids: frozenset[str] = frozenset(),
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
                reject_repeated=call.tool_call_id in repeated_call_ids and prepared_request is None,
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
        if not 0 <= confirmation_index < len(calls):
            raise ValueError("invalid confirmation batch")
        requests = [
            self._request_for(
                call,
                item_index=item_index,
                context=context,
                catalog=catalog,
            )
            for item_index, call in enumerate(calls)
        ]
        target = requests[confirmation_index]
        if target.is_host_command():
            previous = self._repository.lookup_by_identity(target.run_id, target.tool_call_id)
            plan = pending_host_command_plan(previous) if previous is not None else None
            grant = context.confirmation_grant
            if plan is None or grant is None or grant.host_command_plan_sha256 != plan.digest:
                raise HubRuntimeError(HUB_AGENT_CONFIRMATION_EXPIRED,
                    "The approval no longer matches its durable Windows command preview.")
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
        approved_followup = code == HUB_AGENT_CONFIRMATION_APPROVED_FOLLOWUP
        reason = {
            HUB_AGENT_CONFIRMATION_REJECTED: "confirmation_rejected",
            HUB_AGENT_CONFIRMATION_EXPIRED: "confirmation_expired",
        }.get(code, "unknown")
        replacement = target.model_copy(
            update={
                "status": ToolExecutionStatus.SKIPPED if approved_followup else ToolExecutionStatus.DENIED,
                "error_code": code,
                "error_message": message,
                "output": (
                    {"decision": "accepted", "effect_started": False, "outcome": "approved_followup_pending"}
                    if approved_followup else {
                        **(target.output if isinstance(target.output, dict) else {}),
                        **failure_output("confirmation", reason),
                    }
                ),
                "confirmation_subject": None,
                "finished_at": utc_now(),
            }
        )
        proposed = ToolExecutionResult.model_validate(replacement)
        resolved, changed = self._repository.resolve_confirmation(target, proposed)
        if changed:
            if target.capability_id in {PUBLIC_WEB_CAPABILITY, PUBLIC_MEDIA_DISCOVER}:
                self._public_web_approvals.forget_offer((str(target.run_id), str(target.tool_call_id)))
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
        reject_repeated: bool = False,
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
            if registration is not None and request.is_host_command():
                try:
                    self._validate_host_confirmation_admission(request, context)
                except HubRuntimeError as exc:
                    grant_error = exc
            elif (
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
                        details=failure_output("invocation_grant", "grant_missing"),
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
                                details=failure_output("invocation_grant", "admission_evidence_missing"),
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
                not reject_repeated
                and registration is not None
                and binding.origin_kind.value == "model"
                and not registration.definition.foundational
                and (request.is_host_command() or not context.allow_legacy_model_without_invocation_grant)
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

        observer = is_vision_observer_context(context)
        if observer and (
            request.is_host_command() or capability_id not in VISION_OBSERVER_CAPABILITY_IDS
            or vision_observer_context_scope(context) is None
        ):
            return self._finish(request, self._error_result(request, status=ToolExecutionStatus.DENIED,
                code=HUB_CAPABILITY_POLICY_DENIED, message="Vision observation is limited to its local desktop alert.",
                output=failure_output("policy", "denied")), root_event=context.root_event, stop=True)

        if reject_repeated:
            return self._finish(
                request,
                self._error_result(
                    request,
                    status=ToolExecutionStatus.DENIED,
                    code=HUB_AGENT_REPEATED_TOOL_CALL,
                    message="This exact tool and arguments were not run again after repeated outcomes.",
                    output={"outcome": "not_started", "disposition": "no_effect", "reason": "repeated_tool_call"},
                ),
                root_event=context.root_event,
                stop=False,
            )

        if grant_error is not None:
            facts = safe_failure_metadata(grant_error.details)
            reason = str(facts["failure_reason"]) if facts.get("failure_stage") == "invocation_grant" else "unknown"
            result = self._error_result(
                request,
                status=ToolExecutionStatus.DENIED,
                code=grant_error.code,
                message=grant_error.message,
                output=failure_output("invocation_grant", reason),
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
                output=resolution_error.details or None,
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
                output=failure_output("arguments", "invalid_arguments"),
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=definition.failure_policy == CapabilityFailurePolicy.STOP,
            )

        if request.capability_id in TERMINAL_CAPABILITIES:
            caller = context.execution_caller_binding()
            if (caller.origin_kind != ToolExecutionOriginKind.MODEL or caller.origin_operation_id is not None
                    or caller.parent_operation_id is not None
                    or context.monitoring_parent_invocation_id is not None
                    or request.llm_name not in (context.invocation_grants or {})
                    or context.provider_invocation_admitted_at is None):
                result = self._error_result(request, status=ToolExecutionStatus.DENIED,
                    code=HUB_ENGINEERING_HOST_LOCAL_REQUIRED,
                    message="The terminal requires a directly disclosed tool call in the current local Beichen conversation.",
                    output={"outcome": "not_started", "disposition": "no_effect"})
                return self._finish(request, result, root_event=context.root_event, stop=True)

        policy_decision = None
        try:
            if request.is_host_command():
                # Do not materialize a local path preview for a caller who has
                # neither the existing process grant nor a live desktop action.
                decision = self._policy.evaluate(request, definition, context)
                if decision.outcome == CapabilityPolicyOutcome.ALLOW:
                    if local_host_command_scope(context) is None or not self._has_live_host_command_operator(context):
                        decision = CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY,
                            code=HUB_ENGINEERING_HOST_LOCAL_REQUIRED,
                            message="Native command profiles require a fresh action in the main desktop conversation.")
                    elif registration.guard is not None:
                        decision = registration.guard.evaluate(request, definition, context)
            else:
                decision = (registration.guard.evaluate(request, definition, context)
                            if registration.guard is not None else None)
                if decision is None or decision.outcome != CapabilityPolicyOutcome.DENY:
                    policy_decision = self._policy.evaluate(request, definition, context)
                    # A handler's confirmation request must never mask a hard deny.
                    if (decision is None or decision.outcome == CapabilityPolicyOutcome.ALLOW
                            or policy_decision.outcome == CapabilityPolicyOutcome.DENY):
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
                output=(self._handler_error_output(request, exc) if gateway_failure
                        else failure_output("policy", "evaluation_failed")),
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
        if observer and decision.outcome != CapabilityPolicyOutcome.ALLOW:
            # A private observer cannot begin a human or automatic approval flow.
            return self._finish(request, self._error_result(request, status=ToolExecutionStatus.DENIED,
                code=decision.code if decision.outcome == CapabilityPolicyOutcome.DENY and decision.code else HUB_CAPABILITY_POLICY_DENIED,
                message="Vision observation cannot request additional authority.", output=failure_output("policy", "denied")),
                root_event=context.root_event, stop=True)
        if decision.outcome == CapabilityPolicyOutcome.DENY:
            result = self._error_result(
                request,
                status=ToolExecutionStatus.DENIED,
                code=decision.code or HUB_CAPABILITY_POLICY_DENIED,
                message=decision.message or "Capability policy denied execution.",
                output=failure_output("policy", "denied"),
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=definition.failure_policy == CapabilityFailurePolicy.STOP,
            )
        if request.is_host_command():
            confirmation = context.confirmation_grant
            exact_approved_followup = (
                context.confirmation_followup_call_id is not None
                and confirmation is not None and confirmation.host_command_plan_sha256 is not None
                and request.tool_call_id == confirmation.tool_call_id
                and request.capability_id == confirmation.capability_id
                and request.arguments_hash == confirmation.arguments_hash
            )
            return self._decide_host_command(request, registration, context,
                plan=decision.host_command_plan, subject=decision.confirmation_subject,
                resuming=prepared_request is not None or exact_approved_followup)
        if decision.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION:
            try:
                review_reference = (self._approval_reviews.validate_record(request.arguments, context)
                    if definition.capability_id == "beichen.tool_approval.review"
                    else self._approval_reviews.claim(request, definition, context))
            except HubRuntimeError as exc:
                reason = {
                    "HUB-CAPABILITY-APPROVAL-REVIEW-INVALID": "review_invalid",
                    "HUB-CAPABILITY-APPROVAL-REVIEW-UNAVAILABLE": "review_unavailable",
                }.get(exc.code, "unknown")
                return self._finish(request, self._error_result(request,
                    status=ToolExecutionStatus.FAILED, code=exc.code, message=str(exc),
                    output=failure_output("confirmation", reason)),
                    root_event=context.root_event, stop=True)
            if not review_reference:
                result = self._error_result(request, status=ToolExecutionStatus.FAILED,
                    code=REVIEW_REQUIRED,
                    message="No effect was started. This approval request needs a caller-bound self-review before any human or automatic approval.",
                    output={**self._approval_reviews.require(request, definition, context),
                            **failure_output("confirmation", "review_required")})
                return self._finish(request, result, root_event=context.root_event, stop=True)
            if (request.capability_id in {PUBLIC_WEB_CAPABILITY, PUBLIC_MEDIA_DISCOVER}
                    and isinstance(registration.guard, PublicWebProvider)):
                return self._decide_public_web(request, registration, context, registration.guard, review_reference,
                    can_offer_scope=policy_decision is not None and policy_decision.outcome == CapabilityPolicyOutcome.ALLOW)
            automatic = False
            if (context.confirmation_followup_call_id is None and not registration.manual_confirmation_only
                    and self._automatic_tool_approval is not None):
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
                output=failure_output("confirmation", "confirmation_required"),
            )
            return self._finish(
                request,
                result,
                root_event=context.root_event,
                stop=True,
            )

        if context.confirmation_followup_call_id is not None and not context.authorize_confirmation(request):
            result = self._error_result(request, status=ToolExecutionStatus.DENIED,
                code=HUB_AGENT_CONFIRMATION_EXPIRED,
                message="The bound approval was no longer available before dispatch.",
                output=failure_output("confirmation", "confirmation_expired"))
            return self._finish(request, result, root_event=context.root_event, stop=True)

        return self._run_handler(
            request,
            registration,
            context,
        )

    def _decide_public_web(
        self, request: ToolExecutionRequest, registration: CapabilityRegistration, context: ToolExecutionContext,
        provider: PublicWebProvider, review_reference: str, *, can_offer_scope: bool,
    ) -> tuple[ToolExecutionResult, bool]:
        try:
            generation = provider.site_policy_generation(request.arguments, context)
        except HubRuntimeError as error:
            result = self._error_result(request, status=ToolExecutionStatus.DENIED,
                code=error.code, message=error.message, output=failure_output("policy", "denied"))
            return self._finish(request, result, root_event=context.root_event, stop=True)

        approvals = self._public_web_approvals
        scope = provider.local_scope(context) if can_offer_scope else None
        execution_id = str(request.execution_id)
        # Reopening a pending tool allocates a new execution ID. The one-shot
        # grant and reopened record still bind the original Run and tool call.
        offer_key = (str(request.run_id), str(request.tool_call_id))
        confirmed = context.authorize_confirmation(request)
        source_id = None
        if confirmed:
            if not context.public_web_conversation_confirmed:
                # Old cards and mutation-free fallback prompts authorize only their exact URL.
                return self._run_approved_handler(request, registration, context, review_reference, automatic=False)
            if (scope is not None and generation is not None and has_native_host_confirmation(context)
                    and approvals.is_current_offer(offer_key, scope, generation)):
                source_id = execution_id
        elif scope is not None and generation is not None:
            source_id = approvals.active(scope, generation)

        if source_id is not None:
            assert scope is not None and generation is not None

            def assert_current(executing: ToolExecutionRequest) -> int:
                if (executing is not request or provider.local_scope(context) != scope
                        or self._registry.generation != request.catalog_generation
                        or self._policy.evaluate(request, registration.definition, context).outcome != CapabilityPolicyOutcome.ALLOW
                        or (confirmed and not has_native_host_confirmation(context))):
                    raise HubRuntimeError(HUB_AGENT_CONFIRMATION_EXPIRED, "公开网页读取授权已变化，未读取。")
                # This fence runs only in the audited handler, never from the
                # model's tool input or just from an approval preview.
                allowed = (approvals.activate(offer_key, scope, generation, execution_id) if confirmed
                           else approvals.active(scope, generation) == source_id)
                if not allowed:
                    raise HubRuntimeError(HUB_AGENT_CONFIRMATION_EXPIRED, "公开网页读取授权已撤回，未读取。")
                return generation

            return self._run_approved_handler(request, registration,
                replace(context, assert_public_web_authorized=assert_current), review_reference, automatic=False,
                approval_basis="native_public_web_grant" if confirmed else "native_public_web_scope",
                source_approval_execution_id=None if confirmed else source_id)

        if scope is not None and generation is not None:
            approvals.offer(offer_key, scope, generation)
            decision = self._error_result(request, status=ToolExecutionStatus.CONFIRMATION_REQUIRED,
                code=PUBLIC_WEB_CONVERSATION_CONFIRMATION, message="需要本人批准本对话联网搜索与读取公开网页。",
                confirmation_subject=PUBLIC_WEB_CONVERSATION_SUBJECT,
                output=failure_output("confirmation", "confirmation_required"))
        else:
            approvals.forget_offer(offer_key)
            exact = provider.evaluate(request, registration.definition, context)
            decision = self._error_result(request, status=(ToolExecutionStatus.CONFIRMATION_REQUIRED
                if exact.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION else ToolExecutionStatus.DENIED),
                code=exact.code or HUB_CAPABILITY_CONFIRMATION_REQUIRED, message=exact.message or "需确认当前网页读取。",
                confirmation_subject=exact.confirmation_subject,
                output=failure_output("confirmation", "confirmation_required")
                if exact.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION else failure_output("policy", "denied"))
        return self._finish(request, decision, root_event=context.root_event, stop=True)

    def _validate_host_confirmation_admission(self, request: ToolExecutionRequest, context: ToolExecutionContext) -> None:
        confirmation = context.confirmation_grant
        if confirmation is None or confirmation.tool_call_id != request.tool_call_id:
            raise HubRuntimeError(HUB_CAPABILITY_CATALOG_MISMATCH,
                "A skipped unsandboxed command needs a new, independently admitted tool call.",
                details=failure_output("invocation_grant", "grant_missing"))
        if context.execution_caller_binding().origin_kind.value == "model":
            grant = (context.invocation_grants or {}).get(request.llm_name)
            admitted_at = context.provider_invocation_admitted_at
            if grant is None or admitted_at is None:
                raise HubRuntimeError(HUB_CAPABILITY_CATALOG_MISMATCH,
                    "The unsandboxed command lost its original provider admission.",
                    details=failure_output("invocation_grant", "grant_missing"))
            self._repository.validate_confirmation_disclosure(request, grant=grant, admitted_at=admitted_at,
                require_consumed=True)

    def _has_full_host_approval(self, context: ToolExecutionContext) -> bool:
        try:
            reader = self._host_command_approval_authority
            facts = reader(context) if reader is not None else None
            return isinstance(facts, Mapping) and has_full_host_approval(context, facts)
        except Exception:
            return False

    def _has_live_host_command_operator(self, context: ToolExecutionContext) -> bool:
        try:
            verify = self._native_host_command_operator
            return verify is not None and verify(context) is True
        except Exception:
            return False

    def _terminal_software_authorized(self) -> bool:
        try:
            verify = self._terminal_software_authorizer
            return verify is not None and verify() is True
        except Exception:
            return False

    def _terminal_lease_key(self, context: ToolExecutionContext, plan: HostCommandPlan) -> tuple[object, ...] | None:
        try:
            reader = self._host_command_approval_authority
            facts = reader(context) if reader is not None else None
            scope = local_host_command_scope(context)
            if scope is None or not isinstance(facts, Mapping) or not is_local_core_approver(context, facts):
                return None
            return (scope, conversation_binding(context), context.control_mode.value,
                    facts["actor_person_id"], facts["governance_revision"],
                    plan.execution, plan.sandbox_access, plan.profile, plan.cwd, plan.argv[0][0], plan.runtime_sha256)
        except Exception:
            return None

    def _decide_host_command(self, request: ToolExecutionRequest, registration: CapabilityRegistration,
            context: ToolExecutionContext, *, plan: HostCommandPlan | None, subject: str | None,
            resuming: bool) -> tuple[ToolExecutionResult, bool]:
        scope = local_host_command_scope(context)
        terminal = request.capability_id in TERMINAL_CAPABILITIES
        sandboxed = request.capability_id == TERMINAL_SANDBOX_CAPABILITY
        if (plan is None or scope is None or subject is None
                or sandboxed != (plan.execution == "sandboxed")
                or sandboxed != (plan.sandbox_access is not None)
                or terminal != (plan.approval_scope == TERMINAL_APPROVAL_SCOPE)):
            result = self._error_result(request, status=ToolExecutionStatus.DENIED,
                code=HUB_CAPABILITY_POLICY_DENIED, message="No verified Windows command plan was approved.",
                output={"outcome": "not_started", "disposition": "no_effect"})
            return self._finish(request, result, root_event=context.root_event, stop=True)

        automatic = False
        approval_basis = None
        lease_key = None
        lease_id = None
        lease_epoch = self._terminal_approvals.epoch() if terminal else 0
        digest = plan.digest
        if resuming:
            grant = context.confirmation_grant
            if (grant is None or grant.host_command_plan_sha256 != digest
                    or not has_native_host_confirmation(context) or not context.authorize_confirmation(request)):
                result = self._error_result(request, status=ToolExecutionStatus.DENIED,
                    code=HUB_AGENT_CONFIRMATION_EXPIRED,
                    message="The native approval or its exact Windows command plan changed. No command was started.",
                    output={"outcome": "not_started", "disposition": "no_effect"})
                return self._finish(request, result, root_event=context.root_event, stop=True)
        if terminal:
            automatic = not resuming and self._terminal_software_authorized()
            if automatic:
                approval_basis = "beichen_core"
            else:
                lease_key = self._terminal_lease_key(context, plan)
                if lease_key is None:
                    result = self._error_result(request, status=ToolExecutionStatus.DENIED,
                        code="HUB-ENGINEERING-TERMINAL-CORE-APPROVAL-REQUIRED",
                        message="Use an authenticated local core-administrator conversation to approve the terminal. No process was started.",
                        output={"outcome": "not_started", "disposition": "no_effect"})
                    return self._finish(request, result, root_event=context.root_event, stop=True)
                if resuming:
                    approval_basis = "native_terminal_grant"
                else:
                    lease_id = self._terminal_approvals.active(lease_key)
                    if lease_id is not None:
                        approval_basis = "native_terminal_lease"
        elif not resuming:
            automatic = self._has_full_host_approval(context)

        if not (resuming or automatic or lease_id is not None):
            result = self._error_result(request, status=ToolExecutionStatus.CONFIRMATION_REQUIRED,
                code=HUB_ENGINEERING_HOST_CONFIRMATION_REQUIRED,
                message="This Windows command requires local core approval." if sandboxed else
                        "Running outside the Windows sandbox requires local human approval.",
                confirmation_subject=subject,
                output={**failure_output("confirmation", "confirmation_required"),
                        "command_preview": plan.model_dump(mode="json", exclude_none=True)})
            return self._finish(request, result, root_event=context.root_event, stop=True)

        def assert_current() -> None:
            if context.is_cancelled() or context.begin_effect() is not None:
                raise MxcNotStarted("cancelled_before_dispatch")
            if (local_host_command_scope(context) != scope
                    or canonical_json_hash(request.arguments) != request.arguments_hash
                    or (resuming and not has_native_host_confirmation(context))):
                raise MxcNotStarted("host_command_approval_changed")
            try:
                current = self._policy.evaluate(request, registration.definition, context)
            except Exception as exc:
                raise MxcNotStarted("host_command_authority_unavailable") from exc
            if (current.outcome != CapabilityPolicyOutcome.ALLOW
                    or not self._has_live_host_command_operator(context)):
                raise MxcNotStarted("host_command_authority_revoked")
            if resuming and not has_native_host_confirmation(context):
                raise MxcNotStarted("host_command_approval_expired")
            if terminal:
                if self._terminal_approvals.epoch() != lease_epoch:
                    raise MxcNotStarted("terminal_runtime_changed")
                if automatic:
                    if not self._terminal_software_authorized():
                        raise MxcNotStarted("terminal_beichen_core_revoked")
                elif (lease_key is None or self._terminal_lease_key(context, plan) != lease_key
                      or (not resuming and self._terminal_approvals.active(lease_key) != lease_id)):
                    raise MxcNotStarted("terminal_approval_expired_or_revoked")
            elif automatic and not self._has_full_host_approval(context):
                raise MxcNotStarted("host_command_authority_revoked")

        result, stop = self._run_approved_handler(request, registration,
            replace(context, approved_host_command=plan, assert_host_command_authorized=assert_current),
            review_reference=None, automatic=automatic, approval_basis=approval_basis,
            source_approval_execution_id=lease_id)
        # This is after the effect receipt and terminal result were recorded. A
        # timed-out, cancelled, or uncertain process cannot issue or renew a lease.
        approval_id = str(request.execution_id) if resuming else lease_id
        if (lease_key is not None and approval_id is not None and result.status == ToolExecutionStatus.SUCCEEDED
                and not context.is_cancelled()):
            self._terminal_approvals.complete(lease_key, epoch=lease_epoch,
                approval_id=approval_id, first=resuming)
        return result, stop

    def _run_approved_handler(self, request: ToolExecutionRequest, registration: CapabilityRegistration,
            context: ToolExecutionContext, review_reference: str | None, *, automatic: bool,
            approval_basis: str | None = None,
            source_approval_execution_id: str | None = None) -> tuple[ToolExecutionResult, bool]:
        formal_trace = (context.source.adapter == "xingshi_formal"
            or (context.root_event is not None and context.root_event.source.adapter == "xingshi_formal"))
        unavailable_message = (
            "Formal-task debug traces cannot supply the required durable approval audit. No effect was started. Request any necessary approved operation separately from a native conversation."
            if formal_trace else
            "The approval decision could not be durably recorded. No effect was started; request and review the target again.")
        plan = context.approved_host_command
        if plan is not None and not formal_trace:
            unavailable_message = "The approval could not be recorded. No Windows command was started."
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
                "review_reference":review_reference,
                "approval_mode":("leased" if source_approval_execution_id is not None
                                 else "automatic" if automatic else "human"),
                "approved":True, "caller":list(conversation_binding(context)),
                "effect_started":False, "execution_receipt_required":True,
                **({"source_approval_execution_id": source_approval_execution_id}
                   if source_approval_execution_id is not None else {}),
                **({"execution": plan.execution, "command_preview_sha256": plan.digest} if plan is not None else {}),
                **({"approval_basis": approval_basis or ("explicit_full" if automatic else "native_human")}
                   if plan is not None or approval_basis is not None else {}),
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
                details=failure_output("invocation_grant", "grant_missing"),
            )
        grant = grants.get(request.llm_name)
        if grant is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "The provider tool call did not carry its invocation grant.",
                details=failure_output("invocation_grant", "grant_missing"),
            )
        admitted_at = context.provider_invocation_admitted_at
        if admitted_at is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "The invocation grant lacks provider admission evidence.",
                details=failure_output("invocation_grant", "admission_evidence_missing"),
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
        scope_mismatch = (
            grant.catalog_generation != request.catalog_generation
            or grant.catalog_hash != request.catalog_hash
            or grant.work_mode_id != context.work_mode.definition.mode_id
            or grant.control_mode != context.control_mode
            or grant.run_id != request.run_id
            or grant.invocation_id != request.invocation_id
            or grant.logical_work_thread_id
            != (thread.thread_id if thread is not None else None)
            or grant.logical_work_thread_generation
            != (thread.generation if thread is not None else None)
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
        definition_mismatch = (
            grant.capability_id != definition.capability_id
            or grant.llm_name != definition.llm_name
            or grant.definition_hash != definition.definition_hash
        )
        if scope_mismatch or definition_mismatch or not (grant.issued_at <= admitted_at < grant.expires_at):
            reason = "unknown"
            if scope_mismatch:
                reason = "scope_mismatch"
            elif definition_mismatch:
                reason = "definition_invalid"
            elif grant.expires_at <= admitted_at:
                reason = "grant_expired"
            raise HubRuntimeError(
                HUB_CAPABILITY_CATALOG_MISMATCH,
                "The invocation grant did not match the frozen execution context.",
                details=failure_output("invocation_grant", reason),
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
                    details=failure_output("invocation_grant", "projection_mismatch"),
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
        group = None
        observer = self._tool_group_observer
        if observer is not None:
            try:
                group = observer.capture_group(registration, context)
            except Exception:
                observer.gap()
        handler_context = replace(context, current_execution_id=request.execution_id, current_execution_request=request)
        timeout_seconds = registration.definition.timeout_seconds or self.config.default_timeout_seconds
        host_deadline = None
        from core.shared.project_skill_file_wire import CREATE_CAPABILITY
        project_create = request.capability_id == CREATE_CAPABILITY
        if project_create:
            host_deadline = time.monotonic() + timeout_seconds
            @contextmanager
            def hold_exact(call):
                with self._lock:
                    def check():
                        if (not self._accepting or self._project_creates.get(request.execution_id) is not request
                                or call is not request or time.monotonic() >= host_deadline or context.is_cancelled()):
                            raise ValueError("Project Skill execution is no longer current")
                        return host_deadline - time.monotonic()
                    check()
                    yield check
            handler_context = replace(handler_context, _project_create_hold=hold_exact)
        if context.approved_host_command is not None and context.assert_host_command_authorized is not None:
            # The effect thread must see the same outer timeout even if it is
            # blocked on a native authorization check when the waiter exits.
            host_deadline = time.monotonic() + timeout_seconds
            assert_authorized = context.assert_host_command_authorized

            def handler_cancelled() -> bool:
                return time.monotonic() >= host_deadline or context.is_cancelled()

            def assert_before_resume() -> None:
                if handler_cancelled():
                    raise MxcNotStarted("cancelled_before_dispatch")
                assert_authorized()
                if handler_cancelled():
                    raise MxcNotStarted("cancelled_before_dispatch")

            handler_context = replace(handler_context, cancellation_check=handler_cancelled,
                assert_host_command_authorized=assert_before_resume)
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
                try:
                    observed_start = time.monotonic() if group is not None else None
                    if project_create:
                        self._project_creates[request.execution_id] = request
                    future = executor.submit(
                        registration.handler.execute,
                        request.arguments,
                        handler_context,
                    )
                except Exception:
                    self._project_creates.pop(request.execution_id, None)
                    if group is not None:
                        observer.gap()
                    raise
                self._active += 1
                # This lock orders successful dispatches and group admissions;
                # this caller cannot publish a terminal before enqueueing one.
                if group is not None:
                    try:
                        observer.admitted(str(request.execution_id), group)
                        self._observed_group_attempts[request.execution_id] = (group[2], observed_start)
                    except Exception:
                        observer.gap()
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
        deadline = host_deadline if host_deadline is not None else time.monotonic() + timeout_seconds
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
            error_output = self._handler_error_output(request, exc) if isinstance(exc, HubRuntimeError) else None
            if context.approved_host_command is not None:
                # A failed projection does not imply a failed or absent effect.
                # Only the host adapter reports verified pre-start or bounded results.
                try:
                    bounded = (error_output is not None and error_output.get("execution") == "unsandboxed"
                               and len(self._canonical_bytes(error_output)) <= self.config.max_result_bytes)
                except (TypeError, ValueError):
                    bounded = False
                if not bounded:
                    return self._finish(request, self._trace_uncertain(request), root_event=context.root_event, stop=True)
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
                output=error_output,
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
                    self._project_creates.pop(request.execution_id, None)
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
                    or not can_supply_model_attachments(registration.definition.capability_id, output, model_attachments)
                ):
                    validation_error = (
                        HUB_CAPABILITY_RESULT_INVALID,
                        "The capability is not a trusted producer of these model attachments.",
                    )
                if validation_error is None and capture_tool_id is not None and not matches_yichen_capture_binding(
                    capture_tool_id, registration.definition.capability_id, output,
                    len(response_attachments), request.tool_call_id,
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
            if protocol_continuation is not None or context.approved_host_command is not None:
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
        if context.approved_host_command is not None and effect_receipt is None:
            return self._finish(request, self._trace_uncertain(request), root_event=context.root_event, stop=True)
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
            uncertain = (
                result if result.status == ToolExecutionStatus.UNCERTAIN
                else self._trace_uncertain(request)
            )
            self._repository.complete(request, uncertain)
            self._observe_completed(request, uncertain)
            return uncertain, True
        self._repository.complete(request, result)
        self._observe_completed(request, result)
        return result, stop

    def _observe_completed(self, request: ToolExecutionRequest, result: ToolExecutionResult) -> None:
        self._approval_reviews.finish(request, result.status.value)
        if (request.capability_id in {PUBLIC_WEB_CAPABILITY, PUBLIC_MEDIA_DISCOVER}
                and result.status != ToolExecutionStatus.CONFIRMATION_REQUIRED):
            self._public_web_approvals.forget_offer((str(request.run_id), str(request.tool_call_id)))
        with self._lock:
            observed = self._observed_group_attempts.pop(request.execution_id, None)
        if observed is not None:
            try:
                link, started = observed
                self._tool_group_observer.terminal(result, link, int((time.monotonic() - started) * 1000))
            except Exception:
                self._tool_group_observer.gap()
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
            self._project_creates.pop(request.execution_id, None)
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
            saved = False
            diagnostic_failed = False
            try:
                self._repository.record_late_result(request, payload)
                saved = True
            except Exception:
                diagnostic_failed = True
            try:
                self._recorder.record_tool_late_result(
                    request,
                    payload,
                    root_event=root_event,
                )
            except Exception:
                diagnostic_failed = True
            with self._lock:
                if saved:
                    self._late_results += 1
                if diagnostic_failed:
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
    def _handler_error_output(request: ToolExecutionRequest, error: HubRuntimeError) -> dict[str, Any] | None:
        if request.capability_id in _ZIP_CAPABILITIES:
            output: dict[str, Any] = dict(safe_zip_error_details(error.details))
            if output:
                output["recovery_hint"] = (
                    "Resolve the reported archive or text issue, or use a verified readable source. "
                    "Do not repeat this operation on unchanged input or assume a wider directory grant fixes it."
                )
        else:
            # Preserve established domain details; only the executor emits the
            # reserved host failure fields.
            output = {key: value for key, value in error.details.items() if key not in FAILURE_OUTPUT_FIELDS}
        directory_reason = _DIRECTORY_FAILURE_REASONS.get(error.code)
        if directory_reason is not None:
            output.update(failure_output("directory_access", directory_reason))
        elif error.code == HUB_ENGINEERING_ROOT_REQUEST_INVALID:
            output.update(failure_output("arguments", "invalid_arguments"))
        elif (
            request.capability_id in {"beichen.describe_capability", "beichen.sequence.describe_protocol"}
            and error.code in {HUB_CAPABILITY_UNKNOWN, HUB_SEQUENCE_PROTOCOL_UNKNOWN}
        ):
            output.update(failure_output("catalog", "not_in_visible_catalog"))
        return output or None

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
        if request.is_host_command():
            mode = "sandboxed" if request.capability_id == TERMINAL_SANDBOX_CAPABILITY else "unsandboxed"
            return self._error_result(request, status=ToolExecutionStatus.UNCERTAIN,
                code=HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                message=f"The {mode} Windows command result could not be verified. Do not replay it.",
                output={"execution": mode, "outcome": "unknown"})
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
        if result.error_code == HUB_AGENT_REPEATED_TOOL_CALL:
            return False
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
        context_catalog = context.catalog_snapshot
        if context_catalog.d3_omissions != catalog.d3_omissions:
            # Diagnostic observations must not add an execution gate. Retain
            # the full prior comparison for every authoritative field.
            context_catalog = context_catalog.model_copy(update={"d3_omissions": catalog.d3_omissions})
        if context_catalog != catalog:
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
