"""Fixed names that can be read verbatim in support logs."""

from __future__ import annotations

import sqlite3

from core.llm_core.contracts import EventType as LLMEventType, Operation, TaskStatus
from core.llm_core.debug import ERROR_CODES

from . import errors
from .capabilities.labels import CAPABILITY_DISPLAY_NAMES
from .capabilities.yichen_gateway import _SAFE_GATEWAY_DEPENDENCY_CODES, _XINGSHI_BUSINESS_VALIDATION_ERRORS
from .contracts import (
    CapabilitySideEffect, HubResponseKind, HubRunPhase, HubRunStatus,
    ResponseDeliveryStatus, ScheduleOccurrenceStatus, ToolExecutionStatus,
)
from .speech import SPEECH_PREPARATION_ERROR_CODES


# The capability IDs come from the compiled-in table, not the live tool
# registry (which may contain private names). Model aliases are deliberately
# spelled out because they are not a mechanical transform of the IDs.
PUBLIC_TOOLS = frozenset(CAPABILITY_DISPLAY_NAMES) | frozenset({
    "beichen_describe_capability", "beichen_explore_package", "beichen_list_capabilities",
    "beichen_request_input", "beichen_switch_work_mode", "beichen_sequence_list_protocols",
    "beichen_sequence_describe_protocol", "beichen_sequence_read_guide", "beichen_sequence_run_protocol",
    "beichen_prompt_inspect", "beichen_trace_inspect", "beichen_health_check", "beichen_personality_get",
    "beichen_reload_module", "beichen_agent_tasks_list_waiting", "beichen_agent_tasks_adjust_wait",
    "beichen_agent_tasks_cancel_wait", "beichen_schedule_create", "beichen_schedule_list",
    "beichen_schedule_cancel", "beichen_schedule_update", "beichen_schedule_delete",
    "xingshi_query", "xingshi_get_record", "xingshi_get_cognition", "xingshi_audit_cognition",
    "xingshi_mutate_business", "xingshi_diagnose_context", "xingshi_run_formal", "xingshi_restore_row",
    "xingshi_basic_store_probe", "xingshi_basic_store_recover", "yichen_search_tools",
    "yichen_describe_tool", "yichen_invoke_tool", "yichen_get_task", "xsy_system_events_latest",
    "xsy_system_events_read", "xsy_ledger_write", "xsy_ledger_query", "xsy_ledger_clear",
    "xsy_active_note_read", "xsy_active_note_set", "xsy_active_note_clear", "xsy_active_note_history",
    "xingshi_formal_source", "xingshi_formal_cognition", "xingshi_formal_stage",
    "xingshi_formal_review", "xingshi_formal_reflection", "xingshi_formal_finish",
})

CORE_STAGES = {
    "request.validated": "route_validated", "request.rejected": "route_rejected",
    "task.dispatched": "task_dispatched", "task.cancelled": "task_cancelled",
    "provider.call_started": "provider_attempt_started", "provider.call_completed": "provider_attempt_completed",
    "provider.call_failed": "provider_attempt_failed",
}

