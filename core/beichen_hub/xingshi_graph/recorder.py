from __future__ import annotations

from datetime import datetime
from typing import Any
import json
import threading

from core.llm_core import LLMEvent, LLMRequest
from ..business_mutation_diagnostics import journal_request_metadata, journal_result_metadata
from ..tool_failure_diagnostics import safe_failure_metadata

from ..contracts import (
    HubResponse,
    HubRunState,
    InboundEvent,
    ModelOutput,
    LLMInvocationResult,
    PromptSnapshot,
    ResponseDeliveryResult,
    RunId,
    SubmissionResult,
    ToolExecutionRequest,
    ToolExecutionResult,
    TraceCategory,
    TraceRecord,
    TraceSeverity,
    canonical_json_hash,
    utc_now,
)
from ..information_control.contracts import FinalStandardInformation
from .trace_repository import SQLiteTraceRepository


class XingshiRecorder:
    """Record runtime evidence into the M01-owned full trace."""

    def __init__(self, trace_repository: SQLiteTraceRepository) -> None:
        self._trace = trace_repository
        self._result_lock = threading.Lock()
        self._unpersisted_results: dict[tuple[str, str, str], TraceRecord] = {}

    def record_inbound_event(self, event: InboundEvent) -> None:
        self._trace.save(
            TraceRecord(
                category=TraceCategory.INBOUND_EVENT,
                name="inbound.event.received",
                source_component="beichen.runtime",
                event_id=event.event_id,
                occurred_at=event.occurred_at,
                payload={
                    "event_type": event.event_type.value,
                    "source_adapter": event.source.adapter,
                    "session_id": event.session.session_id,
                    "received_at": event.received_at.isoformat(),
                },
            )
        )

    def record_submission(self, event: InboundEvent, result: SubmissionResult) -> None:
        if event.source.adapter == "xingshi_formal":
            self._trace.bind_xingshi_run(result.run_id)
        self._trace.save(
            TraceRecord(
                category=TraceCategory.SUBMISSION,
                name="inbound.event.submitted",
                source_component="beichen.runtime",
                run_id=result.run_id,
                event_id=event.event_id,
                occurred_at=event.received_at,
                payload={**result.model_dump(mode="json"),
                    "diagnostic_origin_version": (
                        1 if result.scheduled and not result.duplicate and not result.resumed
                        and event.event_type.value == "message" else None
                    )},
            )
        )

    def record_input_processed(
        self,
        event: InboundEvent,
        run_id: RunId,
        *,
        timestamp: datetime | None = None,
    ) -> None:
        if event.source.adapter == "xingshi_formal":
            self._trace.bind_xingshi_run(run_id)
        self._trace.save(
            TraceRecord(
                category=TraceCategory.RUNTIME_EVENT,
                name="inbound.event.processed",
                source_component="beichen.coordinator",
                run_id=run_id,
                event_id=event.event_id,
                occurred_at=timestamp or utc_now(),
                payload={"event_type": event.event_type.value},
            )
        )

    def record_final_information(
        self,
        information: FinalStandardInformation,
        *,
        event_id: str,
    ) -> None:
        self._trace.save(
            TraceRecord(
                category=TraceCategory.RUNTIME_EVENT,
                name="information.finalized",
                source_component="beichen.information_control",
                run_id=information.runtime.run_id,
                event_id=event_id,
                occurred_at=(
                    information.received_at
                    or information.sent_at
                    or information.observed_at
                    or utc_now()
                ),
                payload={
                    "source_revision": information.source_revision,
                    "direction": information.direction.value,
                    "category": information.category.value,
                    "experience_order": information.experience_order,
                },
            )
        )

    def record_run_state(
        self,
        state: HubRunState,
        *,
        name: str = "run.state.changed",
        generation: int | None = None,
    ) -> None:
        self._trace.save(
            TraceRecord(
                category=TraceCategory.RUN_STATE,
                name=name,
                source_component="beichen.coordinator",
                run_id=state.run_id,
                invocation_id=state.current_invocation_id,
                event_id=state.inbound_event_id,
                generation=generation,
                occurred_at=state.updated_at,
                payload={
                    "status": state.status.value,
                    "phase": state.phase.value if state.phase is not None else None,
                    "revision": state.revision,
                    "failure_code": state.failure_code,
                    "has_pending_interaction": state.pending_interaction is not None,
                },
            )
        )

    def record_prompt_snapshot(self, snapshot: PromptSnapshot) -> None:
        del snapshot
        # The prompt snapshot repository writes its trace atomically.

    def record_llm_request(
        self,
        request: LLMRequest,
        *,
        run_id: RunId,
        invocation_id: str,
    ) -> None:
        save = self._trace.record_system_trace if self._trace.is_xingshi_run(run_id) else self._trace.save
        save(
            TraceRecord(
                category=TraceCategory.LLM_REQUEST,
                name="llm.request.submitting",
                source_component="beichen.llm_gateway",
                run_id=run_id,
                invocation_id=invocation_id,
                payload={
                    "request_id": request.request_id,
                    "trace_id": request.trace_id,
                    "route": request.route.model_dump(mode="json"),
                    "operation": request.operation.value,
                    "stream": request.stream,
                    "message_count": len(request.input.messages or ()),
                    "tool_count": len(request.tools),
                    "tool_names": [tool.name for tool in request.tools],
                },
            )
        )

    def record_llm_event(
        self,
        event: LLMEvent,
        *,
        run_id: RunId | None = None,
        invocation_id: str | None = None,
    ) -> None:
        formal_run = self._trace.is_xingshi_run(run_id)
        if formal_run and event.event_type.value not in {"task.completed", "task.failed"}:
            if self._trace.debug_enabled and event.event_type.value != "stream.delta":
                self._trace.record_debug_event(name=f"llm.{event.event_type.value}",
                    source_component="beichen.llm_gateway", payload={"task_id": event.task_id,
                        "request_id": event.request_id, "run_id": run_id, "invocation_id": invocation_id,
                        "operation": event.operation.value, "sequence": event.sequence, "attempt": event.attempt})
            return
        save = self._trace.record_system_trace if formal_run else self._trace.save
        save(
            TraceRecord(
                category=TraceCategory.LLM_EVENT,
                name=f"llm.{event.event_type.value}",
                source_component="beichen.llm_gateway",
                severity=(
                    TraceSeverity.ERROR
                    if event.error is not None
                    else TraceSeverity.INFO
                ),
                run_id=run_id,
                invocation_id=invocation_id,
                occurred_at=event.timestamp,
                payload={
                    "task_id": event.task_id,
                    "request_id": event.request_id,
                    "trace_id": event.trace_id,
                    "event_type": event.event_type.value,
                    "route": event.route.model_dump(mode="json"),
                    "operation": event.operation.value,
                    "sequence": event.sequence,
                    "attempt": event.attempt,
                    "usage": (
                        event.usage.model_dump(mode="json")
                        if event.usage is not None
                        else None
                    ),
                    "timing": event.timing.model_dump(mode="json"),
                    "error": (
                        event.error.model_dump(mode="json")
                        if event.error is not None
                        else None
                    ),
                    "data_keys": sorted(event.data),
                    "artifact_count": len(event.artifacts),
                },
            )
        )

    def record_model_output(
        self,
        *,
        root_event: InboundEvent,
        run_id: RunId,
        output: ModelOutput,
        work_mode_id: int | None = None,
    ) -> None:
        payload = output.model_dump(mode="json")
        if work_mode_id is not None:
            payload["work_mode_id"] = work_mode_id
        self._trace.save_model_result_output(
            TraceRecord(
                category=TraceCategory.MODEL_OUTPUT,
                name="model.output.adapted",
                source_component="beichen.agent_runner",
                run_id=run_id,
                invocation_id=output.invocation_id,
                event_id=root_event.event_id,
                payload=payload,
            )
        )

    def persist_model_result(
        self, *, root_event: InboundEvent, invocation: LLMInvocationResult,
        resume: dict[str, Any],
    ) -> None:
        record = TraceRecord(
                category=TraceCategory.MODEL_OUTPUT, name="model.result.terminal_pending",
                source_component="beichen.agent_runner", run_id=invocation.run_id,
                invocation_id=invocation.invocation_id, event_id=root_event.event_id,
                snapshot_id=resume["snapshot_id"], occurred_at=invocation.terminal_event.timestamp,
                payload={"result_version": 1, "invocation": invocation.model_dump(mode="json", exclude={"events"}), "resume": resume},
            )
        key = (invocation.run_id, invocation.invocation_id, root_event.event_id)
        try:
            self._trace.save_model_result(record, snapshot_id=resume["snapshot_id"])
        except Exception:
            # Best-effort process-local retention is not a durable receipt.
            # Disk exhaustion still reports failure and never regenerates output.
            raw_bytes = len(json.dumps(record.payload, ensure_ascii=False).encode("utf-8"))
            with self._result_lock:
                if len(self._unpersisted_results) < 8 and raw_bytes <= 16 * 1024 * 1024:
                    self._unpersisted_results[key] = record
            raise
        with self._result_lock:
            self._unpersisted_results.pop(key, None)

    def load_model_result(self, *, run_id: str, invocation_id: str, event_id: str):
        key = (run_id, invocation_id, event_id)
        with self._result_lock:
            retained = self._unpersisted_results.get(key)
        if retained is not None:
            self._trace.save_model_result(retained, snapshot_id=retained.snapshot_id)
            with self._result_lock:
                self._unpersisted_results.pop(key, None)
        return self._trace.model_result(run_id=run_id, invocation_id=invocation_id, event_id=event_id)

    def complete_model_result_child(self, *, run_id: str, invocation_id: str, child: str) -> None:
        self._trace.complete_model_result_child(run_id=run_id, invocation_id=invocation_id, child=child)

    def record_response_delivery_result(
        self,
        result: ResponseDeliveryResult,
        *,
        root_event: InboundEvent,
        error_message: str | None = None,
        record_delivered_memory: bool = True,
    ) -> None:
        del record_delivered_memory
        payload = {
            "status": result.status.value,
            "response_id": result.response_id,
            "error_code": result.error_code,
        }
        if error_message is not None:
            payload["internal_error_message"] = error_message
        response = result.response
        self._trace.save(
            TraceRecord(
                category=TraceCategory.RESPONSE,
                name=f"response.delivery.{result.status.value}",
                source_component="beichen.runtime",
                severity=(
                    TraceSeverity.ERROR
                    if result.status.value == "dead_letter"
                    else TraceSeverity.INFO
                ),
                run_id=response.run_id if response is not None else None,
                event_id=root_event.event_id,
                occurred_at=result.sent_at or utc_now(),
                payload=payload,
            )
        )

    def record_tool_result(
        self,
        *,
        run_id: RunId,
        invocation_id: str,
        tool_call_id: str,
        payload: Any,
        failed: bool = False,
    ) -> None:
        self._trace.save(
            TraceRecord(
                category=TraceCategory.TOOL_RESULT,
                name="tool.result",
                source_component="beichen.tool_executor",
                severity=TraceSeverity.ERROR if failed else TraceSeverity.INFO,
                run_id=run_id,
                invocation_id=invocation_id,
                tool_call_id=tool_call_id,
                payload=(
                    {
                        key: payload.get(key)
                        for key in (
                            "execution_id",
                            "capability_id",
                            "llm_name",
                            "status",
                            "error_code",
                            "result_bytes",
                        )
                        if key in payload
                    }
                    if isinstance(payload, dict)
                    else {"payload_type": type(payload).__name__}
                ),
            )
        )

    def record_tool_execution_request(
        self,
        request: ToolExecutionRequest,
        *,
        root_event: InboundEvent | None,
        replayed: bool = False,
    ) -> None:
        if root_event is not None and root_event.source.adapter == "xingshi_formal":
            self._trace.bind_xingshi_run(request.run_id)
        if self._trace.is_xingshi_run(request.run_id) and not self._trace.debug_enabled:
            return
        self._trace.save(
            TraceRecord(
                category=TraceCategory.TOOL_CALL,
                name=(
                    "tool.execution.replayed"
                    if replayed
                    else "tool.execution.requested"
                ),
                source_component="beichen.capability_executor",
                run_id=request.run_id,
                invocation_id=request.invocation_id,
                event_id=root_event.event_id if root_event is not None else None,
                tool_call_id=request.tool_call_id,
                generation=request.catalog_generation,
                payload=_tool_request_trace_payload(request),
            )
        )

    def record_tool_execution_result(
        self,
        result: ToolExecutionResult,
        *,
        root_event: InboundEvent | None,
        internal_error: dict[str, Any] | None = None,
    ) -> None:
        if root_event is not None and root_event.source.adapter == "xingshi_formal":
            self._trace.bind_xingshi_run(result.run_id)
        if self._trace.is_xingshi_run(result.run_id):
            safe_error = (internal_error or {}).get("safe_evidence") or {}
            failure_metadata = safe_failure_metadata(result.output) if result.status.value != "succeeded" else {}
            self._trace.record_debug_event(name=f"tool.execution.{result.status.value}",
                source_component="beichen.capability_executor", payload={
                    "run_id": result.run_id, "invocation_id": result.invocation_id,
                    "tool_call_id": result.tool_call_id, "status": result.status.value,
                    "llm_name": result.llm_name, "error_code": result.error_code,
                    "output_bytes": result.result_bytes, **safe_error, **failure_metadata})
            if result.status.value != "succeeded":
                self.record_error(name=f"xingshi.tool.execution.{result.status.value}",
                    source_component="beichen.capability_executor", run_id=result.run_id,
                    invocation_id=result.invocation_id, tool_call_id=result.tool_call_id,
                    payload={"error_code": result.error_code, "llm_name": result.llm_name,
                        "exception_type": safe_error.get("exception_type"),
                        "diagnostic_code": safe_error.get("diagnostic_code"), **failure_metadata})
            return
        payload = _tool_result_trace_payload(result)
        if internal_error is not None:
            payload["internal_error"] = internal_error
        self._trace.save(
            TraceRecord(
                category=TraceCategory.TOOL_RESULT,
                name=f"tool.execution.{result.status.value}",
                source_component="beichen.capability_executor",
                severity=(
                    TraceSeverity.INFO
                    if result.status.value == "succeeded"
                    else TraceSeverity.ERROR
                ),
                run_id=result.run_id,
                invocation_id=result.invocation_id,
                event_id=root_event.event_id if root_event is not None else None,
                tool_call_id=result.tool_call_id,
                generation=result.catalog_generation,
                occurred_at=result.finished_at,
                payload=payload,
            )
        )

    def record_tool_late_result(
        self,
        request: ToolExecutionRequest,
        payload: dict[str, Any],
        *,
        root_event: InboundEvent | None,
    ) -> None:
        self._trace.save(
            TraceRecord(
                category=TraceCategory.TOOL_RESULT,
                name="tool.execution.late_result",
                source_component="beichen.capability_executor",
                severity=TraceSeverity.WARNING,
                run_id=request.run_id,
                invocation_id=request.invocation_id,
                event_id=root_event.event_id if root_event is not None else None,
                tool_call_id=request.tool_call_id,
                generation=request.catalog_generation,
                payload={
                    "execution_id": request.execution_id,
                    "capability_id": request.capability_id,
                    "llm_name": request.llm_name,
                    "late_result_keys": sorted(payload),
                },
            )
        )

    def record_response(self, response: HubResponse) -> None:
        self._trace.save(
            TraceRecord(
                category=TraceCategory.RESPONSE,
                name="hub.response.prepared",
                source_component="beichen.runtime",
                run_id=response.run_id,
                event_id=response.inbound_event_id,
                occurred_at=response.created_at,
                payload={
                    "response_id": response.response_id,
                    "kind": response.kind.value,
                    "item_count": len(response.items),
                },
            )
        )

    def record_orphan_summary(self, payload: dict[str, Any]) -> None:
        self._trace.save(
            TraceRecord(
                category=TraceCategory.RUNTIME_EVENT,
                name="llm.event.orphaned",
                source_component="beichen.llm_gateway",
                severity=TraceSeverity.WARNING,
                run_id=payload.get("run_id"),
                invocation_id=payload.get("invocation_id"),
                payload=payload,
            )
        )

    def record_error(
        self,
        *,
        name: str,
        source_component: str,
        payload: Any,
        run_id: RunId | None = None,
        invocation_id: str | None = None,
        event_id: str | None = None,
        tool_call_id: str | None = None,
        occurred_at: datetime | None = None,
    ) -> None:
        self._trace.save(
            TraceRecord(
                category=TraceCategory.ERROR,
                name=name,
                source_component=source_component,
                severity=TraceSeverity.ERROR,
                run_id=run_id,
                invocation_id=invocation_id,
                event_id=event_id,
                tool_call_id=tool_call_id,
                occurred_at=occurred_at or utc_now(),
                payload=payload,
            )
        )

    def record_process_event(self, payload: dict[str, Any]) -> None:
        name = str(payload.get("event", "runtime.observed"))
        component = str(payload.get("component", "beichen.observer"))
        if (name.startswith(("xingshi.", "beichen.xingshi.")) or "xingshi" in component
                or self._trace.is_xingshi_run(payload.get("run_id"))):
            if "failed" in name:
                self.record_error(name=name, source_component=component,
                    run_id=payload.get("run_id"), payload={"error_code": payload.get("error_code", name)})
            else:
                self._trace.record_recovery_summary(name=name,
                    source_component=component, payload=payload)
            self._trace.record_debug_event(name=name, source_component=component, payload=payload)
            return
        self._trace.save(
            TraceRecord(
                category=TraceCategory.RUNTIME_EVENT,
                name=str(payload.get("event", "runtime.observed")),
                source_component=str(payload.get("component", "beichen.observer")),
                severity=(
                    TraceSeverity.ERROR
                    if "failed" in str(payload.get("event", ""))
                    else TraceSeverity.INFO
                ),
                run_id=payload.get("run_id"),
                invocation_id=payload.get("invocation_id"),
                generation=payload.get("generation"),
                payload=payload,
            )
        )

    def health(self) -> dict[str, Any]:
        trace = self._trace.health()
        return {
            "status": trace["status"],
            "storage_role": "m01_full_trace",
        }


