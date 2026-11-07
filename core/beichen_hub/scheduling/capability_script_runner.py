"""Free-plan runner backed by the existing Module 3 capability executor."""

from __future__ import annotations

import hashlib
from datetime import datetime
from typing import Any

from core.automation.free_plan_script_port import (
    FreePlanScriptExecutionStatus,
    FreePlanScriptRequest,
    FreePlanScriptRunnerOutcome,
    decode_frozen_capability_call,
)

from ..automation_event_policy import (
    AUTOMATION_ACTOR,
    AUTOMATION_SOURCE_INSTANCE,
    AUTOMATION_SOURCE_MODULE,
)
from ..capabilities.execution_evidence import (
    ToolExecutionCallerBinding,
    ToolExecutionOriginKind,
)
from ..capabilities.executor import CapabilityExecutor
from ..capabilities.provider import ToolExecutionContext
from ..capabilities.registry import CapabilityRegistry
from ..contracts import (
    ActorKind,
    ActorReference,
    EventType,
    ExecutionContext,
    InboundEvent,
    ScheduledTaskTriggerPayload,
    SessionContext,
    SessionScope,
    SourceContext,
    TextContentPart,
    ToolCallItem,
    ToolExecutionStatus,
    utc_now,
)
from ..errors import HubRuntimeError
from ..prompting.persona_store import PersonaStateStore


class CapabilityFreePlanScriptRunner:
    """Execute one frozen capability call without invoking an LLM.

    This adapter deliberately accepts capability IDs and JSON arguments only.
    It cannot load Python, invoke a shell, or establish a second tool runtime.
    """

    def __init__(
        self,
        *,
        registry: CapabilityRegistry,
        executor: CapabilityExecutor,
        persona_store: PersonaStateStore,
    ) -> None:
        self._registry = registry
        self._executor = executor
        self._persona_store = persona_store

    def run(self, request: FreePlanScriptRequest) -> FreePlanScriptRunnerOutcome:
        if not isinstance(request.execution, ExecutionContext):
            return _blocked(
                "free_plan_execution_context_missing",
                "The plan does not contain a valid execution control mode.",
            )

        frozen_call = decode_frozen_capability_call(request.script_content)
        capability_id = frozen_call["capability_id"]
        arguments = frozen_call["arguments"]
        scope_key = f"beichen-automation:{request.schedule_id}"
        try:
            work_mode = self._persona_store.resolve_work_mode(scope_key)
            catalog = self._registry.snapshot(
                work_mode,
                request.execution.control_mode,
            )
        except HubRuntimeError as exc:
            return _failed(exc.code, str(exc))
        except Exception as exc:
            return _failed(
                "free_plan_current_catalog_unavailable",
                f"The current capability catalog is unavailable: {type(exc).__name__}.",
            )

        definition = next(
            (
                item
                for item in catalog.capabilities
                if item.capability_id == capability_id
            ),
            None,
        )
        if definition is None:
            return _blocked(
                "free_plan_capability_not_visible",
                "The target capability is not visible in Beichen's current catalog.",
            )

        root_event = _root_event(request)
        run_id, invocation_id, tool_call_id = _execution_identity(request)
        caller = ToolExecutionCallerBinding(
            origin_kind=ToolExecutionOriginKind.AUTOMATION,
            source_adapter=root_event.source.adapter,
            source_instance_id=root_event.source.instance_id,
            trusted_binding_ref=f"free-plan:{request.operation_id}",
            origin_operation_id=request.operation_id,
        )
        context = ToolExecutionContext(
            run_id=run_id,
            invocation_id=invocation_id,
            event_id=root_event.event_id,
            source=root_event.source,
            actor=root_event.actor,
            session=root_event.session,
            control_mode=request.execution.control_mode,
            work_mode=work_mode,
            work_mode_scope_key=scope_key,
            catalog_snapshot=catalog,
            reply_target=None,
            cancellation_check=lambda: False,
            execution_context=request.execution,
            root_event=root_event,
            caller_binding=caller,
        )
        try:
            batch = self._executor.execute_ordered(
                [
                    ToolCallItem(
                        tool_call_id=tool_call_id,
                        tool_name=definition.llm_name,
                        arguments=arguments,
                    )
                ],
                catalog=catalog,
                context=context,
            )
        except HubRuntimeError as exc:
            return _failed(exc.code, str(exc))
        except Exception as exc:
            return _failed(
                "free_plan_capability_executor_failed",
                f"The capability executor failed: {type(exc).__name__}.",
            )

        return _outcome_from_result(batch.results[0])

    def reconcile(
        self,
        request: FreePlanScriptRequest,
    ) -> FreePlanScriptRunnerOutcome | None:
        """Read the original durable result without using today's catalog."""

        run_id, _, tool_call_id = _execution_identity(request)
        try:
            result = self._executor.lookup_existing(run_id, tool_call_id)
        except Exception as exc:
            return FreePlanScriptRunnerOutcome(
                status=FreePlanScriptExecutionStatus.EFFECT_UNKNOWN,
                reason_code="free_plan_reconciliation_evidence_unreadable",
                message=(
                    "The started capability call has no readable terminal evidence: "
                    f"{type(exc).__name__}."
                ),
            )
        if result is None:
            return None
        return _outcome_from_result(result)