PUBLIC_EVENT_NAMES = frozenset({
    "runtime_evidence.started", "runtime_evidence.retention_failed", "trace_database_quarantined",
    "system_events.dropped", "automation.owner_result", "runtime.started",
    "inbound.event.received", "inbound.event.submitted", "inbound.event.processed", "information.finalized",
    "run.state.changed", "run.submission_failed", "run.processor_failed", "run.crash_recovered",
    "run.safe_boundary_requeued", "run.diagnostic_required", "run.ledger_ready_deferred", "run.worker_failed",
    "run.lifecycle_information_deferred", "logical_work_thread.park_failed", "confirmation.denial_publish_failed",
    "llm.request.submitting", "llm.event.orphaned", "prompt.snapshot.saved", "model.output.adapted",
    "model.result.terminal_pending", "tool.execution.requested", "tool.execution.replayed",
    "tool.execution.late_result", "tool.result", "hub.response.prepared", "sidecar.host_gateway.failed",
    "agent.context_budget", "agent.same_path_safe_boundary_handoff", "agent.transcript_compacted",
    "agent.loop_guard", "agent.lifecycle_budget_renewal",
    "agent.history_compacted", "agent.runner_failed", "schedule.tick", "schedule.submitted",
    "schedule.notification_submitted", "scheduler.tick_failed", "scheduler.notification_failed",
    "schedule.skipped", "schedule.coalesced", "schedule.coalesced_released", "schedule.startup_missed",
    "schedule.finished", "schedule.script_failed", "schedule.script_finished", "schedule.script_reconciled",
    "schedule.script_effect_unknown",
    "llm_core.heartbeat.healthy", "llm_core.maintenance.heartbeat_failed", "llm_core.maintenance.reload_repair",
    "llm_core.maintenance.reload_repair_failed", "llm_core.maintenance.recovered",
    "llm_core.maintenance.full_restart", "llm_core.maintenance.full_restart_failed", "module_health.heartbeat",
    "agent_tasks.maintenance", "run_once", "system_events.monitoring_repeated",
    "xingshi.host.stage", "xingshi.formal.artifact_maintenance.failed",
    "onebot.client.connected", "onebot.client.disconnected", "onebot.event.accepted",
    "onebot.forward.preprocess_incomplete", "onebot.reply.preprocess_incomplete",
    "onebot.event.ingress_persist_failed", "onebot.event.ingress_release_failed",
    "onebot.event.ingress_settlement_failed", "onebot.event.ingress_unavailable",
    "onebot.event.ingress_worker_failed", "onebot.event.payload_rejected", "onebot.event.submit_failed",
    "onebot.response.delivered", "onebot.response.post_terminal_followup_failed",
    "onebot.response.publication_uncertain", "onebot.response.send_failed", "onebot.response.sending",
    "onebot.server.bind_fallback", "onebot.server.failed", "onebot.server.started", "onebot.server.stopped",
    "onebot.speech.synthesis_failed", "onebot.speech.transcription_failed",
    "speech.synthesis_failed", "speech.feedback_submitted", "speech.feedback_failed",
}) | frozenset(f"llm.{event.value}" for event in LLMEventType) \
    | frozenset(f"llm.core.{stage}" for stage in CORE_STAGES.values()) \
    | frozenset(f"{prefix}.{status.value}" for prefix in ("tool.execution", "xingshi.tool.execution")
                for status in ToolExecutionStatus) \
    | frozenset(f"response.delivery.{status.value}" for status in ResponseDeliveryStatus)

PUBLIC_COMPONENTS = frozenset({
    "module01_runtime_evidence", "system_event_journal", "beichen.coordinator",
    "beichen.runtime", "beichen.information_control", "beichen.llm_core", "beichen.llm_gateway",
    "beichen.agent_runner", "beichen.prompting", "beichen.tool_executor", "beichen.capability_executor",
    "beichen.scheduler", "beichen.automation", "beichen.observer", "xingshi_formal_host",
    "beichen_hub.sidecar.host_gateway", "beichen_hub.formal_artifact_maintenance",
    "beichen_hub.agent_tasks.feedback", "beichen.onebot_server", "onebot_server",
    "onebot_reverse_websocket", "beichen.speech_delivery",
    "llm_core_health_maintenance", "module_health_maintenance", "agent_task_maintenance",
})