def _tool_request_trace_payload(request: ToolExecutionRequest) -> dict[str, Any]:
    payload: dict[str, Any] = {
        "execution_id": request.execution_id,
        "invocation_id": request.invocation_id,
        "tool_call_id": request.tool_call_id,
        "provider_call_id": request.provider_call_id,
        "item_index": request.item_index,
        "capability_id": request.capability_id,
        "llm_name": request.llm_name,
        "side_effect": (
            request.side_effect.value if request.side_effect is not None else None
        ),
        "runtime_generation": request.runtime_generation,
        "arguments_hash": request.arguments_hash,
        "arguments_hash_version": "canonical-json-sha256-v1",
        "arguments_hash_scope": "tool_request.arguments",
    }
    journal = journal_request_metadata(request.capability_id, request.llm_name, request.arguments)
    if journal is not None:
        payload['journal_mutation_request'] = journal
    if request.llm_name == "beichen_describe_capability":
        payload["definition_target"] = request.arguments.get("name")
    elif request.llm_name == "beichen_sequence_describe_protocol":
        payload["definition_target"] = request.arguments.get("protocol_id")
    call = request.arguments.get("call")
    if request.llm_name == "yichen_invoke_tool" and isinstance(call, dict):
        tool_id = call.get("tool_id")
        if isinstance(tool_id, str):
            payload["tool_id"] = tool_id
            arguments: dict[str, Any] = {}
            call_arguments = call.get("arguments")
            if tool_id in {
                "browser.service.browser_acquire",
                "browser.service.browser_release",
            } and isinstance(call_arguments, dict):
                for name in ("intent", "lease", "reason"):
                    if name in call_arguments:
                        arguments[name] = call_arguments[name]
            # Legacy diagnostic readers still understand this bounded shape.
            payload["arguments"] = {
                "call": {"tool_id": tool_id, "arguments": arguments}
            }
    return payload