def _root_event(request: FreePlanScriptRequest) -> InboundEvent:
    occurred_at = (
        request.scheduled_for
        if isinstance(request.scheduled_for, datetime)
        else utc_now()
    )
    event_id = _deterministic_id("evt", request.operation_id)
    metadata = {
        "trusted_internal_event": True,
        "beichen_automation_task": True,
        "schedule_id": request.schedule_id,
        "plan_revision": request.schedule_revision,
        "occurrence_key": request.occurrence_key,
        "operation_id": request.operation_id,
        "scheduled_for": occurred_at.isoformat(),
        "missed_scheduled_for": [
            value.isoformat() if isinstance(value, datetime) else str(value)
            for value in request.missed_scheduled_for
        ],
        "missed_count": len(request.missed_scheduled_for),
    }
    if request.make_up_instructions:
        metadata["make_up_instructions"] = request.make_up_instructions
    if request.goal:
        metadata["goal"] = request.goal
    return InboundEvent(
        event_id=event_id,
        deduplication_key=f"free-plan-capability:{request.operation_id}",
        event_type=EventType.SCHEDULED_TASK_TRIGGER,
        occurred_at=occurred_at,
        source=SourceContext(
            adapter="beichen_internal",
            instance_id=AUTOMATION_SOURCE_INSTANCE,
            module_id=AUTOMATION_SOURCE_MODULE,
            external_event_id=request.occurrence_key,
            metadata=metadata,
        ),
        actor=ActorReference(
            kind=ActorKind.SERVICE,
            external_id=AUTOMATION_ACTOR,
            display_name="北辰自动化任务",
        ),
        session=SessionContext(
            session_id=f"automation:{request.schedule_id}",
            scope=SessionScope.INTERNAL,
            external_id=request.schedule_id,
            thread_id=request.occurrence_key,
        ),
        execution=request.execution,
        payload=ScheduledTaskTriggerPayload(
            schedule_id=request.schedule_id,
            scheduled_for=occurred_at,
            content=[TextContentPart(text=request.goal or "执行已冻结的自动化能力调用。")],
            metadata=metadata,
        ),
        metadata=metadata,
    )


def _deterministic_id(prefix: str, operation_id: str) -> str:
    digest = hashlib.sha256(f"{prefix}:{operation_id}".encode("utf-8")).hexdigest()
    return f"{prefix}_{digest[:32]}"


def _execution_identity(request: FreePlanScriptRequest) -> tuple[str, str, str]:
    operation_id = request.operation_id
    return (
        _deterministic_id("run", operation_id),
        _deterministic_id("inv", operation_id),
        _deterministic_id("call", operation_id),
    )


def _outcome_from_result(result: Any) -> FreePlanScriptRunnerOutcome:
    receipt = {
        "capability_id": result.capability_id,
        "catalog_generation": result.catalog_generation,
        "execution_id": result.execution_id,
        "tool_status": result.status.value,
    }
    code = result.error_code or "free_plan_capability_succeeded"
    message = result.error_message or "The frozen capability call completed."
    if result.status == ToolExecutionStatus.SUCCEEDED:
        return FreePlanScriptRunnerOutcome(
            status=FreePlanScriptExecutionStatus.SUCCEEDED,
            reason_code=code,
            message=message,
            output=result.output,
            receipt=receipt,
        )
    if result.status in {
        ToolExecutionStatus.TIMED_OUT,
        ToolExecutionStatus.UNCERTAIN,
    }:
        return FreePlanScriptRunnerOutcome(
            status=FreePlanScriptExecutionStatus.EFFECT_UNKNOWN,
            reason_code=code,
            message=message,
            receipt=receipt,
        )
    if result.status in {
        ToolExecutionStatus.DENIED,
        ToolExecutionStatus.CONFIRMATION_REQUIRED,
        ToolExecutionStatus.CANCELLED,
        ToolExecutionStatus.SKIPPED,
    }:
        return FreePlanScriptRunnerOutcome(
            status=FreePlanScriptExecutionStatus.BLOCKED,
            reason_code=code,
            message=message,
            receipt=receipt,
        )
    return FreePlanScriptRunnerOutcome(
        status=FreePlanScriptExecutionStatus.FAILED,
        reason_code=code,
        message=message,
        receipt=receipt,
    )


def _blocked(code: str, message: str) -> FreePlanScriptRunnerOutcome:
    return FreePlanScriptRunnerOutcome(
        status=FreePlanScriptExecutionStatus.BLOCKED,
        reason_code=code,
        message=message,
    )


def _failed(code: str, message: str) -> FreePlanScriptRunnerOutcome:
    return FreePlanScriptRunnerOutcome(
        status=FreePlanScriptExecutionStatus.FAILED,
        reason_code=code,
        message=message,
    )