_PUBLIC_ERRORS = frozenset(
    value for name, value in vars(errors).items() if name.startswith("HUB_") and type(value) is str
) | frozenset(ERROR_CODES) | SPEECH_PREPARATION_ERROR_CODES | _SAFE_GATEWAY_DEPENDENCY_CODES | frozenset(_XINGSHI_BUSINESS_VALIDATION_ERRORS) | frozenset({
    "TASK-CANCELLED", "HUB-AGENT-MODEL-RESULT-DURABILITY-FAILED", "yichen.tool_gateway_failed",
    "xingshi.formal.reading_index_invalid", "xingshi.formal.execution_failed",
    "xingshi.formal.binding_failed", "xingshi.formal.prepare_failed", "xingshi.formal.submit_failed",
    "xingshi.formal.failure_diagnostic_unavailable", "xingshi.formal.model_error",
    "xingshi.formal.model_route_unavailable", "xingshi.formal.output_contract_invalid",
    "xingshi.formal.output_hash_mismatch", "xingshi.formal.health_update_failed",
    "xingshi.formal.artifact_completion_registration_retry_required",
})
_PUBLIC_STAGES = frozenset({
    "handler_enter", "handler_safe_point_begin", "handler_safe_point_ready", "handler_cancelled",
    "handler_failed", "handler_stopped", "online_gate_stopped", "supervisor_stop", "debug_queue_dropped",
    "organizer_terminal_settle_failed", "source_enter", "source_binding_read_begin", "source_binding_read_end",
    "source_freeze_begin", "source_freeze_end", "source_store_step_begin", "sources_exhausted",
    "submission.new.on_accepted", "host.request_unbound", "host.response_timeout", "host.response_error",
    "host.response_invalid",
    "speech_delivery_queue", "speech_delivery_wait", "speech_output_artifact",
    "speech_service_queue", "speech_gateway_submit", "speech_result_wait", "speech_provider_terminal",
    "speech_feedback_submit", "speech_feedback_follow",
})
_PUBLIC_OPERATIONS = frozenset(op.value for op in Operation if op is not Operation.OCR) | frozenset({
    "yichen.tool.invoke", "yichen.tool.describe", "yichen.tool.search", "yichen.tool.task.get",
    "xingshi.formal.submit", "xingshi.formal.poll", "xingshi.formal.health.update",
    "xingshi.formal.prepare", "xingshi.formal.binding", "xingshi.formal.cancel",
    "model_invocation", "tool_batch",
})
_PUBLIC_STATUSES = frozenset(
    item.value for enum in (HubRunStatus, ResponseDeliveryStatus, ToolExecutionStatus, TaskStatus,
                            ScheduleOccurrenceStatus) for item in enum
) | frozenset({"ready", "healthy", "degraded", "blocked", "stopped", "starting", "completed"})

PUBLIC_METADATA_VALUES = {
    "outcome": frozenset({"warning", "stopped", "approved", "partially_approved", "rejected", "requires_user", "fused"}),
    "reservation_outcome": frozenset({"reserved", "requires_user", "rejected", "fused", "exhausted", "conflict"}),
    "reason": frozenset({"repeated_result", "repeated_blocker"}),
    "stage": _PUBLIC_STAGES,
    "operation": _PUBLIC_OPERATIONS,
    "status": _PUBLIC_STATUSES,
    "run_status": frozenset(status.value for status in HubRunStatus),
    "phase": frozenset(phase.value for phase in HubRunPhase),
    "kind": frozenset(kind.value for kind in HubResponseKind),
    "error_code": _PUBLIC_ERRORS,
    "failure_code": _PUBLIC_ERRORS,
    "diagnostic_code": _PUBLIC_ERRORS,
    "reason_code": _PUBLIC_ERRORS | frozenset({"source_end", "boundary_observed", "accepted"}),
    "exception_type": frozenset({
        "ValueError", "TypeError", "KeyError", "TimeoutError", "RuntimeError", "OSError", "IOError",
        "FileNotFoundError", "PermissionError", "UnicodeDecodeError", "OperationalError", "DatabaseError",
        "IntegrityError", "SidecarHostGatewayError", "SidecarProtocolViolation", "HubRuntimeError",
        "SpeechServiceError", "BlockingCallBusy",
    }),
    "sqlite_error_name": frozenset(name for name in vars(sqlite3) if name.startswith("SQLITE_")),
    "side_effect": frozenset(effect.value for effect in CapabilitySideEffect),
    "business_disposition": frozenset({"created", "updated", "unchanged", "no_change", "closed", "conflict"}),
    "task_name": frozenset({
        "schedule_event_source", "llm_core_health_maintenance", "system_event_journal_maintenance",
        "notebook_active_note_revision_maintenance", "module_health_maintenance", "agent_task_maintenance",
    }),
}

PUBLIC_BUDGET_REASON_CODES = frozenset({
    "budget_overrun", "uncertain_effect", "no_observable_progress", "unchanged_usage_review_limit",
    "user_approval_required", "dimension_requires_policy", "hard_limit_exhausted",
    "observable_progress", "settled_usage_budget_review", "auto_segment_or_hard_limit",
})