def _tool_result_trace_payload(result: ToolExecutionResult) -> dict[str, Any]:
    safe_hints: dict[str, Any] = {}
    compact_output = _browser_result_trace_output(result.output)
    if isinstance(result.output, dict):
        for name in ("disclosed_schema_hint", "invocation_schema_hint"):
            hint = result.output.get(name)
            if isinstance(hint, dict) and isinstance(hint.get("path"), str):
                safe_hints[name] = {"path": hint["path"]}
    payload = {
        "execution_id": result.execution_id,
        "provider_call_id": result.provider_call_id,
        "item_index": result.item_index,
        "capability_id": result.capability_id,
        "llm_name": result.llm_name,
        "status": result.status.value,
        "error_code": result.error_code,
        "error_message": result.error_message,
        "result_bytes": result.result_bytes,
        "elapsed_ms": round((result.finished_at - result.started_at).total_seconds() * 1000),
        "result_sha256": canonical_json_hash(result.output),
        "result_hash_version": "canonical-json-sha256-v1",
        "result_hash_scope": "tool_result.output",
        "output": compact_output or safe_hints or None,
        "safe_field_paths": [
            hint["path"] for hint in safe_hints.values()
        ],
    }
    if result.status.value != "succeeded":
        payload.update(safe_failure_metadata(result.output))
    journal = journal_result_metadata(result.capability_id, result.llm_name, result.output)
    if journal is not None:
        payload['journal_mutation_result'] = journal
    if isinstance(result.output, dict):
        if result.llm_name in {"beichen_describe_capability", "beichen_sequence_describe_protocol"}:
            payload["definition_target"] = result.output.get("target_id")
        if result.llm_name == "xingshi_mutate_business":
            disposition = result.output.get("disposition")
            if isinstance(disposition, str) and disposition in {"created", "updated", "unchanged", "no_change", "closed", "conflict"}:
                payload["business_disposition"] = disposition
    return payload


def _browser_result_trace_output(output: Any) -> dict[str, Any] | None:
    if not isinstance(output, dict):
        return None
    tool_id = output.get("tool_id")
    if tool_id not in {
        "browser.service.browser_acquire",
        "browser.service.browser_release",
    }:
        return None
    command = output.get("output")
    outcome = command.get("outcome") if isinstance(command, dict) else None
    data = outcome.get("data") if isinstance(outcome, dict) else None
    if not isinstance(data, dict):
        return {
            "status": output.get("status"),
            "tool_id": tool_id,
        }
    compact_data: dict[str, Any] = {}
    context = data.get("context")
    if isinstance(context, dict):
        compact_data["context"] = {
            name: context.get(name)
            for name in (
                "schema_version",
                "disposition",
                "outcome_known",
                "receipt_ref",
            )
        }
    lease = data.get("lease")
    if isinstance(lease, dict):
        compact_data["lease"] = {
            "lease": lease.get("lease"),
            "pages": [] if isinstance(lease.get("pages"), list) else lease.get("pages"),
            "expires_at_unix_ms": lease.get("expires_at_unix_ms"),
        }
    cleanup = data.get("cleanup")
    if isinstance(cleanup, dict):
        compact_data["cleanup"] = {
            "lease": cleanup.get("lease"),
            "disposition": cleanup.get("disposition"),
            "closed_pages": (
                []
                if isinstance(cleanup.get("closed_pages"), list)
                else cleanup.get("closed_pages")
            ),
            "completed_at_unix_ms": cleanup.get("completed_at_unix_ms"),
        }
    return {
        "status": output.get("status"),
        "tool_id": tool_id,
        "output": {
            "outcome": {
                "status": outcome.get("status") if isinstance(outcome, dict) else None,
                "data": compact_data,
            }
        },
    }
