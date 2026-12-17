from __future__ import annotations

import hashlib
import json
import re
import threading
import time
from collections.abc import Callable
from datetime import date, datetime, timezone
from pathlib import Path
from typing import Any, Protocol

from jsonschema import Draft202012Validator  # type: ignore[import-untyped]

from ..capture_evidence import (
    COMPUTER_USE_READ_ONLY_ATTACHMENT_MARKER,
    computer_use_read_only_view,
    valid_computer_use_read_only_target,
    browser_capture_attachment_metadata,
    browser_capture_receipt,
    computer_use_attachment_id,
    local_document_capture,
    trusted_desktop_capture_scope,
)
from ..contracts import (
    AttachmentReference,
    CapabilityAccessProfile,
    CapabilityDefinition,
    CapabilityDefinitionReceipt,
    CapabilityInvocationTarget,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    CapabilitySideEffect,
    ToolExecutionRequest,
    canonical_json_hash,
)
from ..contracts.capability import (
    BROWSER_CAPTURE_TOOL_ID,
    COMPUTER_USE_CAPTURE_TOOL_ID,
    COMPUTER_USE_MUTATING_TOOL_IDS,
    LOCAL_DOCUMENT_CAPTURE_TOOL_ID,
    LOCAL_DOCUMENT_TOOL_IDS,
    MAX_TYPED_INVOCATION_SCHEMA_BYTES,
    RETIRED_VISION_CAPTURE_ATTACHMENT_MARKER,
    YICHEN_CAPTURE_ATTACHMENT_MARKERS,
    build_typed_invocation_projection,
    provider_tool_schema_bytes,
)
from ..errors import (
    HUB_CAPABILITY_ARGUMENTS_INVALID,
    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
    HUB_CAPABILITY_HANDLER_FAILED,
    HubRuntimeError,
)
from ..sidecar_protocol import SidecarHostGatewayError
from ..formal_task_scheduling import FormalTaskReference
from ..identity_channels import MACHINE_IDENTITY_ATTRIBUTE_KEYS
from ..information_control.contracts import ChannelPath, IngressDomain
from ..prompting.ai_avatar import resolve_ai_avatar_host_prompt, resolve_ai_avatar_prompt_reference
from .provider import (
    CapabilityHandlerResult,
    CapabilityRegistration,
    ToolExecutionContext,
)
from .disclosure_repository import CapabilityDisclosureRepository
from .packages import D0_CAPABILITY_IDS, DIRECT_INTERNAL_CAPABILITY_IDS
from .backup_repair import BackupRepairCapabilityProvider


SEARCH_OPERATION = "yichen.tools.search"
DESCRIBE_OPERATION = "yichen.tools.describe"
PREPARE_OPERATION = "yichen.tools.prepare"
INVOKE_OPERATION = "yichen.tools.invoke"
TASK_OPERATION = "yichen.tasks.get"
WORKBENCH_TASK_BIND_OPERATION = "yichen.workbench.task_bind"
COGNITION_GET_OPERATION = "xingshi.cognition.get"
XINGSHI_BUSINESS_QUERY_OPERATION = "xingshi.business.query"
XINGSHI_BUSINESS_GET_OPERATION = "xingshi.business.get"
XINGSHI_BUSINESS_MUTATE_OPERATION = "xingshi.business.mutate"
XINGSHI_COGNITION_AUDIT_OPERATION = "xingshi.cognition.audit"
MAX_XINGSHI_LEDGER_RECORD_BYTES = 512 * 1024 * 1024
XINGSHI_FORMAL_RUN_ONCE_OPERATION = "xingshi.formal.run_once"
XINGSHI_FORMAL_RESTORE_ROW_OPERATION = "xingshi.formal.restore_row"
XINGSHI_FORMAL_BASIC_STORE_PROBE_OPERATION = "xingshi.formal.basic_store.probe"
XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION = "xingshi.formal.basic_store.recover"
WORKBENCH_TASK_SUBMIT_TOOL_ID = "yichen.workbench.task_submit"
CURRENT_CAPABILITIES_TOOL_ID = "yichen.capability_registry.current"
MODULE_COMMANDS_TOOL_ID = "yichen.capability_registry.module_commands"
CURRENT_CAPABILITIES_SHORTCUT = "yichen_current_capabilities"
_CU_UNCONFIRMED_TRANSPORT = {
    "sidecar.host_request_timed_out", "sidecar.host_gateway_closed", "sidecar.host_gateway_unavailable",
    "sidecar.host_response_invalid", "sidecar.host_response_too_large", "yichen.tool_gateway_response_invalid",
    "yichen.tool_gateway_failed",
}
_CAPTURE_MAX_BYTES = 32 * 1024 * 1024

XINGSHI_QUERY_NO_MATCH_GUIDANCE = (
    "本次检索未命中，不代表没有记忆。query_text 是整串子串匹配，不是多关键词 OR；"
    "先缩短为一个关键短语，必要时用 null 浏览正式记忆，沿 next_cursor 向旧记录翻页。"
    "普通回忆不要改翻系统日志；只有执行或投递故障才沿已知 run/task/event ID 查日志。"
    "诊断不是重做任务，查不到原因也不要擅自重新派发原任务。"
)
XINGSHI_QUERY_MATCH_GUIDANCE = (
    "已返回候选记录；用 read_dataset、record_id、modified_at 精读。正式记忆按入库顺序从新到旧，"
    "沿 next_cursor 固定快照继续，省略 cursor 才追新；不要累加 offset。"
    "仅执行或投递故障沿 run/task/event ID 查系统日志；内部记录不证明已经送达。"
    "诊断不是重做任务，不能擅自重新派发原任务。"
)

MAX_XINGSHI_ROW_RESTORE_REQUEST_BYTES = 64 * 1024
MAX_XINGSHI_ROW_RESTORE_TARGET_KEY_BYTES = 8 * 1024
MAX_XINGSHI_ROW_RESTORE_IDENTIFIER_BYTES = 160
MAX_XINGSHI_ROW_RESTORE_LOGICAL_KEY_BYTES = 8 * 1024
MAX_XINGSHI_ROW_RESTORE_ERROR_CODE_BYTES = 160
MAX_U64 = (1 << 64) - 1

XINGSHI_BUSINESS_QUERY_DATASETS = (
    "event_records",
    "daily_events",
    "formal_memory",
    "formal_memory_dialogue",
    "cognition_fast_map",
    "temporary_knowledge",
    "relationship_records",
    "social_organizations",
    "weekly_journals",
    "monthly_journals",
    "yearly_journals",
)
_FORMAL_RECALL_DATASETS = frozenset({"formal_memory", "formal_memory_dialogue"})
XINGSHI_BUSINESS_GET_DATASETS = tuple(
    value for value in XINGSHI_BUSINESS_QUERY_DATASETS
    if value != "cognition_fast_map"
)
XINGSHI_BUSINESS_MUTATION_DATASETS = (
    "event_records",
    "cognition_records",
    "temporary_knowledge",
    "relationship_records",
    "social_organizations",
    "weekly_journals",
    "monthly_journals",
    "yearly_journals",
)
XINGSHI_BUSINESS_MUTATION_ACTIONS = {
    "event_records": ("create", "update", "delete"),
    "cognition_records": ("create", "update", "retire"),
    "temporary_knowledge": ("create", "update", "delete"),
    # One modified-at-checked relationship update owns both stable identity
    # bindings and Beichen's current understanding. Channel-specific formats
    # live in the progressively disclosed guide, not in dedicated tools.
    "relationship_records": ("create", "update", "delete"),
    "social_organizations": (
        "create",
        "update",
        "delete",
        "membership_attach",
        "membership_update",
        "membership_detach",
    ),
    "weekly_journals": ("create", "update", "delete"),
    "monthly_journals": ("create", "update", "delete"),
    "yearly_journals": ("create", "update", "delete"),
}
XINGSHI_FORMAL_TASK_KINDS = (
    "daily_event",
    "daily_cognition_and_temporary_knowledge",
    "daily_relationship_and_organization",
    "weekly_journal",
    "monthly_journal",
    "yearly_journal",
    "monthly_backup",
)


class AgentTaskRegistry(Protocol):
    """Narrow owner-side port for Beichen's local feedback wait."""

    def create_waiting_task(
        self,
        *,
        owner_run_id: str,
        task_name: str,
        task_summary: str,
        feedback_correlation: str,
        logical_work_thread_ref: object,
        task_id: str,
        wait_seconds: int | None,
        business_target_ref: str | None,
        task_kind: str,
        related_to_hint: str,
        feedback_prompt: str,
    ) -> object: ...

    def mark_submission_failed(
        self,
        task_id_or_correlation: str,
        *,
        failure_summary: str,
    ) -> object: ...


_SAFE_GATEWAY_DEPENDENCY_CODES = frozenset(
    {
        "beichen.agent_task_storage_unavailable",
        "beichen.workbench_task_binding_invalid",
        "beichen.governance.context_scope_unavailable",
        "beichen.governance.context_scope_mismatch",
        "beichen.governance.identity_unresolved",
        "beichen.governance.invalid_request",
        "beichen.governance.invalid_permission",
        "beichen.governance.not_found",
        "beichen.governance.state_changed",
        "beichen.governance.forbidden",
        "beichen.governance.integrity_unavailable",
        "beichen.governance.unavailable",
        "llm.workbench.task_request_invalid",
        "llm.workbench.task_response_invalid",
        "llm.provider_context_length_unsupported",
        "sidecar.host_gateway_closed",
        "sidecar.host_gateway_busy",
        "sidecar.host_gateway_context_invalid",
        "sidecar.host_gateway_context_unavailable",
        "sidecar.host_gateway_unavailable",
        "sidecar.host_request_invalid",
        "sidecar.host_request_timed_out",
        "sidecar.host_response_invalid",
        "sidecar.host_response_too_large",
        "yichen.tool_gateway_capacity_reached",
        "yichen.tool_gateway_clock_unavailable",
        "yichen.tool_gateway_confirmation_invalid",
        "yichen.tool_gateway_operation_unsupported",
        "yichen.tool_gateway_preparation_failed",
        "yichen.tool_gateway_preparation_unavailable",
        "yichen.tool_gateway_registry_rejected",
        "yichen.tool_gateway_request_invalid",
        "yichen.tool_gateway_response_invalid",
        "yichen.tool_gateway_scope_mismatch",
        "yichen.tool_gateway_schema_rejected",
        "yichen.tool_gateway_task_query_failed",
        "yichen.tool_gateway_unavailable",
        "xingshi.cognition.invalid_request",
        "xingshi.cognition.not_found",
        "xingshi.cognition.unavailable",
        "xingshi.business.audit_required",
        "xingshi.business.forbidden",
        "xingshi.business.invalid_request",
        "xingshi.business.not_found",
        "xingshi.business.response_too_large",
        "xingshi.business.state_changed",
        "xingshi.knowledge.conflict",
        "xingshi.knowledge.forbidden",
        "xingshi.knowledge.invalid_request",
        "xingshi.knowledge.not_found",
        "xingshi.knowledge.unavailable",
        "xingshi.business.storage_integrity",
        "xingshi.business.unavailable",
        "xingshi.cognition.audit_invalid_request",
        "xingshi.cognition.audit_not_found",
        "xingshi.cognition.audit_unavailable",
        "xingshi.formal.default_binding_unavailable",
        "xingshi.formal.gateway_scope_mismatch",
        "xingshi.formal.gateway_unavailable",
        "xingshi.formal.invalid_request",
        "xingshi.formal.row_restore_unavailable",
        "xingshi.formal.row_restore_busy",
        "xingshi.formal.row_restore_offline_recovery_active",
        "xingshi.formal.row_restore_conflict",
        "xingshi.formal.row_restore_permission_denied",
        "xingshi.formal.row_restore_integrity_failed",
        "xingshi.formal.row_restore_invalid_request",
        "xingshi.formal.row_restore_failed",
        "xingshi.formal.basic_store.recovery_not_required",
        "xingshi.offline_recovery_active",
        "beichen.operation_busy",
        "xingshi.formal_clock_invalid",
        "xingshi.formal_database_unavailable",
        "xingshi.formal_disabled",
        "xingshi.formal_job_enqueue_failed",
        "xingshi.formal_job_read_failed",
        "xingshi.formal_job_recovery_failed",
        "xingshi.formal_period_claim_failed",
        "xingshi.formal_route_unavailable",
        "xingshi.formal_run_not_found",
        "xingshi.formal_settings_initialize_failed",
        "xingshi.formal_state_unavailable",
        "xingshi.formal_storage_integrity",
        "xingshi.formal_timezone_unsupported",
        "xingshi.organizer_schedule_status_failed",
    }
)
_RETRYABLE_GATEWAY_DEPENDENCY_CODES = frozenset(
    {
        "beichen.agent_task_storage_unavailable",
        "sidecar.host_gateway_closed",
        "sidecar.host_gateway_busy",
        "sidecar.host_gateway_context_unavailable",
        "sidecar.host_gateway_unavailable",
        "sidecar.host_request_timed_out",
        "beichen.operation_busy",
        "yichen.tool_gateway_clock_unavailable",
        "yichen.tool_gateway_task_query_failed",
        "yichen.tool_gateway_unavailable",
        "xingshi.cognition.unavailable",
        "xingshi.business.unavailable",
        "xingshi.knowledge.unavailable",
        "xingshi.cognition.audit_unavailable",
        "xingshi.formal.gateway_unavailable",
        "xingshi.formal.row_restore_unavailable",
        "xingshi.formal.row_restore_busy",
        "xingshi.formal.row_restore_offline_recovery_active",
        "xingshi.offline_recovery_active",
        "xingshi.formal_job_enqueue_failed",
        "xingshi.formal_job_recovery_failed",
        "xingshi.formal_period_claim_failed",
        "xingshi.formal_state_unavailable",
    }
)
_UNKNOWN_GATEWAY_DEPENDENCY_CODE = "yichen.tool_gateway_failed"
_XINGSHI_BUSINESS_VALIDATION_ERRORS = {
    "xingshi.business.invalid_request": ("业务请求未通过校验；请核对记录、参数与来源，不要当作网络故障重试。", None),
    "xingshi.business.invalid_payload": ("业务字段不符合该数据集和操作的合同。", "payload"),
    "xingshi.business.invalid_source_refs": ("来源引用格式、数量或唯一性不符合要求；使用真实来源 ID。", "source_refs"),
    "xingshi.business.invalid_content": ("业务正文为空或超出长度限制。", "payload.content"),
    "xingshi.business.invalid_occurred_week": ("发生周必须是有效的 ISO 周；不得编造发生时间。", "payload.occurred_week"),
    "xingshi.business.invalid_period": ("周期起止日期不符合记录周期要求。", "payload.period_start/period_end"),
    "xingshi.business.invalid_identity_attributes": ("客观属性标签可自定义，未知时可为空；来源明确的通用外号、字号可登记，平台昵称归对应渠道资料，机器账号、PID和endpoint不能代填。", "payload.objective_identity_attributes"),
    "xingshi.business.invalid_objective_attribute_removals": ("删除客观属性只能列出精确普通标签；不能重复、填机器身份标签或同时设置同一个键。请修正参数，不要原样重试。", "payload.remove_objective_identity_attribute_keys"),
    "xingshi.business.invalid_clear_fields": ("只能清除当前更新定义列出的可选字段；不得重复，也不能同时设置和清除同一字段。请修正参数，不要原样重试。", "payload.clear_fields"),
    "xingshi.business.self_identity_restricted": ("北辰自身条目只可通过渠道身份字段修改通讯身份和昵称；设置托管字段、内置账号和自身出向关系不能在此写入或删除。请不要原样重试。", "payload"),
    "xingshi.business.organization_has_members": ("组织仍有成员；先精读并按用户意图处理成员关系，不能连带删除。", "record_id"),
    "xingshi.business.restore_error_requires_recovery": ("目标或依赖有未处理的恢复错误；先核对恢复状态，不要重复普通写入。", None),
    "xingshi.business.person_delete_protected": ("自身、安装根或已有治理身份的条目不可通过普通业务删除。", "person_id"),
    "xingshi.business.person_delete_governance_reference": ("此人物仍被治理记录引用；先按对应治理流程处理，不要重试删除。", "person_id"),
    "xingshi.business.person_delete_native_identity": ("此人物绑定宿主原生身份；只能按身份治理流程处理，不能用业务操作移除账号。", "person_id"),
    "xingshi.business.person_delete_organization_membership": ("此人物仍有组织成员关系；精读目标组织，只有符合用户意图才逐项使用 membership_detach。", "person_id"),
    "xingshi.business.person_delete_incoming_relationship": ("其他人物仍指向此人物；核对相关出向记录并按用户意图分别处理，不能自动级联。", "person_id"),
    "xingshi.business.person_delete_outgoing_relationship": ("此人物仍有出向关系；精读现有边，按用户意图处理后再决定是否删除。", "person_id"),
    "xingshi.business.person_delete_projection_mismatch": ("渠道或关系索引与业务记录不一致；先通过恢复流程核对，不要反复删除。", "person_id"),
    "xingshi.business.invalid_channel_identities": ("渠道身份不符合静态格式与账号绑定要求；QQ 使用 external_channel/qq/正整数十进制QQ号，不要求端点在线。", "payload.channel_identities"),
    "xingshi.business.invalid_person_relationships": ("人物出向关系不符合目标人物、标签或来源要求。", "payload.person_relationships"),
    "xingshi.business.invalid_notes": ("备注字段为空或超出长度限制。", "payload.notes"),
    "xingshi.business.invalid_title": ("标题为空或超出长度限制。", "payload.title"),
    "xingshi.business.invalid_summary": ("摘要字段为空或超出长度限制。", "payload.summary"),
    "xingshi.business.invalid_temporary_notes": ("人物临时备注为空或超出长度限制。", "payload.temporary_notes"),
    "xingshi.business.invalid_long_term_summary": ("人物长期摘要为空或超出长度限制。", "payload.long_term_summary"),
    "xingshi.business.invalid_short_summary": ("认知短摘要为空或超出长度限制。", "payload.short_summary"),
    "xingshi.business.invalid_classification_basis": ("分类依据为空或超出长度限制。", "payload.classification_basis"),
}


class YichenHostBridge(Protocol):
    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]: ...


def _request_host_gateway(
    bridge: YichenHostBridge,
    run_id: str,
    operation: str,
    payload: dict[str, object],
    *,
    local_document: bool = False,
) -> dict[str, object]:
    try:
        request = getattr(bridge, "request_local_document_tool", None) if local_document else bridge.request
        if not callable(request):
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        return request(run_id, operation, payload)
    except SidecarHostGatewayError as error:
        if operation == XINGSHI_BUSINESS_MUTATE_OPERATION:
            validation_error = _XINGSHI_BUSINESS_VALIDATION_ERRORS.get(error.code)
            if validation_error is not None:
                message, field_path = validation_error
                details = {"dependency_code": error.code}
                if field_path is not None:
                    details["field_path"] = field_path
                raise HubRuntimeError(
                    HUB_CAPABILITY_HANDLER_FAILED,
                    message,
                    retryable=False,
                    details=details,
                ) from error
        dependency_code = _safe_gateway_dependency_code(error.code)
        raise _dependency_error(
            dependency_code,
            "The YiChen host gateway request failed.",
        ) from error


def _dependency_error(dependency_code: str, message: str) -> HubRuntimeError:
    safe_code = _safe_gateway_dependency_code(dependency_code)
    return HubRuntimeError(
        HUB_CAPABILITY_HANDLER_FAILED,
        message,
        retryable=safe_code in _RETRYABLE_GATEWAY_DEPENDENCY_CODES,
        details={"dependency_code": safe_code},
    )


class _GatewayHandler:
    def __init__(
        self,
        bridge: YichenHostBridge,
        operation: str,
        response_validator: Callable[
            [dict[str, object], dict[str, object]],
            dict[str, object],
        ]
        | None = None,
        on_success: Callable[[dict[str, object], ToolExecutionContext], None]
        | None = None,
        *, implicit_chunk_guard: bool = False,
    ) -> None:
        self._bridge = bridge
        self._operation = operation
        self._response_validator = response_validator
        self._on_success = on_success
        self._implicit_chunk_guard = implicit_chunk_guard

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        payload = _normalize_gateway_payload(self._operation, arguments)
        threshold = 24 * 1024
        if self._implicit_chunk_guard:
            budget = getattr(context, "read_budget", None)
            if budget is not None:
                if budget.run_id != context.run_id or budget.invocation_id != context.invocation_id:
                    raise ValueError("Xingshi read budget binding is invalid")
                threshold = min(32768, budget.maximum_payload_bytes)
            else:
                threshold = 24 * 1024
            if threshold < 1536:
                return _chunk_read_overflow("context_budget_exceeded", payload, context, threshold=threshold)
            payload["max_output_bytes"] = min(int(payload["max_output_bytes"]), max(1024, threshold - 512))
        response = _request_host_gateway(
            self._bridge,
            str(context.run_id),
            self._operation,
            payload,
        )
        resolved = (
            response
            if self._response_validator is None
            else self._response_validator(response, payload)
        )
        if self._implicit_chunk_guard:
            if "byte_offset" not in arguments and (resolved.get("next_offset") is not None or int(resolved["total_bytes"]) > threshold):
                return _chunk_read_overflow("too_long", payload, context, threshold=threshold, total_bytes=int(resolved["total_bytes"]))
            if len(json.dumps(resolved, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")) > threshold:
                return _chunk_read_overflow("context_budget_exceeded", payload, context, threshold=threshold, total_bytes=int(resolved["total_bytes"]))
        if self._on_success is not None:
            self._on_success(resolved, context)
        return resolved


def _chunk_read_overflow(status: str, payload: dict[str, object], context: ToolExecutionContext, *, threshold: int, total_bytes: int | None = None) -> dict[str, object]:
    budget = getattr(context, "read_budget", None)
    request = dict(payload)
    request["byte_offset"] = int(payload.get("byte_offset", 0))
    return {
        "status": status, "total_bytes": total_bytes, "threshold_bytes": threshold,
        "budget_version": budget.budget_version if budget is not None else None,
        "read_request": request, "requires_explicit_paging": True,
        "requires_ledger_checkpoint": status == "context_budget_exceeded",
    }


class _CurrentToolDescribeHandler:
    def __init__(
        self,
        bridge: YichenHostBridge,
        on_success: Callable[[dict[str, object], ToolExecutionContext], None]
        | None = None,
    ) -> None:
        self._bridge = bridge
        self._on_success = on_success

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> dict[str, object]:
        if set(arguments) != {"tool_id"} or not isinstance(
            arguments.get("tool_id"), str
        ):
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "YiChen tool description requires one tool ID.",
            )
        resolved = _resolve_current_tool_arguments(
            self._bridge,
            context,
            {
                "call": {
                    "tool_id": arguments["tool_id"],
                    "arguments": {},
                }
            },
        )
        definition = resolved.get("definition")
        if not isinstance(definition, dict):
            raise _invalid_gateway_response(
                "YiChen tool description returned an invalid definition."
            )
        response: dict[str, object] = {"definition": definition}
        if self._on_success is not None:
            # The callback receives trusted bindings for D2 persistence. Only
            # the bounded public response above is returned to the model.
            self._on_success(resolved, context)
        return response


class _InvokeGateway:
    def __init__(
        self,
        bridge: YichenHostBridge,
        *,
        agent_task_registry_provider: Callable[[], AgentTaskRegistry | None]
        | None = None,
    ) -> None:
        self._bridge = bridge
        self._agent_task_registry_provider = agent_task_registry_provider
        self._prepared: dict[str, tuple[dict[str, object], float, str]] = {}
        self._lock = threading.Lock()

    def evaluate(
        self,
        request: ToolExecutionRequest,
        definition: CapabilityDefinition,
        context: ToolExecutionContext,
    ) -> CapabilityPolicyDecision:
        _validate_invoke_arguments(request.arguments)
        frozen_target = _frozen_invocation_target(
            request.arguments,
            context,
            trusted_shortcut=(
                definition.capability_id == "beichen.yichen.current_capabilities"
            ),
        )
        key = _call_key(request)
        original_call_id = getattr(context, "confirmation_followup_call_id", None)
        prepared = self._get_prepared(key, original_call_id=original_call_id)
        if original_call_id is not None and (
            prepared is None or prepared.get("status") != "confirmation_required"
        ):
            # The original owner plan no longer exists; burn its grant without dispatch.
            context.authorize_confirmation(request)
            raise _dependency_error(
                "yichen.tool_gateway_preparation_unavailable",
                "The original YiChen preparation is no longer available. No effect was started; obtain a new plan and approval.",
            )
        if prepared is None:
            resolved = _resolve_current_tool_arguments(
                self._bridge, context, request.arguments
            )
            _validate_current_invocation_target(frozen_target, resolved)
            resolved_definition = resolved["definition"]
            assert isinstance(resolved_definition, dict)
            _validate_disclosed_tool_arguments(
                {
                    "input_schema": (
                        frozen_target.input_schema
                        if frozen_target is not None
                        else resolved_definition["input_schema"]
                    )
                },
                resolved["arguments"],
            )
            prepared = _request_host_gateway(
                self._bridge,
                str(context.run_id),
                PREPARE_OPERATION,
                {
                    "invocation_id": str(request.tool_call_id),
                    "tool_id": resolved["tool_id"],
                    "catalog": resolved["catalog"],
                    "disclosure": resolved["disclosure"],
                    "arguments": resolved["arguments"],
                    "idempotency": None,
                },
                local_document=resolved["tool_id"] in LOCAL_DOCUMENT_TOOL_IDS,
            )
            expires_at = prepared.get("expires_at_unix_ms")
            if not isinstance(expires_at, int) or isinstance(expires_at, bool):
                raise _dependency_error(
                    "yichen.tool_gateway_response_invalid",
                    "YiChen tool preparation returned an invalid response.",
                )
            self._put_prepared(
                key,
                prepared,
                expires_at / 1000.0,
                str(request.tool_call_id),
            )
        status = prepared.get("status")
        if status == "ready":
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
        if status != "confirmation_required":
            raise _dependency_error(
                "yichen.tool_gateway_response_invalid",
                "YiChen tool preparation returned an invalid response.",
            )
        confirmation = prepared.get("confirmation")
        if not isinstance(confirmation, dict):
            raise _dependency_error(
                "yichen.tool_gateway_response_invalid",
                "YiChen tool preparation returned an invalid response.",
            )
        title = confirmation.get("title")
        summary = confirmation.get("summary")
        subject = "：".join(
            value for value in (title, summary) if isinstance(value, str) and value
        )
        return CapabilityPolicyDecision(
            outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
            code="yichen.tool_confirmation_required",
            message="YiChen requires user confirmation for this exact tool plan.",
            confirmation_subject=subject or "确认执行易辰工具计划",
        )

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        _validate_invoke_arguments(arguments)
        key = _context_call_key(arguments, context)
        prepared_call = self._pop_prepared(
            key, original_call_id=getattr(context, "confirmation_followup_call_id", None),
        )
        if prepared_call is None:
            raise _dependency_error(
                "yichen.tool_gateway_preparation_unavailable",
                "YiChen tool preparation is unavailable or expired.",
            )
        prepared, runtime_call_id = prepared_call
        status = prepared.get("status")
        authorized = (
            context.confirmation_grant is not None
            or getattr(context, "automatic_confirmation_approved", False) is True
        )
        if status == "confirmation_required" and not authorized:
            raise _dependency_error(
                "yichen.tool_gateway_confirmation_invalid",
                "YiChen tool confirmation was not granted.",
            )
        # Wrapper policy consent is separate from the host's exact plan.
        confirmed = status == "confirmation_required" and authorized
        preparation_id = prepared.get("preparation_id")
        if not isinstance(preparation_id, str):
            raise _dependency_error(
                "yichen.tool_gateway_response_invalid",
                "YiChen tool preparation returned an invalid response.",
            )
        task_binding: dict[str, str] | None = None
        call = arguments["call"]
        assert isinstance(call, dict)
        tool_id = call["tool_id"]
        browser_invoke = tool_id.startswith("browser.service.") or tool_id in LOCAL_DOCUMENT_TOOL_IDS
        if tool_id == WORKBENCH_TASK_SUBMIT_TOOL_ID:
            task_binding = self._bind_workbench_task(
                call.get("arguments"),
                context,
                runtime_call_id=runtime_call_id,
            )
        try:
            result = _request_host_gateway(
                self._bridge,
                str(context.run_id),
                INVOKE_OPERATION,
                {
                    "preparation_id": preparation_id,
                    "user_confirmed": confirmed,
                },
                local_document=tool_id in LOCAL_DOCUMENT_TOOL_IDS,
            )
        except HubRuntimeError as error:
            # Dispatch may already have changed the browser or delivered OS input.
            # A lost reply cannot make that action safe to repeat.
            dependency = error.details.get("dependency_code")
            if (tool_id in COMPUTER_USE_MUTATING_TOOL_IDS and error.code == HUB_CAPABILITY_HANDLER_FAILED
                    and isinstance(dependency, str) and dependency in _CU_UNCONFIRMED_TRANSPORT):
                raise _computer_use_uncertain(runtime_call_id, dependency) from error
            if (
                browser_invoke
                and error.code == HUB_CAPABILITY_HANDLER_FAILED
                and error.details.get("dependency_code") == "sidecar.host_request_timed_out"
            ):
                raise _invocation_uncertain(runtime_call_id, "sidecar.host_request_timed_out") from error
            raise
        if tool_id in COMPUTER_USE_MUTATING_TOOL_IDS and (
            result.get("tool_id") != tool_id or result.get("call_id") != runtime_call_id
            or result.get("status") not in ("succeeded", "confirmation_required", "denied", "failed", "cancelled")
            or (result.get("status") == "succeeded" and not isinstance(result.get("output"), dict))
        ):
            raise _computer_use_uncertain(runtime_call_id, "computer_use.outcome_unconfirmed")
        if browser_invoke and result.get("status") == "uncertain":
            receipt_ref = None
            native_error = result.get("error")
            if (
                result.get("tool_id") == tool_id
                and result.get("call_id") == runtime_call_id
                and result.get("output") is None
                and isinstance(native_error, dict)
                and isinstance(params := native_error.get("safe_params"), dict)
            ):
                receipt_ref = params.get("receipt_ref")
            raise _invocation_uncertain(
                runtime_call_id, "browser_service.outcome_unknown", receipt_ref
            )
        result = _resolve_registry_prompt_output(result, call, context)
        if task_binding is not None:
            result, admitted = self._project_workbench_submit_result(
                result,
                local_task_id=task_binding["local_task_id"],
            )
            if admitted is False and not _workbench_submission_is_retryable(result):
                self._mark_agent_task_submission_failed(
                    task_binding["local_task_id"],
                    result,
                    context,
                )
        # Admission is a tool result, not the answer to the user's current request.
        # Let the model explain findings or acknowledge submission in its own turn.
        return _promote_trusted_capture_response(
            result, call, context=context, runtime_call_id=runtime_call_id
        )

    def _bind_workbench_task(
        self,
        raw_arguments: object,
        context: ToolExecutionContext,
        *,
        runtime_call_id: str,
    ) -> dict[str, str]:
        if context.logical_work_thread is None or not isinstance(raw_arguments, dict):
            raise _dependency_error(
                "beichen.workbench_task_binding_invalid",
                "Workbench task ownership binding is invalid.",
            )
        goal = raw_arguments.get("goal")
        display_name = raw_arguments.get("short_name")
        if not isinstance(goal, str) or not goal.strip():
            raise _dependency_error(
                "beichen.workbench_task_binding_invalid",
                "Workbench task ownership binding is invalid.",
            )
        if display_name is not None and (
            not isinstance(display_name, str)
            or not 1 <= len(display_name) <= 10
            or any(
                ord(character) < 32 or 127 <= ord(character) <= 159
                for character in display_name
            )
        ):
            raise _dependency_error(
                "beichen.workbench_task_binding_invalid",
                "Workbench task display name is invalid.",
            )
        business_input = raw_arguments.get("business_input")
        business_target_ref = (
            business_input.get("target_ref")
            if isinstance(business_input, dict)
            and isinstance(business_input.get("target_ref"), str)
            else None
        )
        related_to_hint = raw_arguments.get("related_to_hint", "")
        feedback_prompt = raw_arguments.get("feedback_prompt", "")
        if (
            not isinstance(related_to_hint, str)
            or len(related_to_hint) > 512
            or not isinstance(feedback_prompt, str)
            or len(feedback_prompt) > 2048
        ):
            raise _dependency_error(
                "beichen.workbench_task_binding_invalid",
                "Workbench task feedback hints are invalid.",
            )
        logical_ref = context.logical_work_thread
        receipt = _request_host_gateway(
            self._bridge,
            str(context.run_id),
            WORKBENCH_TASK_BIND_OPERATION,
            {
                "call_id": runtime_call_id,
                "owner_run_id": str(context.run_id),
                "logical_work_thread_ref": logical_ref.model_dump(mode="json"),
                "task_summary": goal,
                "display_name": display_name,
                "business_target_ref": business_target_ref,
            },
        )
        allowed_fields = {
            "local_task_id",
            "caller_idempotency_key",
            "external_task_ref",
        }
        if set(receipt) != allowed_fields or not all(
            isinstance(receipt.get(field), str) and bool(receipt[field])
            for field in allowed_fields
        ):
            raise _dependency_error(
                "yichen.tool_gateway_response_invalid",
                "Workbench task ownership binding returned an invalid receipt.",
            )
        agent_tasks = self._agent_task_registry(context)
        try:
            local_task = agent_tasks.create_waiting_task(
                owner_run_id=str(context.run_id),
                task_name=display_name or _derive_agent_task_name(goal),
                task_summary=goal[:4096],
                feedback_correlation=str(receipt["local_task_id"]),
                logical_work_thread_ref=context.logical_work_thread,
                task_id=str(receipt["local_task_id"]),
                wait_seconds=None,
                business_target_ref=business_target_ref,
                related_to_hint=related_to_hint,
                feedback_prompt=feedback_prompt,
                task_kind="workbench_task",
            )
            local_task_id = getattr(local_task, "task_id")
            if local_task_id != receipt["local_task_id"]:
                raise TypeError("local agent task id is invalid")
        except Exception as error:
            raise _dependency_error(
                "beichen.agent_task_storage_unavailable",
                "The durable Beichen agent task record is unavailable.",
            ) from error
        return {field: str(receipt[field]) for field in allowed_fields}

    def _project_workbench_submit_result(
        self,
        result: dict[str, object],
        *,
        local_task_id: str,
    ) -> tuple[dict[str, object], bool | None]:
        if result.get("status") != "succeeded" or not isinstance(
            result.get("output"), dict
        ):
            if result.get("status") in {
                "uncertain",
                "denied",
                "failed",
                "cancelled",
                "timed_out",
                "confirmation_required",
            }:
                # An uncertain transport result is not a Workbench rejection.
                # The trusted host owns recovery with the original idempotency key.
                admitted = None if result.get("status") == "uncertain" else False
                return ({**result, "local_task_id": local_task_id}, admitted)
            raise _dependency_error(
                "llm.workbench.task_response_invalid",
                "Workbench returned an invalid task response.",
            )
        output = result["output"]
        assert isinstance(output, dict)
        expected_fields = {
            "operation",
            "local_task_id",
            "disposition",
            "admitted",
            "retryable",
            "retry_after_unix_ms",
            "lifecycle_state",
            "display",
            "error",
        }
        admitted = output.get("admitted")
        retryable = output.get("retryable")
        retry_after = output.get("retry_after_unix_ms")
        if (
            set(output) != expected_fields
            or output.get("operation") != "llm.task.submit.result"
            or output.get("local_task_id") != local_task_id
            or not isinstance(output.get("disposition"), str)
            or (admitted is not True and admitted is not False and admitted is not None)
            or not isinstance(retryable, bool)
            or (
                retry_after is not None
                and (
                    not isinstance(retry_after, int)
                    or isinstance(retry_after, bool)
                    or retry_after < 0
                )
            )
            or (
                admitted is None
                and (
                    output.get("disposition") != "submission_pending"
                    or retryable is not True
                )
            )
            or (
                output.get("lifecycle_state") is not None
                and not isinstance(output.get("lifecycle_state"), str)
            )
            or (
                output.get("display") is not None
                and not isinstance(output.get("display"), str)
            )
            or (
                output.get("error") is not None
                and not isinstance(output.get("error"), dict)
            )
        ):
            raise _dependency_error(
                "llm.workbench.task_response_invalid",
                "Workbench returned an invalid task response.",
            )
        projected = {
            "local_task_id": local_task_id,
            "admitted": admitted,
            "disposition": output["disposition"],
            "lifecycle_state": output.get("lifecycle_state"),
            "retryable": retryable,
            "retry_after_unix_ms": retry_after,
            "display": output.get("display"),
            "error": output.get("error"),
        }
        return ({"status": "succeeded", "output": projected}, admitted)

    def _mark_agent_task_submission_failed(
        self,
        task_id: str,
        result: dict[str, object],
        context: ToolExecutionContext,
    ) -> None:
        service = self._agent_task_registry(context)
        error = result.get("error")
        summary = json.dumps(
            error if error is not None else {"status": result.get("status")},
            ensure_ascii=False,
            sort_keys=True,
            default=str,
        )[:8192]
        self._fail_registered_agent_task(
            service, task_id, summary or "Submission failed."
        )

    @staticmethod
    def _fail_registered_agent_task(
        service: AgentTaskRegistry,
        task_id: str,
        summary: str,
    ) -> None:
        try:
            service.mark_submission_failed(
                task_id,
                failure_summary=summary,
            )
        except Exception as error:
            raise _dependency_error(
                "beichen.agent_task_storage_unavailable",
                "The Beichen agent task could not be settled.",
            ) from error

    def _agent_task_registry(
        self,
        _context: ToolExecutionContext,
    ) -> AgentTaskRegistry:
        provider = self._agent_task_registry_provider
        if provider is None:
            raise _dependency_error(
                "beichen.agent_task_storage_unavailable",
                "Workbench delegation is disabled until local agent tasks are bound.",
            )
        try:
            registry = provider()
        except Exception as error:
            raise _dependency_error(
                "beichen.agent_task_storage_unavailable",
                "The Beichen agent task service is unavailable.",
            ) from error
        if registry is None:
            raise _dependency_error(
                "beichen.agent_task_storage_unavailable",
                "The Beichen agent task service is unavailable.",
            )
        return registry

    def _get_prepared(self, key: str, *, original_call_id: str | None = None) -> dict[str, object] | None:
        now = time.time()
        with self._lock:
            self._prepared = {
                item_key: item
                for item_key, item in self._prepared.items()
                if item[1] > now
            }
            item = self._prepared.get(key)
            return item[0] if item is not None and (original_call_id is None or item[2] == original_call_id) else None

    def _put_prepared(
        self,
        key: str,
        value: dict[str, object],
        expires_at: float,
        runtime_call_id: str,
    ) -> None:
        with self._lock:
            self._prepared[key] = (value, expires_at, runtime_call_id)

    def _pop_prepared(self, key: str, *, original_call_id: str | None = None) -> tuple[dict[str, object], str] | None:
        with self._lock:
            item = self._prepared.get(key)
            if item is None or (original_call_id is not None and item[2] != original_call_id):
                return None
            item = self._prepared.pop(key, None)
        if item is None or item[1] <= time.time():
            return None
        return item[0], item[2]


def _computer_use_uncertain(call_id: str, dependency_code: str) -> HubRuntimeError:
    details = {"dependency_code": dependency_code,
               "operation_ref": hashlib.sha256(call_id.encode("utf-8")).hexdigest()[:32]}
    if re.fullmatch(r"call_[0-9a-f]{32}", call_id):
        details["call_id"] = call_id
    return HubRuntimeError(
        HUB_CAPABILITY_EXECUTION_UNCERTAIN,
        "Computer Use did not return a confirmed outcome. Read status for the original call; do not replay it or switch control paths.",
        retryable=False, details=details,
    )


def _invocation_uncertain(
    call_id: str, dependency_code: str, receipt_ref: object = None,
) -> HubRuntimeError:
    details = {
        "dependency_code": dependency_code,
        "operation_ref": hashlib.sha256(call_id.encode("utf-8")).hexdigest()[:32],
    }
    if isinstance(receipt_ref, str) and re.fullmatch(r"browser-receipt-[0-9a-f]{32}", receipt_ref):
        details["receipt_ref"] = receipt_ref
    return HubRuntimeError(
        HUB_CAPABILITY_EXECUTION_UNCERTAIN,
        "The browser operation outcome is unknown. Reconcile the original operation before retrying.",
        retryable=False,
        details=details,
    )


def _promote_trusted_capture_response(
    result: dict[str, object],
    call: dict[str, Any],
    *,
    context: ToolExecutionContext,
    runtime_call_id: str,
) -> dict[str, object] | CapabilityHandlerResult:
    # The native call-result envelope has no outer attachment channel.
    if "_response_attachments" in result:
        raise _invalid_gateway_response("YiChen returned unexpected outer attachments.")
    output = result.get("output")
    if _has_capture_attachment_marker(output, RETIRED_VISION_CAPTURE_ATTACHMENT_MARKER):
        raise _invalid_gateway_response("The retired vision tool cannot deliver capture evidence.")
    if call.get("tool_id") == BROWSER_CAPTURE_TOOL_ID:
        return _promote_browser_capture_response(result, call, context, runtime_call_id)
    if call.get("tool_id") == LOCAL_DOCUMENT_CAPTURE_TOOL_ID:
        return _promote_local_document_capture_response(result, call, context, runtime_call_id)
    if result.get("tool_id") in (BROWSER_CAPTURE_TOOL_ID, LOCAL_DOCUMENT_CAPTURE_TOOL_ID) or _has_capture_attachment_marker(
        output, YICHEN_CAPTURE_ATTACHMENT_MARKERS[BROWSER_CAPTURE_TOOL_ID],
        YICHEN_CAPTURE_ATTACHMENT_MARKERS[LOCAL_DOCUMENT_CAPTURE_TOOL_ID],
    ):
        raise _invalid_gateway_response("YiChen returned browser capture evidence for another tool.")
    tool_id = next(
        (
            candidate
            for candidate in YICHEN_CAPTURE_ATTACHMENT_MARKERS
            if candidate == call.get("tool_id")
        ),
        None,
    )
    if tool_id is None or result.get("status") != "succeeded":
        return result
    if result.get("tool_id") != tool_id or not isinstance(output, dict):
        raise _invalid_gateway_response("YiChen capture returned an invalid tool binding.")
    raw = output.get("_response_attachments")
    artifact = output.get("artifact")
    if (
        not isinstance(raw, list)
        or len(raw) != 1
        or not isinstance(artifact, dict)
    ):
        raise _invalid_gateway_response("YiChen capture returned an invalid artifact receipt.")
    try:
        attachment = AttachmentReference.model_validate(raw[0])
    except (TypeError, ValueError) as error:
        raise _invalid_gateway_response("YiChen capture returned an invalid attachment.") from error
    metadata = attachment.metadata
    marker = YICHEN_CAPTURE_ATTACHMENT_MARKERS[tool_id]
    read_only = False
    if tool_id == COMPUTER_USE_CAPTURE_TOOL_ID:
        scope = trusted_desktop_capture_scope(context.source.metadata.get("beichen_trusted_host_scope"))
        if (scope is None or scope != (metadata.get("owner_person_id"), metadata.get("workspace_id"), metadata.get("generation"))
                or not runtime_call_id or result.get("call_id") != runtime_call_id):
            raise _invalid_gateway_response("Computer Use capture is outside the admitted desktop call.")
        arguments = call.get("arguments", {})
        read_only = isinstance(arguments, dict) and "target" in arguments
        if read_only:
            target = arguments["target"]
            marker = COMPUTER_USE_READ_ONLY_ATTACHMENT_MARKER
            if (not valid_computer_use_read_only_target(target)
                    or output.get("observation_target") != target or metadata.get("observation_target") != target
                    or not computer_use_read_only_view(artifact.get("captured_view_id"))
                    or any({"frame_ref", "readback"} & record.keys() for record in (output, metadata, artifact))):
                raise _invalid_gateway_response("Computer Use read-only capture did not match the requested target.")
        else:
            frame = output.get("frame_ref")
            if (attachment.attachment_id != computer_use_attachment_id(frame)
                    or metadata.get("frame_ref") != frame
                    or "observation_target" in output or "observation_target" in metadata
                    or computer_use_read_only_view(artifact.get("captured_view_id"))):
                raise _invalid_gateway_response("Computer Use capture and its attachment refer to different frames.")
        if not read_only and "readback" in output:
            # The host owns the input ledger. Bind its observation to this capture;
            # a second image is never, by itself, proof of an application effect.
            link = output["readback"]
            if (
                not isinstance(link, dict) or set(link) != {
                    "input_call_id", "input_frame_ref", "capture_call_id", "frame_ref", "application_effect_verified"
                }
                or link["capture_call_id"] != runtime_call_id or link["frame_ref"] != frame
                or not isinstance(link["input_call_id"], str)
                or not re.fullmatch(r"call_[0-9a-f]{32}", link["input_call_id"])
                or link["input_call_id"] == runtime_call_id or link["input_frame_ref"] == frame
                or computer_use_attachment_id(link["input_frame_ref"]) is None
                or link["application_effect_verified"] is not False
            ):
                raise _invalid_gateway_response("Computer Use readback does not match this observation.")
    elif "frame_ref" in output or "frame_ref" in metadata:
        raise _invalid_gateway_response("Observation does not issue Computer Use frame references.")
    if (
        attachment.media_type.value != "image"
        or attachment.mime_type != "image/png"
        or not isinstance(artifact.get("size_bytes"), int)
        or isinstance(artifact["size_bytes"], bool)
        or not 1 <= artifact["size_bytes"] <= _CAPTURE_MAX_BYTES
        or attachment.size_bytes != artifact["size_bytes"]
        or artifact.get("mime_type") != attachment.mime_type
        or metadata.get(marker) is not True
        or any(
            other in metadata
            for other in (*YICHEN_CAPTURE_ATTACHMENT_MARKERS.values(), COMPUTER_USE_READ_ONLY_ATTACHMENT_MARKER)
            if other != marker
        )
        or "yichen_screen_capture" in metadata
        or len(attachment.locators) != 1
        or attachment.locators[0].kind.value != "local_path"
        or not attachment.locators[0].temporary
    ):
        raise _invalid_gateway_response("YiChen capture returned an invalid managed image.")
    receipt_fields = (
        "artifact_ref",
        "captured_view_id",
        "captured_at_unix_ms",
        "expires_at_unix_ms",
        "content_digest",
        "generation",
    )
    if any(
        field not in artifact or metadata.get(field) != artifact[field]
        for field in receipt_fields
    ):
        raise _invalid_gateway_response("YiChen capture attachment does not match its artifact receipt.")
    digest = metadata.get("content_digest")
    artifact_ref = metadata.get("artifact_ref")
    view_id = metadata.get("captured_view_id")
    view_prefix = "cu-" if tool_id == COMPUTER_USE_CAPTURE_TOOL_ID else "main-"
    if (
        not isinstance(digest, str)
        or not _is_sha256(digest)
        or not isinstance(artifact_ref, str)
        or re.fullmatch(r"page-capture-[0-9a-f]{16}-[0-9a-f]{32}", artifact_ref) is None
        or artifact_ref.split("-")[2] != digest[:16]
        or ((read_only or tool_id != COMPUTER_USE_CAPTURE_TOOL_ID) and attachment.attachment_id != f"att_{digest[:32]}")
        or not isinstance(view_id, str)
        or not view_id.startswith(view_prefix)
        or len(view_id) > 256
    ):
        raise _invalid_gateway_response("YiChen capture returned an invalid source receipt.")
    public_output = dict(output)
    public_output.pop("_response_attachments")
    # Only this trusted handler may lift the exact capture receipt to the
    # executor's existing attachment channel; other nested results stay intact.
    return CapabilityHandlerResult(
        output={**result, "output": public_output, "_response_attachments": raw},
        capture_tool_id=tool_id,
    )


def _has_capture_attachment_marker(output: object, *markers: str) -> bool:
    if not isinstance(output, dict) or not isinstance(output.get("_response_attachments"), list):
        return False
    return any(
        isinstance(item, dict)
        and isinstance(item.get("metadata"), dict)
        and any(marker in item["metadata"] for marker in markers)
        for item in output["_response_attachments"]
    )


def _promote_browser_capture_response(
    result: dict[str, object],
    call: dict[str, Any],
    context: ToolExecutionContext,
    runtime_call_id: str,
) -> dict[str, object] | CapabilityHandlerResult:
    output = result.get("output")
    if result.get("tool_id") != BROWSER_CAPTURE_TOOL_ID or result.get("call_id") != runtime_call_id:
        raise _invalid_gateway_response("YiChen browser capture returned an invalid call binding.")
    if result.get("status") != "succeeded":
        if output is not None:
            raise _invalid_gateway_response("A failed YiChen browser capture returned output.")
        return result
    if not isinstance(output, dict):
        raise _invalid_gateway_response("YiChen browser capture returned no command response.")
    public_output = dict(output)
    raw = public_output.pop("_response_attachments", None)
    projected = {**result, "output": public_output}
    try:
        receipt = browser_capture_receipt(projected, call_id=runtime_call_id)
        receipt.validate_request(call.get("arguments"))
        if not isinstance(raw, list) or len(raw) != 1:
            raise ValueError("one browser capture attachment is required")
        item = raw[0]
        if (
            not isinstance(item, dict)
            or set(item) != {
                "attachment_id", "media_type", "filename", "mime_type", "size_bytes", "locators", "metadata"
            }
            or type(item.get("size_bytes")) is not int
            or not isinstance(item.get("locators"), list)
            or len(item["locators"]) != 1
            or not isinstance(item["locators"][0], dict)
            or set(item["locators"][0]) != {"kind", "value", "temporary"}
            or item["locators"][0].get("temporary") is not True
            or not isinstance(item.get("metadata"), dict)
            or "desktop_worker_generation" in item["metadata"]
        ):
            raise ValueError("invalid browser capture attachment shape")
        attachment = AttachmentReference.model_validate(item)
        metadata = browser_capture_attachment_metadata(
            attachment, receipt, now_unix_ms=int(time.time() * 1_000)
        )
        if not Path(attachment.locators[0].value).is_absolute():
            raise ValueError("browser capture requires an absolute managed locator")
        scope = trusted_desktop_capture_scope(
            context.source.metadata.get("beichen_trusted_host_scope")
        )
        if scope is None:
            # Do not expose a host-local path to unscoped channels, even in JSON.
            return projected
        owner_id, workspace_id, generation = scope
        if metadata.owner_person_id != owner_id or metadata.workspace_id != workspace_id:
            raise ValueError("browser capture is outside the trusted run scope")
    except (TypeError, ValueError) as error:
        raise _invalid_gateway_response("YiChen browser capture returned invalid managed evidence.") from error
    bound = attachment.model_copy(update={
        "metadata": {**attachment.metadata, "desktop_worker_generation": generation}
    })
    return CapabilityHandlerResult(
        output={**projected, "_response_attachments": [bound.model_dump(mode="json")]},
        capture_tool_id=BROWSER_CAPTURE_TOOL_ID,
    )


def _promote_local_document_capture_response(
    result: dict[str, object],
    call: dict[str, Any],
    context: ToolExecutionContext,
    runtime_call_id: str,
) -> dict[str, object] | CapabilityHandlerResult:
    output = result.get("output")
    if result.get("tool_id") != LOCAL_DOCUMENT_CAPTURE_TOOL_ID or result.get("call_id") != runtime_call_id:
        raise _invalid_gateway_response("YiChen local document capture returned an invalid call binding.")
    if result.get("status") != "succeeded":
        if output is not None:
            raise _invalid_gateway_response("A failed YiChen local document capture returned output.")
        return result
    scope = trusted_desktop_capture_scope(context.source.metadata.get("beichen_trusted_host_scope"))
    try:
        if scope is None or not isinstance(output, dict) or set(output) != {"artifact", "_response_attachments"}:
            raise ValueError("capture requires a scoped native receipt")
        raw = output["_response_attachments"]
        if not isinstance(raw, list) or len(raw) != 1 or not isinstance(raw[0], dict):
            raise ValueError("one local document capture attachment is required")
        item = raw[0]
        if set(item) != {"attachment_id", "media_type", "filename", "mime_type", "size_bytes", "locators", "metadata"}:
            raise ValueError("invalid capture attachment shape")
        locators = item["locators"]
        if (
            type(item["size_bytes"]) is not int
            or not isinstance(locators, list) or len(locators) != 1
            or not isinstance(locators[0], dict) or set(locators[0]) != {"kind", "value", "temporary"}
            or locators[0]["temporary"] is not True
        ):
            raise ValueError("invalid local capture locator")
        attachment = AttachmentReference.model_validate(item)
        receipt = local_document_capture(
            output["artifact"], attachment, call_id=runtime_call_id,
            owner=scope, now_unix_ms=time.time_ns() // 1_000_000,
        )
        if (
            call.get("arguments") != {"intent_id": receipt.intent_id, "observation_id": receipt.observation_id}
            or not Path(attachment.locators[0].value).is_absolute()
        ):
            raise ValueError("capture does not match its frozen request")
    except (TypeError, ValueError) as error:
        raise _invalid_gateway_response("YiChen local document capture returned invalid managed evidence.") from error
    return CapabilityHandlerResult(
        output={**result, "output": {"artifact": receipt.model_dump(mode="json")},
                "_response_attachments": [attachment.model_dump(mode="json")]},
        capture_tool_id=LOCAL_DOCUMENT_CAPTURE_TOOL_ID,
    )


def _resolve_registry_prompt_output(
    result: Any,
    call: dict[str, Any],
    context: ToolExecutionContext,
) -> Any:
    if not isinstance(result, dict) or result.get("status") != "succeeded":
        return result
    output = result.get("output")
    if not isinstance(output, dict):
        return result
    def resolve_avatar(template: str) -> str:
        if "ai_avatar_control" in output:
            return resolve_ai_avatar_host_prompt(template, output["ai_avatar_control"])
        return resolve_ai_avatar_prompt_reference(template, context.source.metadata)

    tool_id = call.get("tool_id")
    if tool_id == CURRENT_CAPABILITIES_TOOL_ID and isinstance(output.get("content"), str):
        projected = {
            **output,
            "content": resolve_avatar(output["content"]),
        }
    elif (
        tool_id == MODULE_COMMANDS_TOOL_ID
        and output.get("module_id") == "system.ai_avatar"
        and isinstance(output.get("commands"), list)
    ):
        projected = {
            **output,
            "commands": [
                resolve_avatar(command)
                if isinstance(command, str) else command
                for command in output["commands"]
            ],
        }
    else:
        return result
    return {**result, "output": projected}


class _TrustedToolShortcut:
    """Stable model-facing entry that retains the trusted gateway boundary."""

    def __init__(
        self,
        bridge: YichenHostBridge,
        invoke: _InvokeGateway,
        *,
        tool_id: str,
        on_success: Callable[
            [dict[str, object], ToolExecutionContext], dict[str, object] | None
        ]
        | None = None,
    ) -> None:
        self._bridge = bridge
        self._invoke = invoke
        self._tool_id = tool_id
        self._on_success = on_success
        self._resolved: dict[str, tuple[dict[str, object], float]] = {}
        self._lock = threading.Lock()

    def evaluate(
        self,
        request: ToolExecutionRequest,
        definition: CapabilityDefinition,
        context: ToolExecutionContext,
    ) -> CapabilityPolicyDecision:
        resolved = {
            "call": {
                "tool_id": self._tool_id,
                "arguments": dict(request.arguments),
            },
        }
        adapted = request.model_copy(
            update={
                "arguments": resolved,
                "arguments_hash": canonical_json_hash(resolved),
            }
        )
        return self._invoke.evaluate(adapted, definition, context)

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        resolved = {
            "call": {
                "tool_id": self._tool_id,
                "arguments": dict(arguments),
            },
        }
        response = self._invoke.execute(resolved, context)
        if (
            self._on_success is not None
            and isinstance(response, dict)
            and response.get("status") == "succeeded"
        ):
            projected = self._on_success(response, context)
            if projected is not None:
                return projected
        return response

    def _resolve(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> dict[str, object]:
        search_payload: dict[str, object] = {
            "query": self._tool_id,
            "limit": 1,
            "cursor": None,
        }
        search = _validate_tool_search_host_response(
            _request_host_gateway(
                self._bridge,
                str(context.run_id),
                SEARCH_OPERATION,
                search_payload,
            ),
            search_payload,
        )
        tools = search["tools"]
        assert isinstance(tools, list)
        exact = [
            tool
            for tool in tools
            if isinstance(tool, dict) and tool.get("tool_id") == self._tool_id
        ]
        if len(exact) != 1:
            raise _dependency_error(
                "yichen.tool_gateway_registry_rejected",
                "The shortcut target is not visible in the trusted YiChen registry.",
            )
        catalog = search["catalog"]
        assert isinstance(catalog, dict)
        describe_payload: dict[str, object] = {
            "catalog": catalog,
            "tool_id": self._tool_id,
        }
        disclosure = _validate_tool_describe_host_response(
            _request_host_gateway(
                self._bridge,
                str(context.run_id),
                DESCRIBE_OPERATION,
                describe_payload,
            ),
            describe_payload,
        )
        receipt = disclosure["receipt"]
        assert isinstance(receipt, dict)
        resolved: dict[str, object] = {
            "tool_id": self._tool_id,
            "catalog": catalog,
            "disclosure": receipt,
            "arguments": dict(arguments),
        }
        _validate_invoke_arguments(
            {
                "call": {
                    "tool_id": self._tool_id,
                    "arguments": dict(arguments),
                }
            }
        )
        return resolved

    def _get_resolved(self, key: str) -> dict[str, object] | None:
        now = time.time()
        with self._lock:
            self._resolved = {
                item_key: item
                for item_key, item in self._resolved.items()
                if item[1] > now
            }
            item = self._resolved.get(key)
            return item[0] if item is not None else None

    def _put_resolved(
        self,
        key: str,
        value: dict[str, object],
        expires_at: float,
    ) -> None:
        with self._lock:
            self._resolved[key] = (value, expires_at)

    def _pop_resolved(self, key: str) -> dict[str, object] | None:
        with self._lock:
            item = self._resolved.pop(key, None)
        if item is None or item[1] <= time.time():
            return None
        return item[0]


class YichenGatewayCapabilityProvider:
    provider_id = "yichen_gateway"

    def __init__(
        self,
        bridge: YichenHostBridge,
        *,
        agent_task_registry_provider: Callable[[], AgentTaskRegistry | None]
        | None = None,
        disclosure_repository_provider: Callable[
            [], CapabilityDisclosureRepository | None
        ]
        | None = None,
        formal_task_observer: Callable[[FormalTaskReference, ToolExecutionContext], None]
        | None = None,
    ) -> None:
        self._bridge = bridge
        self._agent_task_registry_provider = agent_task_registry_provider
        self._disclosure_repository_provider = disclosure_repository_provider
        self._formal_task_observer = formal_task_observer

    def _observe_formal_task(
        self, response: dict[str, object], context: ToolExecutionContext
    ) -> None:
        if self._formal_task_observer is None:
            return
        receipt = response.get("run") if response.get("action") == "status" else response
        if not isinstance(receipt, dict):
            return
        run_id, job_id = receipt.get("run_id"), receipt.get("job_id")
        if isinstance(run_id, str) and isinstance(job_id, str):
            self._formal_task_observer(FormalTaskReference(run_id, job_id), context)

    def load(self) -> tuple[CapabilityRegistration, ...]:
        backup_repair = BackupRepairCapabilityProvider(self._bridge).load()
        restore_proposal = next(item for item in backup_repair
                                if item.definition.capability_id == "beichen.xingshi.repair.restore_propose")
        invoke = _InvokeGateway(
            self._bridge,
            agent_task_registry_provider=self._agent_task_registry_provider,
        )
        current_capabilities = _TrustedToolShortcut(
            self._bridge,
            invoke,
            tool_id=CURRENT_CAPABILITIES_TOOL_ID,
            on_success=self._issue_current_followups,
        )
        object_output = {"type": "object"}
        return (
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.yichen.current_capabilities",
                    llm_name=CURRENT_CAPABILITIES_SHORTCUT,
                    description=(
                        "查看当前身份和工作区的易辰能力摘要。原生对话和外部渠道均由此发现宿主浏览器 browser.service、模块、组件和工作台；它们不在北辰/序轨注册表中。回执中就绪的工作台快捷目标在下一轮按真实参数 schema 直接调用；其他目标按回执搜索、描述。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {},
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=current_capabilities,
                guard=current_capabilities,
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.yichen.search_tools",
                    llm_name="yichen_search_tools",
                    description=(
                        "搜索当前身份和工作区可见的易辰工具摘要，包括宿主浏览器 browser.service、模块、组件或 LLM 工作台工具。结果含 total/truncated/next_cursor，完整浏览须沿 next_cursor 续查；我的记忆、治理、执行回执和副作用对账请用 beichen_list_capabilities。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "query": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 256,
                            },
                            "package_id": {
                                "type": "string",
                                "minLength": 3,
                                "maxLength": 128,
                            },
                            "limit": {"type": "integer", "minimum": 1, "maximum": 100},
                            "cursor": {"type": "integer", "minimum": 0},
                        },
                        "additionalProperties": False,
                    },
                    output_schema=_tool_search_output_schema(),
                    foundational=False,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_GatewayHandler(
                    self._bridge,
                    SEARCH_OPERATION,
                    _validate_tool_search_response,
                    self._issue_followup("beichen.yichen.describe_tool"),
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.yichen.describe_tool",
                    llm_name="yichen_describe_tool",
                    description=(
                        "读取一个当前可见的易辰工具定义；宿主在内部解析并绑定当前目录和披露凭据。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "tool_id": {
                                "type": "string",
                                "minLength": 3,
                                "maxLength": 128,
                            },
                        },
                        "required": ["tool_id"],
                        "additionalProperties": False,
                    },
                    output_schema=_tool_describe_output_schema(),
                    foundational=False,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_CurrentToolDescribeHandler(
                    self._bridge,
                    self._issue_followup("beichen.yichen.invoke_tool"),
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.yichen.invoke_tool",
                    llm_name="yichen_invoke_tool",
                    description=(
                        "准备并调用一个已披露的易辰工具。易辰会重新核验作用域和参数 Schema；重要副作用计划须暂停并取得用户对精确计划的确认。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "call": {"type": "object"},
                        },
                        "required": ["call"],
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    foundational=False,
                    side_effect=CapabilitySideEffect.NONE,
                ),
                handler=invoke,
                guard=invoke,
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.yichen.get_task",
                    llm_name="yichen_get_task",
                    description="查询任务型易辰工具返回的一个任务。",
                    input_schema={
                        "type": "object",
                        "properties": {
                            "task_id": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 128,
                            }
                        },
                        "required": ["task_id"],
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_GatewayHandler(self._bridge, TASK_OPERATION),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.xingshi.get_cognition",
                    llm_name="xingshi_get_cognition",
                    description=(
                        "分块读取一条精确认知，保证 UTF-8 边界。使用快速映射返回的 cognition_id 和 modified_at，并沿 next_offset 读到 null 才算完整读取。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "cognition_id": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 256,
                            },
                            "modified_at": _xingshi_modified_at_schema(),
                            "byte_offset": {
                                "type": "integer",
                                "minimum": 0,
                                "maximum": MAX_XINGSHI_LEDGER_RECORD_BYTES,
                            },
                            "max_output_bytes": {
                                "type": "integer",
                                "minimum": 1024,
                                "maximum": 32768,
                            },
                        },
                        "required": ["cognition_id", "modified_at"],
                        "additionalProperties": False,
                    },
                    output_schema=_guarded_chunk_output_schema(
                        "cognition_id",
                        include_revision=False,
                        include_modified_at=True,
                    ),
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_GatewayHandler(
                    self._bridge,
                    COGNITION_GET_OPERATION,
                    _validate_cognition_chunk_response,
                    implicit_chunk_guard=True,
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.xingshi.query_business",
                    llm_name="xingshi_query",
                    description=(
                        "查询北辰所属工作区正式记忆、事件、认知映射、临时知识、关系、组织及周期记录摘要。普通回忆用 formal_memory，仅回忆对话用 formal_memory_dialogue；都是北辰主动内部读取，省略 source_path 可跨本工作区已有渠道，不授当前对话者读取或转发权。已知来源时按回执 source_path 用精确领域、端点及会话筛选，不猜 ID。query_text 是整串子串匹配，不是多关键词 OR，空结果先缩短词或用 null。正式记忆首查固定入库高水位，从新到旧沿 next_cursor 续查，offset 保持0；省略 cursor 开新快照追新。其他数据集仍沿 next_offset。用返回的 read_dataset、record_id、modified_at 精读。只在执行或投递故障需要技术证据时，沿已知 run/task/event ID 用 xsy.system_events.latest/read 查系统日志。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "dataset": {
                                "type": "string",
                                "enum": list(XINGSHI_BUSINESS_QUERY_DATASETS),
                            },
                            "query_text": {
                                "anyOf": [
                                    {
                                        "type": "string",
                                        "maxLength": 4096,
                                    },
                                    {"type": "null"},
                                ]
                            },
                            "source_path": _formal_memory_source_path_schema(),
                            "cursor": {
                                "anyOf": [{"type": "string", "minLength": 1, "maxLength": 32768}, {"type": "null"}],
                                "description": "正式记忆续页原样传 next_cursor；保持 dataset/query_text/source_path 不变，offset=0。省略则显式追新。",
                            },
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 50,
                            },
                            "offset": {
                                "type": "integer",
                                "minimum": 0,
                                "maximum": 10000,
                            },
                            "max_output_bytes": {
                                "type": "integer",
                                "minimum": 1024,
                                "maximum": 40960,
                            },
                        },
                        "required": ["dataset"],
                        "additionalProperties": False,
                    },
                    output_schema=_query_output_schema(
                        list(XINGSHI_BUSINESS_QUERY_DATASETS),
                        include_search_guidance=True,
                    ),
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_GatewayHandler(
                    self._bridge,
                    XINGSHI_BUSINESS_QUERY_OPERATION,
                    _validate_query_response,
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.xingshi.get_business",
                    llm_name="xingshi_get_record",
                    description=(
                        "按 UTF-8 边界分块精读业务记录。使用 xingshi_query 返回的 read_dataset、record_id 和 modified_at，沿 next_offset 读到 null；formal_memory_dialogue 也可原样作为 dataset，宿主映射到 formal_memory 正文。确需重读正文指向的对话附件时，按名发现 beichen.history.read_attachment，使用 source_kind=m01_information 及正文原样的 origin_m01_information_id，不用 source_event_id；没有该字段的可验证值时不猜。普通回忆以正式记忆为准；内部记录不证明已送达，也不授向当前渠道披露正文、来源或附件的权利。纯生命周期及交付失败技术记录不作为记忆正文返回；执行或投递故障沿 run/task/event ID 用 xsy.system_events.latest/read 查系统日志。认知正文用 xingshi_get_cognition，历史审计用 xingshi_audit_cognition。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "dataset": {
                                "type": "string",
                                "enum": list(XINGSHI_BUSINESS_GET_DATASETS),
                            },
                            "record_id": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 256,
                            },
                            "modified_at": _xingshi_modified_at_schema(),
                            "byte_offset": {
                                "type": "integer",
                                "minimum": 0,
                                "maximum": MAX_XINGSHI_LEDGER_RECORD_BYTES,
                            },
                            "max_output_bytes": {
                                "type": "integer",
                                "minimum": 1024,
                                "maximum": 32768,
                            },
                        },
                        "required": ["dataset", "record_id", "modified_at"],
                        "additionalProperties": False,
                    },
                    output_schema=_guarded_chunk_output_schema(
                        "record_id",
                        include_dataset=True,
                        include_revision=False,
                        include_modified_at=True,
                    ),
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_GatewayHandler(
                    self._bridge,
                    XINGSHI_BUSINESS_GET_OPERATION,
                    _validate_business_chunk_response,
                    implicit_chunk_guard=True,
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.xingshi.audit_cognition",
                    llm_name="xingshi_audit_cognition",
                    description=(
                        "审计追加式认知修订账本。action=query 必须指定具体 cognition、revision、run 或 commit 目标，返回有界摘要；action=read 按精确 revision_id 分块展开完整不可变记录并核验 UTF-8。两种模式都必须说明具体审计理由；普通认知检索应使用快速映射和精读。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["query", "read"],
                            },
                            "cognition_id": {
                                "anyOf": [
                                    {
                                        "type": "string",
                                        "minLength": 1,
                                        "maxLength": 256,
                                    },
                                    {"type": "null"},
                                ]
                            },
                            "revision_id": {
                                "anyOf": [
                                    {
                                        "type": "string",
                                        "minLength": 1,
                                        "maxLength": 256,
                                    },
                                    {"type": "null"},
                                ]
                            },
                            "origin_run_id": {
                                "anyOf": [
                                    {
                                        "type": "string",
                                        "minLength": 1,
                                        "maxLength": 256,
                                    },
                                    {"type": "null"},
                                ]
                            },
                            "commit_id": {
                                "anyOf": [
                                    {
                                        "type": "string",
                                        "minLength": 1,
                                        "maxLength": 256,
                                    },
                                    {"type": "null"},
                                ]
                            },
                            "audit_reason": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 512,
                            },
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 50,
                            },
                            "offset": {
                                "type": "integer",
                                "minimum": 0,
                                "maximum": 10000,
                            },
                            "byte_offset": {
                                "type": "integer",
                                "minimum": 0,
                                "maximum": MAX_XINGSHI_LEDGER_RECORD_BYTES,
                            },
                            "max_output_bytes": {
                                "type": "integer",
                                "minimum": 1024,
                                "maximum": 40960,
                            },
                        },
                        "required": ["action", "audit_reason"],
                        "allOf": [
                            {
                                "if": {
                                    "properties": {"action": {"const": "read"}},
                                    "required": ["action"],
                                },
                                "then": {
                                    "properties": {
                                        "max_output_bytes": {
                                            "type": "integer",
                                            "minimum": 1024,
                                            "maximum": 32768,
                                        }
                                    },
                                    "required": ["revision_id"],
                                },
                            },
                            {
                                "if": {
                                    "properties": {"action": {"const": "query"}},
                                    "required": ["action"],
                                },
                                "then": {"not": {"required": ["byte_offset"]}},
                            },
                        ],
                        "anyOf": [
                            {
                                "properties": {"cognition_id": {"type": "string"}},
                                "required": ["cognition_id"],
                            },
                            {
                                "properties": {"revision_id": {"type": "string"}},
                                "required": ["revision_id"],
                            },
                            {
                                "properties": {"origin_run_id": {"type": "string"}},
                                "required": ["origin_run_id"],
                            },
                            {
                                "properties": {"commit_id": {"type": "string"}},
                                "required": ["commit_id"],
                            },
                        ],
                        "additionalProperties": False,
                    },
                    output_schema=_audit_output_schema(),
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_GatewayHandler(
                    self._bridge,
                    XINGSHI_COGNITION_AUDIT_OPERATION,
                    _validate_audit_response,
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.xingshi.mutate_business",
                    llm_name="xingshi_mutate_business",
                    description=(
                        "审慎创建、修订、退役或删除允许的上层星识业务记录。先用 xingshi_query 查找，再按需用 xingshi_get_record 精读，取得精确 ID 与 modified_at；已有可信的当前记录和版本时不要重复查询。每次操作必须有具体理由，source_refs 必须显式填写。周记、月记、年记可填 []；其他数据集及人物关系边至少提供一条真实来源，不编造引用。日记 update 用本次 source_refs 替换旧引用，不自动继承；普通写入不推进整理来源水位。更新、删除、退役和移除成员必须使用宿主返回的精确 ID，并将读取到的 modified_at 原样填入 expected_modified_at。不得修改正式记忆、系统日志、治理、派生映射、账本或任意表/SQL。人物关系支持 create 和 update，以及依赖允许时的 delete；create 填完整业务字段，由领域宿主分配真实 PID_ 与 modified_at，不填person_id或角色；update 以 person_id、expected_modified_at 和 payload 局部字段 patch 提交。delete 必须精读后用同一精确 person_id、expected_modified_at 和真实来源，不带 payload。只能按明确意图删除普通条目；自身、原生身份、治理及现存出向/入向或组织依赖阻断，不自动级联或绕过。删除成功为 deleted，仅清除该人物一致的普通渠道绑定，PID 保留为退役记录且不复用；不是清除历史记忆。只按原 mutation_id 核验或重放，不要对已移除目标另起写入。认知、知识和社会关系主附表允许直接新建修改，自动整理不排斥直接修订。人物、有向关系目标、组织成员均须先查询真实 PID_，不能用 QQ 号或渠道账号代替。objective_identity_attributes 按键合并，标签可自定义，不要求real_name，未知时保持空对象；仅 update 可用 remove_objective_identity_attribute_keys 按精确标签删除，省略键或传空对象不会删除。同一键不能同时设置和删除。按来源语义而非标签词名区分人物属性与平台资料。来源明确的真实姓名或通用简称、外号、字号可登记为客观属性；仅见QQ平台昵称只能登记到该渠道nicknames/attributes，不能推断真实姓名。PID、渠道账号、域与endpoint是宿主机器身份选择器，不退存客观属性。登记或增删非原生渠道身份使用 channel_identities 的 action=upsert/remove、ingress_domain、stable_endpoint、channel_account_id，由宿主计算稳定键并校验唯一归属。创建时未知渠道可填[]，空绑定不能用于在线识别人；不能改原生账号、权限组或治理字段，新人物默认非特权。一个渠道可有多个账号ID，nicknames和attributes只作参考，不用于身份绑定或权限判定。服务器owner或administrator角色不等于本机原生主人，不能凭角色或同名资料合并人物或提升权限。QQ 可直接使用 ingress_domain=external_channel、stable_endpoint=qq、channel_account_id=<人物QQ号> 的静态格式，不要求先连接机器人或知道机器人QQ号；QQ号填正整数十进制文本，宿主归一化外围空白和前导零。既有 qq:<机器人QQ号> 精确绑定仍兼容，真实QQ来源会同时核对精确与静态平台绑定，不同人物命中明确冲突，不能自动合并或重绑。其他自定义渠道使用来源明确的精确域、端点和账号，不要求端点在线；未知格式先查询或询问，不猜端点，不退回客观身份字段存账号。用户自称、昵称和填写的source字符串不能替代宿主可信来源。person_relationships 替换此人的全部出向关系：先读现有边及目标 person_id，保留无关边并提供真实来源；[] 清空全部出向关系。关系边不授予权限。北辰自身条目只用于通讯身份与称呼，display_name 和备注由宿主托管，不能写个人资料或自身出向关系；其他人的关系可指向自身。自身通过 channel_identities 管理外部通讯账号及昵称；固定 system_internal/module:beichen/beichen:self 只允许 upsert nicknames，显式数组替换、[] 清空、省略保留，不能删除固定账号。某些更新的 payload.clear_fields 仅清除工具定义列出的可选字段；字段省略不等于清除，不得同时设置和清除。正式周期记录沿用其来源期间。更新及成员更新回执 disposition=unchanged 表示业务内容未改变，modified_at 保持原值；不要重发同一修改，按需只读核验或结束。"
                    ),
                    input_schema=_xingshi_business_mutation_input_schema(),
                    output_schema=_xingshi_business_mutation_output_schema(),
                    foundational=False,
                    side_effect=CapabilitySideEffect.WRITE,
                ),
                handler=_GatewayHandler(
                    self._bridge,
                    XINGSHI_BUSINESS_MUTATE_OPERATION,
                    _validate_xingshi_business_mutation_response,
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.xingshi.run_formal",
                    llm_name="xingshi_run_formal",
                    description=(
                        "主动整理或手动指定范围前，先 action=status 读取当前时区时间、真实来源进度和规则；已有 run_id 时只查状态，不重复启动。action=run（默认）通过可信宿主提交一次正式日事件、日认知与临时知识、日关系与组织、周复盘、月记、年记或月备份任务。成功或无操作才推进各自来源水位，失败或取消不推进。period_key 是内容周期而非触发日，例如8月30日00:05触发的日任务对应8月29日。source_selection 可指定闭区间起点 start_at、开区间终点 end_before 及查询得到的精确 source_ids；时间使用含时区 ISO 格式，缺省采用配置时区。日任务可跨多日，周记限于其 ISO 周；月/年任务仍采用周记/月记来源而非原始记忆。允许提前写周期记录，后续任务用剩余来源续写。多周期任务保留当前账本并逐个提交，前一个成功后再执行下一个。普通编辑用 xingshi_mutate_business，不推进来源覆盖；禁止编造来源 ID 或手设水位。写社会关系前先查真实 PID_，不得用 QQ 号或渠道账号代替；人物不存在时，daily_relationship_and_organization 通过宿主 existing_person=false 选择器暂存完整关系行，成功后查询实际 PID_ 再更新。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "action": {
                                "type": "string",
                                "enum": ["run", "status"],
                                "default": "run",
                            },
                            "run_id": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 256,
                                "description": "仅 action=status 可传的精确 run ID。",
                            },
                            "task_kind": {
                                "type": "string",
                                "enum": list(XINGSHI_FORMAL_TASK_KINDS),
                            },
                            "period_key": {
                                "type": "string",
                                "minLength": 4,
                                "maxLength": 10,
                                "pattern": (
                                    "^[0-9]{4}(?:-W[0-9]{2}|-[0-9]{2}(?:-[0-9]{2})?)?$"
                                ),
                            },
                            "source_selection": {
                                "type": "object",
                                "properties": {
                                    "start_at": {
                                        "type": "string",
                                        "minLength": 10,
                                        "maxLength": 64,
                                    },
                                    "end_before": {
                                        "type": "string",
                                        "minLength": 10,
                                        "maxLength": 64,
                                    },
                                    "source_ids": {
                                        "type": "array",
                                        "maxItems": 10000,
                                        "items": {
                                            "type": "string",
                                            "minLength": 1,
                                            "maxLength": 160,
                                        },
                                    },
                                },
                                "additionalProperties": False,
                                "description": "可选的手动来源范围；省略字段沿用正常周期规则。日/周任务来源 ID 为记忆 ID，月/年任务为前置周期记录 ID；备份不支持此参数。",
                            },
                        },
                        "additionalProperties": False,
                        "allOf": [
                            {
                                "if": {
                                    "properties": {"action": {"const": "status"}},
                                    "required": ["action"],
                                },
                                "then": {
                                    "not": {
                                        "anyOf": [
                                            {"required": ["task_kind"]},
                                            {"required": ["period_key"]},
                                            {"required": ["source_selection"]},
                                        ]
                                    },
                                },
                                "else": {
                                    "required": ["task_kind", "period_key"],
                                    "not": {"required": ["run_id"]},
                                },
                            },
                            {
                                "if": {
                                    "properties": {
                                        "task_kind": {
                                            "enum": [
                                                "daily_event",
                                                "daily_cognition_and_temporary_knowledge",
                                                "daily_relationship_and_organization",
                                            ]
                                        }
                                    },
                                    "required": ["task_kind"],
                                },
                                "then": {
                                    "properties": {
                                        "period_key": {
                                            "pattern": (
                                                "^[0-9]{4}-(?:0[1-9]|1[0-2])-"
                                                "(?:0[1-9]|[12][0-9]|3[01])$"
                                            )
                                        }
                                    }
                                },
                            },
                            {
                                "if": {
                                    "properties": {
                                        "task_kind": {"const": "weekly_journal"}
                                    },
                                    "required": ["task_kind"],
                                },
                                "then": {
                                    "properties": {
                                        "period_key": {
                                            "pattern": ("^[0-9]{4}-W[0-9]{2}$")
                                        }
                                    }
                                },
                            },
                            {
                                "if": {
                                    "properties": {
                                        "task_kind": {
                                            "enum": [
                                                "monthly_journal",
                                                "monthly_backup",
                                            ]
                                        }
                                    },
                                    "required": ["task_kind"],
                                },
                                "then": {
                                    "properties": {
                                        "period_key": {
                                            "pattern": ("^[0-9]{4}-(?:0[1-9]|1[0-2])$")
                                        }
                                    }
                                },
                            },
                            {
                                "if": {
                                    "properties": {
                                        "task_kind": {"const": "yearly_journal"}
                                    },
                                    "required": ["task_kind"],
                                },
                                "then": {
                                    "properties": {
                                        "period_key": {"pattern": "^[0-9]{4}$"}
                                    }
                                },
                            },
                        ],
                    },
                    output_schema=_formal_run_output_schema(),
                    foundational=True,
                    side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                ),
                handler=_GatewayHandler(
                    self._bridge,
                    XINGSHI_FORMAL_RUN_ONCE_OPERATION,
                    _validate_formal_run_response,
                    on_success=self._observe_formal_task,
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.xingshi.restore_row",
                    llm_name="xingshi_restore_row",
                    description=(
                        "精确单行恢复的兼容提案入口，与原修复 owner 共用。必须传可信 source、精确业务键、批准前像 expected_current 和理由；返回冻结 proposal 等待原本机确认，不再直接写入。仅支持 owner 接受的兼容结构；禁止任意行 JSON、路径、SQL 或脚本。派生表仍需原 owner 重建。"
                    ),
                    input_schema=restore_proposal.definition.input_schema,
                    output_schema=restore_proposal.definition.output_schema,
                    access_profile=CapabilityAccessProfile.REPAIR_ONLY,
                    canonical_action_ref="system.maintenance",
                    foundational=False,
                    side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                ),
                handler=restore_proposal.handler,
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.xingshi.basic_store_probe",
                    llm_name="xingshi_basic_store_probe",
                    description=(
                        "读取当前身份和工作区的星识云图基础存储状态。恢复前必须先调用本工具，"
                        "并向用户准确报告 state、diagnostic_code、quarantine_reason、"
                        "storage_failure_confirmed 和 connection_replacement_available；"
                        "不得把推测写成检查结果。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {},
                        "additionalProperties": False,
                    },
                    output_schema=_xingshi_basic_store_probe_output_schema(),
                    foundational=False,
                    side_effect=CapabilitySideEffect.READ,
                ),
                handler=_GatewayHandler(
                    self._bridge,
                    XINGSHI_FORMAL_BASIC_STORE_PROBE_OPERATION,
                    _validate_xingshi_basic_store_probe_response,
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.xingshi.basic_store_recover",
                    llm_name="xingshi_basic_store_recover",
                    description=(
                        "异步受理现有的星识云图基础存储恢复闭环。先完成状态探测并准确报告结果。"
                        "运行时已进入最小自修复状态时，进入即已授权此固定步骤，无需再次询问密码、"
                        "身份或用户同意，直接传 effect_confirmed=true 兼容既有协议；"
                        "非自修复状态仍遵守正常维护授权及明确恢复确认要求。"
                        "探测健康且没有活动修复缓存时无需恢复；本工具不是任意模块热重载。"
                        "本工具返回 accepted 只表示已受理，不表示恢复成功、队列已经结算或认知"
                        "任务已经完成，本轮必须结束。成功的 owner 完成回执会在 result.outcome.data 中"
                        "提供 task_queue_settled、automatic_resume、任务和模型取消计数；"
                        "即使完成回执 state=failed 且 result=null，也必须先读取 task_settlement，"
                        "其中可能保留数据库事务已经提交的同类结算事实，不得据整体失败假定无副作用"
                        "或重复已提交的结算。"
                        "model_cancellation_gap_count 非零时仍存在物理模型边界不确定性，禁止自动"
                        "重跑。后续新一轮必须再次调用 xingshi_basic_store_probe 核验。已完成"
                        "历史、正式数据、水位和"
                        "修复证据必须保留；受影响的未完成任务由北辰依据真实回执决定另行补做或"
                        "留待下一周期，不强制，受限修复回合不得直接重跑认知。正式回放、读回核验、"
                        "队列结算及缓存关闭完成前保留修复缓存。"
                        "不得声称执行了 SQL、文件"
                        "替换、脚本或第二套恢复流程。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "effect_confirmed": {"const": True},
                        },
                        "required": ["effect_confirmed"],
                        "additionalProperties": False,
                    },
                    output_schema=_xingshi_basic_store_recover_output_schema(),
                    access_profile=CapabilityAccessProfile.REPAIR_ONLY,
                    canonical_action_ref="system.maintenance",
                    foundational=False,
                    side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                ),
                handler=_GatewayHandler(
                    self._bridge,
                    XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION,
                    _validate_xingshi_basic_store_recover_response,
                ),
            ),
            *backup_repair,
        )

    def _issue_followup(
        self,
        capability_id: str,
    ) -> Callable[[dict[str, object], ToolExecutionContext], None]:
        def issue(
            _response: dict[str, object],
            context: ToolExecutionContext,
        ) -> None:
            provider = self._disclosure_repository_provider
            repository = provider() if provider is not None else None
            if repository is None:
                return
            self._issue_followup_receipt(
                repository, capability_id, _response, context
            )

        return issue

    def _issue_followup_receipt(
        self,
        repository: CapabilityDisclosureRepository,
        capability_id: str,
        response: dict[str, object],
        context: ToolExecutionContext,
    ) -> CapabilityDefinitionReceipt:
        definition = next(
            (
                item
                for item in context.catalog_snapshot.capabilities
                if item.capability_id == capability_id
            ),
            None,
        )
        if definition is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_HANDLER_FAILED,
                "The YiChen control follow-up is not registered.",
            )
        invocation_target = None
        expires_at = None
        if capability_id == "beichen.yichen.invoke_tool":
            invocation_target = _invocation_target_from_resolved(response)
            disclosure = response["disclosure"]
            assert isinstance(disclosure, dict)
            try:
                expires_at = datetime.fromtimestamp(
                    disclosure["expires_at_unix_ms"] / 1000, timezone.utc
                )
            except (OverflowError, OSError, TypeError, ValueError) as error:
                raise _invalid_gateway_response(
                    "YiChen tool disclosure returned an invalid expiry."
                ) from error
        return repository.issue_definition_receipt(
            definition=definition,
            catalog_generation=context.catalog_snapshot.generation,
            catalog_hash=context.catalog_snapshot.catalog_hash,
            work_mode=context.work_mode,
            control_mode=context.control_mode,
            run_id=context.run_id,
            invocation_id=context.invocation_id,
            logical_work_thread=context.logical_work_thread,
            invocation_target=invocation_target,
            expires_at=expires_at,
        )

    def _issue_current_followups(
        self,
        response: dict[str, object],
        context: ToolExecutionContext,
    ) -> dict[str, object]:
        provider = self._disclosure_repository_provider
        repository = provider() if provider is not None else None
        if repository is None:
            return response
        navigation_ids = {
            "beichen.yichen.search_tools", "beichen.yichen.describe_tool"
        }
        for capability_id in sorted(navigation_ids):
            self._issue_followup_receipt(
                repository, capability_id, response, context
            )
        definitions = {
            item.capability_id: item for item in context.catalog_snapshot.capabilities
        }
        invoke_definition = definitions.get("beichen.yichen.invoke_tool")
        reserved_ids = navigation_ids | (D0_CAPABILITY_IDS | DIRECT_INTERNAL_CAPABILITY_IDS)
        schema_budget = MAX_TYPED_INVOCATION_SCHEMA_BYTES - sum(
            provider_tool_schema_bytes(item.to_tool_definition())
            for capability_id, item in definitions.items()
            if capability_id in reserved_ids and not item.foundational
        )
        targets: list[CapabilityInvocationTarget] = []
        shortcuts: list[dict[str, object]] = []
        # Fixed target IDs select a bounded shortcut set, never authorization
        # from registry prose. The native host still owns visibility and schema.
        for tool_id in (WORKBENCH_TASK_SUBMIT_TOOL_ID, MODULE_COMMANDS_TOOL_ID):
            shortcut: dict[str, object] = {
                "tool_name": "yichen_invoke_tool",
                "tool_id": tool_id,
                "status": "unavailable",
            }
            try:
                if invoke_definition is None:
                    raise _invalid_gateway_response(
                        "The YiChen invocation capability is not registered."
                    )
                resolved = _resolve_current_tool_arguments(
                    self._bridge,
                    context,
                    {"call": {"tool_id": tool_id, "arguments": {}}},
                )
                target = _invocation_target_from_resolved(resolved)
                if targets and (
                    target.catalog_generation != targets[0].catalog_generation
                    or target.catalog_hash != targets[0].catalog_hash
                ):
                    raise HubRuntimeError(
                        "beichen.capability_disclosure_stale",
                        "Shortcut targets changed host catalog during disclosure.",
                    )
                proposed = sorted([*targets, target], key=lambda item: item.tool_id)
                if build_typed_invocation_projection(
                    definition=invoke_definition,
                    targets=proposed,
                    schema_budget=schema_budget,
                ) is None:
                    raise _dependency_error(
                        "yichen.tool_gateway_schema_rejected",
                        "The shortcut does not fit the provider schema budget.",
                    )
                receipt = self._issue_followup_receipt(
                    repository, "beichen.yichen.invoke_tool", resolved, context
                )
                targets = proposed
                shortcut["status"] = "ready"
                shortcut["expires_at_unix_ms"] = int(
                    receipt.expires_at.timestamp() * 1000
                )
            except HubRuntimeError as error:
                shortcut["reason_code"] = error.details.get(
                    "dependency_code", error.code
                )
            shortcuts.append(shortcut)
        output = response.get("output")
        if not isinstance(output, dict):
            return response
        projected: dict[str, object] = {
            "shortcuts_guidance": (
                "优先以本次 shortcuts 的状态为准，而不是摘要中的示例。status=ready "
                "表示已取得宿主真实定义并签发有期限的授权；下一轮可按 yichen_invoke_tool "
                "实际提供的目标参数 schema 直接调用，无需再次搜索或描述。status=unavailable "
                "的目标不可直接执行；仅在需要细节控制或其他目标时使用已开放的搜索、描述入口。"
                "expires_at_unix_ms 是将本次披露提升为下一轮调用授权的截止时间；"
                "未在期限内取得本轮调用授权，或身份、工作区、目录变化后须重新查询。"
            ),
            "shortcuts": shortcuts,
        }
        projected.update(
            (key, value) for key, value in output.items() if key not in projected
        )
        return {**response, "output": projected}


def _catalog_binding_schema() -> dict[str, object]:
    return {
        "type": "object",
        "properties": {
            "generation": {"type": "integer", "minimum": 0},
            "catalog_hash": {
                "type": "string",
                "pattern": "^[0-9a-f]{64}$",
            },
        },
        "required": ["generation", "catalog_hash"],
        "additionalProperties": False,
    }


def _disclosure_binding_schema() -> dict[str, object]:
    return {
        "type": "object",
        "properties": {
            "disclosure_id": {"type": "string", "minLength": 1, "maxLength": 128},
            "tool_id": {"type": "string", "minLength": 3, "maxLength": 128},
            "definition_hash": {
                "type": "string",
                "pattern": "^[0-9a-f]{64}$",
            },
            "catalog": _catalog_binding_schema(),
            "issued_at_unix_ms": {"type": "integer", "minimum": 0},
            "expires_at_unix_ms": {"type": "integer", "minimum": 1},
        },
        "required": [
            "disclosure_id",
            "tool_id",
            "definition_hash",
            "catalog",
            "issued_at_unix_ms",
            "expires_at_unix_ms",
        ],
        "additionalProperties": False,
    }


def _tool_package_summary_schema() -> dict[str, object]:
    return {
        "type": "object",
        "properties": {
            "package_id": {"type": "string"},
            "version": {"type": "string"},
            "display_name": {"type": "string"},
            "summary": {"type": "string"},
            "tool_ids": {"type": "array", "items": {"type": "string"}},
        },
        "required": ["package_id", "version", "display_name", "summary", "tool_ids"],
        "additionalProperties": False,
    }


def _tool_summary_schema() -> dict[str, object]:
    properties = {
        field: {"type": "string"}
        for field in (
            "tool_id",
            "package_id",
            "version",
            "display_name",
            "summary",
            "execution_mode",
            "side_effect",
            "risk",
            "confirmation_policy",
        )
    }
    return {
        "type": "object",
        "properties": properties,
        "required": list(properties),
        "additionalProperties": False,
    }


def _tool_search_output_schema() -> dict[str, object]:
    return {
        "type": "object",
        "properties": {
            "packages": {"type": "array", "items": _tool_package_summary_schema()},
            "tools": {"type": "array", "items": _tool_summary_schema()},
            "total": {"type": "integer", "minimum": 0},
            "truncated": {"type": "boolean"},
            "next_cursor": {
                "anyOf": [
                    {"type": "integer", "minimum": 1},
                    {"type": "null"},
                ]
            },
        },
        "required": [
            "packages",
            "tools",
            "total",
            "truncated",
            "next_cursor",
        ],
        "additionalProperties": False,
    }


def _tool_describe_output_schema() -> dict[str, object]:
    return {
        "type": "object",
        "properties": {
            "definition": {"type": "object"},
        },
        "required": ["definition"],
        "additionalProperties": False,
    }


_XINGSHI_MUTATION_IDENTIFIER_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:/-]{0,159}$"
_XINGSHI_CANONICAL_SOURCE_PATTERN = (
    r"^[0-9]{8}-[0-9]{9}[+-][0-9]{4}-[0-9A-HJKMNP-TV-Z]{10}$"
)
_XINGSHI_SOURCE_ALIAS_PATTERN = r"^[A-Za-z0-9._:/-]{1,160}$"
_XINGSHI_MUTATION_WEEK_PATTERN = r"^[0-9]{4}-W(?:0[1-9]|[1-4][0-9]|5[0-3])$"
_XINGSHI_MUTATION_DATE_PATTERN = (
    r"^[0-9]{4}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])$"
)
_XINGSHI_RFC3339_DATETIME_PATTERN = (
    r"^[0-9]{4}-[0-9]{2}-[0-9]{2}[Tt]"
    r"(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\.[0-9]+)?"
    r"(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])$"
)


def _xingshi_modified_at_schema() -> dict[str, object]:
    return {
        "type": "string",
        "minLength": 1,
        "maxLength": 64,
        "format": "date-time",
        "pattern": _XINGSHI_RFC3339_DATETIME_PATTERN,
    }


def _is_xingshi_modified_at(value: object) -> bool:
    if (
        not isinstance(value, str)
        or not 1 <= len(value) <= 64
        or re.fullmatch(_XINGSHI_RFC3339_DATETIME_PATTERN, value) is None
    ):
        return False
    try:
        parsed = _parse_xingshi_content_time(value)
    except ValueError:
        return False
    return parsed.tzinfo is not None and parsed.utcoffset() is not None


def _parse_xingshi_content_time(value: str) -> datetime:
    parsed = datetime.fromisoformat(
        value[:-1] + "+00:00" if value[-1:] in {"Z", "z"} else value
    )
    # The native CAS token is the timestamp truncated to milliseconds.
    return parsed.replace(microsecond=parsed.microsecond // 1_000 * 1_000)


def _normalize_xingshi_modified_at(value: object) -> str:
    if not _is_xingshi_modified_at(value):
        raise HubRuntimeError(
            HUB_CAPABILITY_ARGUMENTS_INVALID,
            "Xingshi modified_at must be an RFC3339 datetime with timezone.",
        )
    assert isinstance(value, str)
    return value


def _xingshi_source_refs_schema(*, allow_empty: bool = False) -> dict[str, object]:
    # Match the runtime's canonical-memory-ID-or-alias contract, not arbitrary text.
    return {
        "type": "array",
        "minItems": 0 if allow_empty else 1,
        "maxItems": 128,
        "uniqueItems": True,
        "items": {
            "anyOf": [
                {"type": "string", "pattern": _XINGSHI_SOURCE_ALIAS_PATTERN},
                {"type": "string", "pattern": _XINGSHI_CANONICAL_SOURCE_PATTERN},
            ],
        },
    }


def _xingshi_business_mutation_input_schema() -> dict[str, object]:
    branches: list[dict[str, object]] = []
    for dataset, actions in XINGSHI_BUSINESS_MUTATION_ACTIONS.items():
        for action in actions:
            branches.append(_xingshi_business_mutation_branch(dataset, action))
    return {"type": "object", "oneOf": branches}


def _xingshi_business_mutation_branch(
    dataset: str,
    action: str,
) -> dict[str, object]:
    properties: dict[str, object] = {
        "dataset": {"const": dataset},
        "action": {"const": action},
        "reason": {"type": "string", "minLength": 1, "maxLength": 512},
        "source_refs": _xingshi_source_refs_schema(
            allow_empty=dataset in {"weekly_journals", "monthly_journals", "yearly_journals"}
        ),
    }
    required = ["dataset", "action", "reason", "source_refs"]
    if action != "create":
        target_field = "person_id" if dataset == "relationship_records" else "record_id"
        properties[target_field] = {
            "type": "string",
            "minLength": 1,
            "maxLength": 160,
            "pattern": _XINGSHI_MUTATION_IDENTIFIER_PATTERN,
        }
        properties["expected_modified_at"] = _xingshi_modified_at_schema()
        required.extend((target_field, "expected_modified_at"))
    payload = _xingshi_business_mutation_payload_schema(dataset, action)
    if payload is not None:
        properties["payload"] = payload
        required.append("payload")
    return {
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": False,
    }


def _xingshi_business_mutation_payload_schema(
    dataset: str,
    action: str,
) -> dict[str, object] | None:
    if action in {"delete", "retire"}:
        return None
    if dataset == "event_records":
        return _xingshi_object_schema(
            {
                "summary": _xingshi_text_schema(8_192),
                "notes": _xingshi_text_schema(65_536),
                "score": {"type": "integer", "minimum": 1, "maximum": 100},
                "occurred_week": _xingshi_week_schema(),
            },
            required=("summary", "occurred_week"),
            clearable=("notes", "score") if action == "update" else (),
        )
    if dataset == "cognition_records":
        return _xingshi_object_schema(
            {
                "content": _xingshi_text_schema(65_536),
                "classification_basis": _xingshi_text_schema(8_192),
                "notes": _xingshi_text_schema(65_536),
                "score": {"type": "integer", "minimum": 1, "maximum": 100},
                "tags": _xingshi_tags_schema(),
                "short_summary": _xingshi_text_schema(8_192),
                "domain": _xingshi_text_schema(512),
                "action_hint": _xingshi_text_schema(8_192),
            },
            required=("content",),
            clearable=(
                "notes", "score", "tags", "classification_basis",
                "short_summary", "domain", "action_hint",
            ) if action == "update" else (),
        )
    if dataset == "temporary_knowledge":
        return _xingshi_object_schema(
            {
                "content": _xingshi_text_schema(65_536),
                "classification_basis": _xingshi_text_schema(8_192),
                "notes": _xingshi_text_schema(65_536),
                "tags": _xingshi_tags_schema(),
            },
            required=("content",),
            clearable=("classification_basis", "notes", "tags") if action == "update" else (),
        )
    if dataset == "relationship_records":
        attribute_key = {
            **_xingshi_text_schema(160),
            "not": {"enum": sorted(MACHINE_IDENTITY_ATTRIBUTE_KEYS)},
        }
        return {
            "type": "object",
            "minProperties": 1,
            "properties": {
                "objective_identity_attributes": {
                    "type": "object",
                    "description": (
                        "有来源支持且相对稳定、用于辨认的人物客观属性，如真实姓名、性别、籍贯、通用外号或字号。"
                        "标签可自定义，不要求real_name，不凭nickname等词名判归属。"
                        "仅平台昵称、头像归channel_identities，PID、账号、域和endpoint不填本字段。"
                        "爱好、身体情况、经历等非识别资料及阶段性角色，按用途优先用temporary_notes（临时）、"
                        "knowledge_and_experiences（经历）或long_term_summary（长期概括）；"
                        "有确切组织关系的协会会员等优先用social_organizations的成员操作。"
                    ),
                    "maxProperties": 128,
                    "propertyNames": attribute_key,
                    "additionalProperties": _xingshi_text_schema(2_048),
                },
                "channel_identities": {
                    "type": "array",
                    "description": "渠道身份的增删及平台参考资料。QQ 可离线使用 external_channel/qq/人物QQ号，不要求先接机器人；QQ号按正整数十进制文本归一化。其他自定义渠道使用来源证实的精确域、端点和人物账号，不要求端点在线，不猜格式，不退存客观属性；nicknames与attributes只作参考。不同人物的精确/静态QQ绑定冲突时拒绝写入，不自动合并。",
                    "minItems": 0 if action == "create" else 1,
                    "maxItems": 128,
                    "items": {
                        "type": "object",
                        "properties": {
                            "action": {"type": "string", "enum": ["upsert", "remove"]},
                            "ingress_domain": _xingshi_text_schema(128),
                            "stable_endpoint": {**_xingshi_text_schema(512), "description": "QQ 的静态平台端点填 qq，不填机器人QQ号；既有 qq:<机器人QQ号> 绑定继续兼容。其他渠道使用来源明确的精确端点，不要求端点在线。"},
                            "channel_account_id": {**_xingshi_text_schema(2_048), "description": "人物的渠道账号。静态QQ使用正整数十进制文本，外围空白和前导零由宿主归一化；不是PID、昵称或机器人账号。"},
                            "nicknames": {
                                **_xingshi_text_list_schema(128, 2_048),
                                "description": "仅该平台使用的参考昵称；不能由昵称推断人物真实姓名、绑定账号或授予权限。",
                            },
                            "attributes": {
                                "type": "object",
                                "description": "可自定义的多值平台参考属性，例如头像、群名片；不是认证账号或机器身份字段。",
                                "maxProperties": 64,
                                "propertyNames": _xingshi_text_schema(160),
                                "additionalProperties": {**_xingshi_text_list_schema(128, 8_192), "minItems": 1},
                            },
                        },
                        "required": [
                            "action",
                            "ingress_domain",
                            "stable_endpoint",
                            "channel_account_id",
                        ],
                        "additionalProperties": False,
                    },
                },
                "objective_relationships": _xingshi_text_list_schema(256, 8_192),
                "subjective_relationships": _xingshi_text_list_schema(256, 8_192),
                "person_relationships": {
                    "type": "array",
                    "maxItems": 1024,
                    "description": (
                        "替换此人的完整出向关系列表。先读当前记录和目标真实 person_id，保留未修改的边；省略则保留旧边，[] 清空。关系有方向，不授予权限。"
                    ),
                    "items": _xingshi_object_schema(
                        {
                            "target_person_id": _xingshi_identifier_schema(),
                            "relation_labels": {
                                **_xingshi_text_list_schema(32, 2_048),
                                "minItems": 1,
                                "uniqueItems": True,
                            },
                            "source_refs": _xingshi_source_refs_schema(),
                        },
                        required=("target_person_id", "relation_labels", "source_refs"),
                    ),
                },
                "subjective_affinity": {
                    "type": "integer",
                    "minimum": -100,
                    "maximum": 200,
                },
                "knowledge_and_experiences": _xingshi_text_list_schema(256, 8_192),
                "long_term_summary": _xingshi_text_schema(1_024),
                "temporary_notes": _xingshi_text_schema(65_536),
                "clear_temporary_notes": {"const": True},
                "occurred_week": _xingshi_week_schema(),
                **(
                    {
                        "remove_objective_identity_attribute_keys": {
                            "type": "array",
                            "description": "只删除列出的客观属性标签，精确匹配；不要同时在 objective_identity_attributes 中设置同一个键。省略的键保持不变。",
                            "minItems": 1,
                            "maxItems": 128,
                            "uniqueItems": True,
                            "items": {**attribute_key, "pattern": r"^[^\x00]*[^\s\x00][^\x00]*$"},
                        }
                    }
                    if action == "update"
                    else {}
                ),
            },
            **(
                {
                    "required": [
                        "objective_identity_attributes",
                        "channel_identities",
                        "objective_relationships",
                        "subjective_relationships",
                        "subjective_affinity",
                        "knowledge_and_experiences",
                        "long_term_summary",
                        "occurred_week",
                    ]
                }
                if action == "create"
                else {"minProperties": 1}
            ),
            "not": {"required": ["temporary_notes", "clear_temporary_notes"]},
            "additionalProperties": False,
        }
    if dataset == "social_organizations":
        if action in {
            "membership_attach",
            "membership_update",
            "membership_detach",
        }:
            fields: dict[str, object] = {
                "person_record_id": _xingshi_identifier_schema(),
            }
            if action != "membership_detach":
                fields.update(
                    {
                        "relation_label": _xingshi_text_schema(2_048),
                        "notes": _xingshi_text_schema(65_536),
                    }
                )
            membership_required = ["person_record_id"]
            if action == "membership_attach":
                membership_required.append("relation_label")
            schema = _xingshi_object_schema(
                fields,
                required=tuple(membership_required),
                clearable=("notes",) if action == "membership_update" else (),
            )
            if action == "membership_update":
                schema["anyOf"] = [
                    {"required": ["relation_label"]},
                    {"required": ["notes"]},
                    {"required": ["clear_fields"]},
                ]
            return schema
        return _xingshi_object_schema(
            {
                "organization_kind": _xingshi_text_schema(160),
                "title": _xingshi_text_schema(2_048),
                "perception": _xingshi_text_schema(65_536),
                "member_notes": _xingshi_text_schema(65_536),
                "acquaintance_notes": _xingshi_text_schema(65_536),
                "memo": _xingshi_text_schema(65_536),
                "tags": _xingshi_tags_schema(),
            },
            required=("organization_kind", "title"),
            clearable=("perception", "member_notes", "acquaintance_notes", "memo", "tags")
            if action == "update" else (),
        )
    if dataset in {"weekly_journals", "yearly_journals"}:
        return _xingshi_object_schema(
            {
                "title": _xingshi_text_schema(2_048),
                "content": _xingshi_text_schema(65_536),
                "period_start": _xingshi_date_schema(),
                "period_end": _xingshi_date_schema(),
            },
            required=("title", "content", "period_start", "period_end"),
        )
    if dataset == "monthly_journals":
        return _xingshi_object_schema(
            {
                "title": _xingshi_text_schema(2_048),
                "content": _xingshi_text_schema(65_536),
                "last_month_plan_review": _xingshi_text_schema(65_536),
                "new_month_plan": _xingshi_text_schema(65_536),
                "period_start": _xingshi_date_schema(),
                "period_end": _xingshi_date_schema(),
            },
            required=("title", "content", "period_start", "period_end"),
            clearable=("last_month_plan_review", "new_month_plan") if action == "update" else (),
        )
    raise AssertionError(f"unsupported Xingshi mutation dataset: {dataset}")


def _xingshi_object_schema(
    fields: dict[str, object],
    *,
    required: tuple[str, ...] = (),
    clearable: tuple[str, ...] = (),
) -> dict[str, object]:
    if clearable:
        fields = {
            **fields,
            "clear_fields": {
                "type": "array",
                "description": "显式清除列出的可选字段；同一个字段不能同时设置和清除。省略则保留。",
                "minItems": 1,
                "maxItems": len(clearable),
                "uniqueItems": True,
                "items": {"type": "string", "enum": list(clearable)},
            },
        }
    return {
        "type": "object",
        "properties": fields,
        "required": list(required),
        "additionalProperties": False,
    }


def _xingshi_text_schema(
    max_length: int,
    *,
    allow_empty: bool = False,
) -> dict[str, object]:
    return {
        "type": "string",
        "minLength": 0 if allow_empty else 1,
        "maxLength": max_length,
    }


def _xingshi_identifier_schema() -> dict[str, object]:
    return {
        "type": "string",
        "minLength": 1,
        "maxLength": 160,
        "pattern": _XINGSHI_MUTATION_IDENTIFIER_PATTERN,
    }


def _xingshi_week_schema() -> dict[str, object]:
    return {
        "type": "string",
        "minLength": 8,
        "maxLength": 8,
        "pattern": _XINGSHI_MUTATION_WEEK_PATTERN,
    }


def _xingshi_date_schema() -> dict[str, object]:
    return {
        "type": "string",
        "minLength": 10,
        "maxLength": 10,
        "pattern": _XINGSHI_MUTATION_DATE_PATTERN,
    }


def _xingshi_tags_schema() -> dict[str, object]:
    return {**_xingshi_text_list_schema(32, 256), "minItems": 1}


def _xingshi_text_list_schema(
    max_items: int,
    item_max_length: int,
) -> dict[str, object]:
    return {
        "type": "array",
        "maxItems": max_items,
        "uniqueItems": True,
        "items": _xingshi_text_schema(item_max_length),
    }


def _xingshi_business_mutation_output_schema() -> dict[str, object]:
    return {
        "type": "object",
        "properties": {
            "dataset": {
                "type": "string",
                "enum": list(XINGSHI_BUSINESS_MUTATION_DATASETS),
            },
            "action": {
                "type": "string",
                "enum": sorted(
                    {
                        action
                        for actions in XINGSHI_BUSINESS_MUTATION_ACTIONS.values()
                        for action in actions
                    }
                ),
            },
            "disposition": {
                "type": "string",
                "enum": [
                    "created",
                    "updated",
                    "unchanged",
                    "deleted",
                    "retired",
                    "membership_attached",
                    "membership_updated",
                    "membership_detached",
                ],
            },
            "record_id": _xingshi_identifier_schema(),
            "person_id": {
                "anyOf": [_xingshi_identifier_schema(), {"type": "null"}],
            },
            "modified_at": {
                "anyOf": [_xingshi_modified_at_schema(), {"type": "null"}],
            },
            "mutation_id": _xingshi_identifier_schema(),
        },
        "required": [
            "dataset",
            "action",
            "disposition",
            "record_id",
            "person_id",
            "modified_at",
            "mutation_id",
        ],
        "additionalProperties": False,
    }


def _formal_memory_source_path_schema() -> dict[str, object]:
    return {
        "type": "object",
        "description": "仅正式记忆。省略跨本工作区所有已有渠道；指定时依次精确匹配领域、端点和会话。",
        "properties": {
            "ingress_domain": {"type": "string", "enum": [value.value for value in IngressDomain]},
            "stable_endpoint": {"type": "string", "minLength": 1, "maxLength": 512},
            "activity_scope": {"type": "string", "minLength": 1, "maxLength": 512},
        },
        "required": ["ingress_domain"],
        "dependentRequired": {"activity_scope": ["stable_endpoint"]},
        "additionalProperties": False,
    }


def _query_output_schema(
    datasets: list[str],
    *,
    include_search_guidance: bool = False,
) -> dict[str, object]:
    properties: dict[str, object] = {
        "dataset": {"type": "string", "enum": datasets},
        "records": {
            "type": "array",
            "maxItems": 50,
            "items": {"type": "object"},
        },
        "limit": {"type": "integer", "minimum": 1, "maximum": 50},
        "offset": {"type": "integer", "minimum": 0, "maximum": 10000},
        "next_offset": {
            "anyOf": [
                {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10000,
                },
                {"type": "null"},
            ]
        },
        "output_bytes": {
            "type": "integer",
            "minimum": 2,
            "maximum": 40960,
        },
        "truncated": {"type": "boolean"},
    }
    required = [
        "dataset",
        "records",
        "limit",
        "offset",
        "next_offset",
        "output_bytes",
        "truncated",
    ]
    if include_search_guidance:
        properties.update({
            "next_cursor": {"anyOf": [{"type": "string", "minLength": 1, "maxLength": 32768}, {"type": "null"}]},
            "snapshot_high_watermark": {"type": "integer", "minimum": 0, "maximum": MAX_U64},
            "restore_error_count": {"type": "integer", "minimum": 0, "maximum": MAX_U64},
        })
        properties["search_guidance"] = {
            "type": "string",
            "minLength": 1,
            "maxLength": 512,
        }
        required.append("search_guidance")
    return {
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": False,
    }


def _chunk_output_schema(
    identifier_field: str,
    *,
    include_dataset: bool = False,
    include_revision: bool = True,
    include_modified_at: bool = False,
) -> dict[str, object]:
    properties: dict[str, object] = {
        identifier_field: {
            "type": "string",
            "minLength": 1,
            "maxLength": 256,
        },
    }
    if include_revision:
        properties["revision"] = {"type": "integer", "minimum": 1}
    if include_modified_at:
        properties["modified_at"] = _xingshi_modified_at_schema()
    properties.update(
        {
            "byte_offset": {
                "type": "integer",
                "minimum": 0,
                "maximum": MAX_XINGSHI_LEDGER_RECORD_BYTES,
            },
            "chunk_text": {"type": "string"},
            "chunk_bytes": {
                "type": "integer",
                "minimum": 1,
                "maximum": 32768,
            },
            "total_bytes": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_XINGSHI_LEDGER_RECORD_BYTES,
            },
            "next_offset": {
                "anyOf": [
                    {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_XINGSHI_LEDGER_RECORD_BYTES,
                    },
                    {"type": "null"},
                ]
            },
        }
    )
    if include_dataset:
        properties["dataset"] = {
            "type": "string",
            "enum": list(XINGSHI_BUSINESS_GET_DATASETS),
        }
    return {
        "type": "object",
        "properties": properties,
        "required": list(properties),
        "additionalProperties": False,
    }


def _guarded_chunk_output_schema(identifier_field: str, **kwargs: Any) -> dict[str, object]:
    overflow = {
        "type": "object", "additionalProperties": False,
        "properties": {
            "status": {"type": "string", "enum": ["too_long", "context_budget_exceeded"]},
            "total_bytes": {"anyOf": [{"type": "integer", "minimum": 1}, {"type": "null"}]},
            "threshold_bytes": {"type": "integer", "minimum": 0},
            "budget_version": {"anyOf": [{"type": "string", "pattern": "^[0-9a-f]{64}$"}, {"type": "null"}]},
            "read_request": {"type": "object"},
            "requires_explicit_paging": {"const": True},
            "requires_ledger_checkpoint": {"type": "boolean"},
        },
        "required": ["status", "total_bytes", "threshold_bytes", "budget_version", "read_request", "requires_explicit_paging", "requires_ledger_checkpoint"],
    }
    chunk = _chunk_output_schema(identifier_field, **kwargs)
    return {"type": "object", "properties": {**chunk["properties"], **overflow["properties"]}, "oneOf": [chunk, overflow], "additionalProperties": False}


def _audit_output_schema() -> dict[str, object]:
    query_schema = _query_output_schema(
        ["cognition_revision_ledger"],
        include_search_guidance=False,
    )
    chunk_properties = dict(_chunk_output_schema("revision_id")["properties"])
    chunk_properties.pop("revision")
    chunk_properties["dataset"] = {
        "type": "string",
        "enum": ["cognition_revision_ledger"],
    }
    return {
        "type": "object",
        "properties": {
            **query_schema["properties"],
            **chunk_properties,
        },
        "anyOf": [
            {"required": query_schema["required"]},
            {"required": list(chunk_properties)},
        ],
        "additionalProperties": False,
    }


def _formal_run_output_schema() -> dict[str, object]:
    identifier = {
        "type": "string",
        "minLength": 1,
        "maxLength": 256,
    }
    run_schema = {
        "type": "object",
        "properties": {
            "task_group_id": identifier,
            "run_id": identifier,
            "job_id": identifier,
            "duplicate": {"type": "boolean"},
        },
        "required": [
            "task_group_id",
            "run_id",
            "job_id",
            "duplicate",
        ],
        "additionalProperties": False,
    }
    return {"type": "object", "oneOf": [run_schema, _formal_status_output_schema()]}


def _formal_status_output_schema() -> dict[str, object]:
    return {
        "type": "object",
        "properties": {
            "action": {"const": "status"},
            "observed_at": {"type": "string", "minLength": 1, "maxLength": 64},
            "timezone_name": {"type": "string", "minLength": 1, "maxLength": 128},
            "tasks": {"type": "array", "maxItems": 7, "items": {"type": "object"}},
            "run": {"type": ["object", "null"]},
            "rules": {"type": "array", "maxItems": 8, "items": {"type": "string"}},
        },
        "required": ["action", "observed_at", "timezone_name", "tasks", "run", "rules"],
        "additionalProperties": False,
    }


def _xingshi_row_restore_input_schema() -> dict[str, object]:
    backup_id = {
        "type": "string",
        "minLength": 1,
        "maxLength": MAX_XINGSHI_ROW_RESTORE_IDENTIFIER_BYTES,
        "pattern": r"^[A-Za-z0-9._-]+$",
    }
    return {
        "type": "object",
        "properties": {
            "backup_id": backup_id,
            "table_name": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_XINGSHI_ROW_RESTORE_IDENTIFIER_BYTES,
                "pattern": r"^[A-Za-z0-9._-]+$",
            },
            # Table primary-key names are owner-defined, so their object
            # members stay dynamic; the host validates the exact key set.
            "target_key": {"type": "object"},
        },
        "required": [
            "backup_id",
            "table_name",
            "target_key",
        ],
        "additionalProperties": False,
    }


def _xingshi_row_restore_output_schema() -> dict[str, object]:
    nullable_source_key = {
        "anyOf": [
            {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_XINGSHI_ROW_RESTORE_LOGICAL_KEY_BYTES,
            },
            {"type": "null"},
        ]
    }
    nullable_error = {
        "anyOf": [
            {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_XINGSHI_ROW_RESTORE_ERROR_CODE_BYTES,
            },
            {"type": "null"},
        ]
    }
    return {
        "type": "object",
        "properties": {
            "disposition": {
                "type": "string",
                "enum": [
                    "restored",
                    "existing",
                    "row_error",
                    "rebuild_required",
                ],
            },
            "backup_id": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_XINGSHI_ROW_RESTORE_IDENTIFIER_BYTES,
            },
            "table_name": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_XINGSHI_ROW_RESTORE_IDENTIFIER_BYTES,
                "pattern": r"^[A-Za-z0-9._-]+$",
            },
            "target_key": {"type": "object"},
            "source_row_key": nullable_source_key,
            "error_code": nullable_error,
        },
        "required": [
            "disposition",
            "backup_id",
            "table_name",
            "target_key",
            "source_row_key",
            "error_code",
        ],
        "additionalProperties": False,
    }


def _xingshi_basic_store_probe_output_schema() -> dict[str, object]:
    nullable_code = {
        "anyOf": [
            {"type": "string", "minLength": 1, "maxLength": 256},
            {"type": "null"},
        ]
    }
    return {
        "type": "object",
        "properties": {
            "unit_id": {"const": "xingshi_basic_store"},
            "state": {
                "type": "string",
                "enum": ["healthy", "needs_attention", "quarantined"],
            },
            "diagnostic_code": nullable_code,
            "quarantine_reason": nullable_code,
            "storage_failure_confirmed": {"type": "boolean"},
            "connection_replacement_available": {"type": "boolean"},
            "observed_at_unix_ms": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_U64,
            },
        },
        "required": [
            "unit_id",
            "state",
            "diagnostic_code",
            "quarantine_reason",
            "storage_failure_confirmed",
            "connection_replacement_available",
            "observed_at_unix_ms",
        ],
        "additionalProperties": False,
    }


def _xingshi_basic_store_recover_output_schema() -> dict[str, object]:
    return {
        "type": "object",
        "properties": {
            "accepted": {"const": True},
            "task_id": {
                "type": "string",
                "minLength": 1,
                "maxLength": 320,
            },
            "action_ref": {"const": XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION},
            "effect_confirmed": {"const": True},
        },
        "required": [
            "accepted",
            "task_id",
            "action_ref",
            "effect_confirmed",
        ],
        "additionalProperties": False,
    }


def _normalize_gateway_payload(
    operation: str,
    arguments: dict[str, Any],
) -> dict[str, object]:
    if operation == SEARCH_OPERATION:
        payload = dict(arguments)
        payload.setdefault("query", None)
        payload.setdefault("package_id", None)
        payload.setdefault("limit", 20)
        payload.setdefault("cursor", None)
        return payload
    if operation == XINGSHI_BUSINESS_QUERY_OPERATION:
        payload = {
            "dataset": arguments["dataset"],
            "query_text": arguments.get("query_text") or None,
            "limit": arguments.get("limit", 20),
            "offset": arguments.get("offset", 0),
            "max_output_bytes": arguments.get("max_output_bytes", 24576),
        }
        if arguments.get("cursor") is not None:
            payload["cursor"] = arguments["cursor"]
        if payload["dataset"] in _FORMAL_RECALL_DATASETS:
            if payload["offset"] != 0:
                raise HubRuntimeError(HUB_CAPABILITY_ARGUMENTS_INVALID, "Formal recall uses next_cursor with offset=0; omit cursor to refresh.")
            if "source_path" in arguments:
                source_path = arguments["source_path"]
                if (not Draft202012Validator(_formal_memory_source_path_schema()).is_valid(source_path)
                    or any(value != value.strip() or any(ord(char) < 32 or 127 <= ord(char) <= 159 for char in value)
                           for value in source_path.values())):
                    raise HubRuntimeError(HUB_CAPABILITY_ARGUMENTS_INVALID, "Formal memory recall requires an exact source path; an activity scope requires an endpoint.")
                payload["source_path"] = dict(source_path)
        elif payload.get("cursor") is not None:
            raise HubRuntimeError(HUB_CAPABILITY_ARGUMENTS_INVALID, "Recall cursor is only valid for formal memory datasets.")
        elif "source_path" in arguments:
            raise HubRuntimeError(HUB_CAPABILITY_ARGUMENTS_INVALID, "Source path is only valid for formal memory datasets.")
        return payload
    if operation == XINGSHI_BUSINESS_GET_OPERATION:
        byte_offset, max_output_bytes = _normalize_xingshi_chunk_bounds(arguments)
        return {
            "dataset": "formal_memory" if arguments["dataset"] == "formal_memory_dialogue" else arguments["dataset"],
            "record_id": arguments["record_id"],
            "modified_at": _normalize_xingshi_modified_at(arguments.get("modified_at")),
            "byte_offset": byte_offset,
            "max_output_bytes": max_output_bytes,
        }
    if operation == XINGSHI_BUSINESS_MUTATE_OPERATION:
        return _normalize_xingshi_business_mutation(arguments)
    if operation == COGNITION_GET_OPERATION:
        byte_offset, max_output_bytes = _normalize_xingshi_chunk_bounds(arguments)
        return {
            "cognition_id": arguments["cognition_id"],
            "modified_at": _normalize_xingshi_modified_at(arguments.get("modified_at")),
            "byte_offset": byte_offset,
            "max_output_bytes": max_output_bytes,
        }
    if operation == XINGSHI_COGNITION_AUDIT_OPERATION:
        action = arguments.get("action")
        if action not in {"query", "read"}:
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "A cognition audit requires action=query or action=read.",
            )
        target_fields = (
            "cognition_id",
            "revision_id",
            "origin_run_id",
            "commit_id",
        )
        targets: dict[str, object] = {}
        for field in target_fields:
            value = arguments.get(field)
            targets[field] = (
                value.strip() if isinstance(value, str) and value.strip() else None
            )
        audit_reason = arguments.get("audit_reason")
        if not isinstance(audit_reason, str) or not audit_reason.strip():
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "A cognition audit requires a concrete reason.",
            )
        if action == "read":
            revision_id = targets["revision_id"]
            if not isinstance(revision_id, str):
                raise HubRuntimeError(
                    HUB_CAPABILITY_ARGUMENTS_INVALID,
                    "An exact cognition audit requires revision_id.",
                )
            if any(
                targets[field] is not None
                for field in (
                    "cognition_id",
                    "origin_run_id",
                    "commit_id",
                )
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_ARGUMENTS_INVALID,
                    "An exact cognition audit accepts only revision_id.",
                )
            byte_offset = arguments.get("byte_offset", 0)
            max_output_bytes = arguments.get(
                "max_output_bytes",
                16384,
            )
            if (
                not isinstance(byte_offset, int)
                or isinstance(byte_offset, bool)
                or not 0 <= byte_offset <= MAX_XINGSHI_LEDGER_RECORD_BYTES
                or not isinstance(max_output_bytes, int)
                or isinstance(max_output_bytes, bool)
                or not 1_024 <= max_output_bytes <= 32_768
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_ARGUMENTS_INVALID,
                    "Exact cognition audit chunk bounds are invalid.",
                )
            return {
                "action": "read",
                "revision_id": revision_id,
                "audit_reason": audit_reason.strip(),
                "byte_offset": byte_offset,
                "max_output_bytes": max_output_bytes,
            }
        if not any(targets.values()):
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "A cognition audit requires a concrete target.",
            )
        if "byte_offset" in arguments:
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "byte_offset is only valid for action=read.",
            )
        return {
            "action": "query",
            **targets,
            "audit_reason": audit_reason.strip(),
            "limit": arguments.get("limit", 20),
            "offset": arguments.get("offset", 0),
            "max_output_bytes": arguments.get("max_output_bytes", 24576),
        }
    if operation == XINGSHI_FORMAL_RUN_ONCE_OPERATION:
        action = arguments.get("action", "run")
        if action == "status":
            run_id = arguments.get("run_id")
            if set(arguments) - {"action", "run_id"} or (
                run_id is not None
                and (not isinstance(run_id, str) or not 1 <= len(run_id) <= 256)
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_ARGUMENTS_INVALID,
                    "Status accepts only an optional exact run_id.",
                )
            return {
                "action": "status",
                **({"run_id": run_id} if run_id is not None else {}),
            }
        if action != "run" or set(arguments) - {
            "action",
            "task_kind",
            "period_key",
            "source_selection",
        }:
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID, "Formal run arguments are invalid."
            )
        task_kind = arguments.get("task_kind")
        period_key = arguments.get("period_key")
        if (
            not isinstance(task_kind, str)
            or not isinstance(period_key, str)
            or not _valid_formal_period_key(task_kind, period_key)
        ):
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "Formal task_kind and period_key are not a valid pair.",
            )
        payload = {
            "task_kind": task_kind,
            "period_key": period_key,
        }
        if "source_selection" in arguments:
            selection = arguments["source_selection"]
            if (
                task_kind == "monthly_backup"
                or not isinstance(selection, dict)
                or set(selection) - {"start_at", "end_before", "source_ids"}
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_ARGUMENTS_INVALID,
                    "Manual source selection is invalid.",
                )
            for field in ("start_at", "end_before"):
                value = selection.get(field)
                if value is not None and (
                    not isinstance(value, str) or not 10 <= len(value) <= 64
                ):
                    raise HubRuntimeError(
                        HUB_CAPABILITY_ARGUMENTS_INVALID,
                        "Source dates must be ISO timestamps.",
                    )
            source_ids = selection.get("source_ids", [])
            if (
                not isinstance(source_ids, list)
                or len(source_ids) > 10000
                or any(
                    not isinstance(value, str) or not 1 <= len(value) <= 160
                    for value in source_ids
                )
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_ARGUMENTS_INVALID,
                    "Source IDs must be exact query results.",
                )
            payload["source_selection"] = dict(selection)
        return payload
    if operation == XINGSHI_FORMAL_RESTORE_ROW_OPERATION:
        _validate_xingshi_row_restore_request(arguments)
        return dict(arguments)
    if operation == XINGSHI_FORMAL_BASIC_STORE_PROBE_OPERATION:
        if arguments:
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "Basic-store probe accepts no arguments.",
            )
        return {}
    if operation == XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION:
        if (
            set(arguments) != {"effect_confirmed"}
            or arguments.get("effect_confirmed") is not True
        ):
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "Basic-store recovery requires effect_confirmed=true only.",
            )
        return {"effect_confirmed": True}
    return dict(arguments)


def _normalize_xingshi_business_mutation(
    arguments: dict[str, Any],
) -> dict[str, object]:
    dataset = arguments.get("dataset")
    action = arguments.get("action")
    if (
        not isinstance(dataset, str)
        or not isinstance(action, str)
        or action not in XINGSHI_BUSINESS_MUTATION_ACTIONS.get(dataset, ())
    ):
        raise HubRuntimeError(
            HUB_CAPABILITY_ARGUMENTS_INVALID,
            "Xingshi business mutation requires one allowlisted dataset and action.",
        )
    branch = _xingshi_business_mutation_branch(dataset, action)
    if next(Draft202012Validator(branch).iter_errors(arguments), None) is not None:
        raise HubRuntimeError(
            HUB_CAPABILITY_ARGUMENTS_INVALID,
            "Xingshi business mutation must match its exact typed dataset/action request.",
        )
    source_groups = [arguments["source_refs"]]
    mutation_patch = arguments.get("payload", {})
    if set(mutation_patch.get("clear_fields", ())).intersection(mutation_patch):
        raise HubRuntimeError(
            HUB_CAPABILITY_ARGUMENTS_INVALID,
            "Xingshi mutation cannot set and clear the same field.",
        )
    if dataset == "relationship_records":
        if set(mutation_patch.get("remove_objective_identity_attribute_keys", ())).intersection(
            mutation_patch.get("objective_identity_attributes", {})
        ):
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "Xingshi relationship patch cannot set and remove the same objective attribute.",
            )
        source_groups.extend(
            edge["source_refs"]
            for edge in mutation_patch.get("person_relationships", [])
        )
    if any(not _is_xingshi_source_ref(ref) for refs in source_groups for ref in refs):
        raise HubRuntimeError(
            HUB_CAPABILITY_ARGUMENTS_INVALID,
            "Xingshi source references must be valid canonical memory IDs or aliases.",
        )
    reason = arguments["reason"]
    assert isinstance(reason, str)
    reason = reason.strip()
    if not reason:
        raise HubRuntimeError(
            HUB_CAPABILITY_ARGUMENTS_INVALID,
            "Xingshi business mutation requires a concrete reason.",
        )
    normalized: dict[str, object] = {**arguments, "reason": reason}
    if action != "create":
        normalized["expected_modified_at"] = _normalize_xingshi_modified_at(
            arguments["expected_modified_at"]
        )
    return normalized


def _is_xingshi_source_ref(value: str) -> bool:
    # The runtime also falls back to aliases, including canonical-looking negative IDs.
    if re.fullmatch(_XINGSHI_SOURCE_ALIAS_PATTERN, value):
        return True
    if not re.fullmatch(_XINGSHI_CANONICAL_SOURCE_PATTERN, value):
        return False
    if value[24:] == "0000000000":
        return False
    try:
        # Chrono supports proleptic year zero and leap seconds.
        date(int(value[:4]) or 400, int(value[4:6]), int(value[6:8]))
        return (
            int(value[9:11]) <= 23
            and int(value[11:13]) <= 59
            and int(value[13:15]) <= 60
            and int(value[19:21]) <= 23
            and int(value[21:23]) <= 59
        )
    except ValueError:
        return False


def _normalize_xingshi_chunk_bounds(
    arguments: dict[str, Any],
) -> tuple[int, int]:
    byte_offset = arguments.get("byte_offset", 0)
    max_output_bytes = arguments.get("max_output_bytes", 16_384)
    if (
        not isinstance(byte_offset, int)
        or isinstance(byte_offset, bool)
        or not 0 <= byte_offset <= MAX_XINGSHI_LEDGER_RECORD_BYTES
        or not isinstance(max_output_bytes, int)
        or isinstance(max_output_bytes, bool)
        or not 1_024 <= max_output_bytes <= 32_768
    ):
        raise HubRuntimeError(
            HUB_CAPABILITY_ARGUMENTS_INVALID,
            "Xingshi chunk bounds are invalid.",
        )
    return byte_offset, max_output_bytes


def _valid_formal_period_key(
    task_kind: str,
    period_key: str,
) -> bool:
    if task_kind in {
        "daily_event",
        "daily_cognition_and_temporary_knowledge",
        "daily_relationship_and_organization",
    }:
        try:
            parsed = date.fromisoformat(period_key)
        except ValueError:
            return False
        return parsed.isoformat() == period_key and parsed.year != 0
    if task_kind == "weekly_journal":
        match = re.fullmatch(
            r"([0-9]{4})-W([0-9]{2})",
            period_key,
        )
        if match is None:
            return False
        year = int(match.group(1))
        week = int(match.group(2))
        if not 1 <= year <= 9999:
            return False
        try:
            date.fromisocalendar(year, week, 1)
        except ValueError:
            return False
        return True
    if task_kind in {"monthly_journal", "monthly_backup"}:
        match = re.fullmatch(
            r"([0-9]{4})-(0[1-9]|1[0-2])",
            period_key,
        )
        return match is not None and int(match.group(1)) != 0
    if task_kind == "yearly_journal":
        return (
            re.fullmatch(r"[0-9]{4}", period_key) is not None and period_key != "0000"
        )
    return False


def _derive_agent_task_name(goal: str) -> str:
    """Produce the legacy-compatible local label when one was not supplied."""

    compact = "".join(
        character for character in goal.strip() if not character.isspace()
    )
    compact = "".join(
        character
        for character in compact
        if not (ord(character) < 32 or 127 <= ord(character) <= 159)
    )
    return compact[:10] or "智能体任务"


def _workbench_submission_is_retryable(result: dict[str, object]) -> bool:
    output = result.get("output")
    return isinstance(output, dict) and output.get("retryable") is True


def _invalid_gateway_response(message: str) -> HubRuntimeError:
    return _dependency_error("yichen.tool_gateway_response_invalid", message)


def _is_catalog_binding(value: object) -> bool:
    return (
        isinstance(value, dict)
        and set(value) == {"generation", "catalog_hash"}
        and isinstance(value["generation"], int)
        and not isinstance(value["generation"], bool)
        and value["generation"] >= 0
        and _is_sha256(value["catalog_hash"])
    )


def _is_disclosure_binding(value: object) -> bool:
    if not isinstance(value, dict) or set(value) != {
        "disclosure_id",
        "tool_id",
        "definition_hash",
        "catalog",
        "issued_at_unix_ms",
        "expires_at_unix_ms",
    }:
        return False
    issued_at = value["issued_at_unix_ms"]
    expires_at = value["expires_at_unix_ms"]
    return (
        isinstance(value["disclosure_id"], str)
        and bool(value["disclosure_id"])
        and isinstance(value["tool_id"], str)
        and bool(value["tool_id"])
        and _is_sha256(value["definition_hash"])
        and _is_catalog_binding(value["catalog"])
        and isinstance(issued_at, int)
        and not isinstance(issued_at, bool)
        and issued_at >= 0
        and isinstance(expires_at, int)
        and not isinstance(expires_at, bool)
        and expires_at > issued_at
    )


def _validate_invoke_arguments(arguments: dict[str, Any]) -> None:
    call = arguments.get("call")
    valid = (
        set(arguments) == {"call"}
        and isinstance(call, dict)
        and set(call) == {"tool_id", "arguments"}
        and isinstance(call.get("tool_id"), str)
        and isinstance(call.get("arguments"), dict)
    )
    if not valid:
        raise HubRuntimeError(
            HUB_CAPABILITY_ARGUMENTS_INVALID,
            "YiChen invocation requires one tool ID and its business arguments.",
            details={
                "invocation_schema_hint": {
                    "path": "/call",
                }
            },
        )


def _frozen_invocation_target(
    arguments: dict[str, Any],
    context: ToolExecutionContext,
    *,
    trusted_shortcut: bool,
) -> CapabilityInvocationTarget | None:
    if trusted_shortcut:
        return None
    grants = getattr(context, "invocation_grants", None)
    grant = grants.get("yichen_invoke_tool") if grants is not None else None
    projection = grant.invocation_projection if grant is not None else None
    call = arguments["call"]
    assert isinstance(call, dict)
    tool_id = call["tool_id"]
    matches = (
        [target for target in projection.targets if target.tool_id == tool_id]
        if projection is not None
        else []
    )
    if len(matches) != 1:
        raise HubRuntimeError(
            "beichen.capability_disclosure_stale",
            "The YiChen invocation target is not bound to this provider invocation.",
        )
    target = matches[0]
    _validate_disclosed_tool_arguments(
        target.model_dump(mode="python"), call["arguments"]
    )
    return target


def _validate_current_invocation_target(
    frozen: CapabilityInvocationTarget | None,
    resolved: dict[str, object],
) -> None:
    if frozen is None:
        return
    catalog = resolved.get("catalog")
    disclosure = resolved.get("disclosure")
    definition = resolved.get("definition")
    if (
        not isinstance(catalog, dict)
        or not isinstance(disclosure, dict)
        or not isinstance(definition, dict)
        or catalog.get("generation") != frozen.catalog_generation
        or catalog.get("catalog_hash") != frozen.catalog_hash
        or disclosure.get("definition_hash") != frozen.definition_hash
        or definition.get("input_schema") != frozen.input_schema
    ):
        raise HubRuntimeError(
            "beichen.capability_disclosure_stale",
            "The YiChen tool definition changed after provider disclosure.",
        )


def _invocation_target_from_resolved(
    resolved: dict[str, object],
) -> CapabilityInvocationTarget:
    tool_id = resolved.get("tool_id")
    catalog = resolved.get("catalog")
    disclosure = resolved.get("disclosure")
    definition = resolved.get("definition")
    if (
        not isinstance(tool_id, str)
        or not isinstance(catalog, dict)
        or not isinstance(disclosure, dict)
        or not isinstance(definition, dict)
        or not isinstance(definition.get("input_schema"), dict)
    ):
        raise _invalid_gateway_response(
            "YiChen tool disclosure cannot be bound for invocation."
        )
    try:
        Draft202012Validator.check_schema(definition["input_schema"])
        return CapabilityInvocationTarget(
            tool_id=tool_id,
            definition_hash=disclosure["definition_hash"],
            catalog_generation=catalog["generation"],
            catalog_hash=catalog["catalog_hash"],
            input_schema=definition["input_schema"],
        )
    except HubRuntimeError:
        raise
    except Exception as exc:
        raise _invalid_gateway_response(
            "YiChen tool disclosure returned an invalid input schema."
        ) from exc


def _disclosed_schema_type_hint(schema: object, depth: int = 0) -> dict[str, object]:
    if not isinstance(schema, dict) or depth > 3:
        return {}
    hint: dict[str, object] = {}
    expected = schema.get("type")
    types = {"array", "boolean", "integer", "null", "number", "object", "string"}
    if isinstance(expected, str) and expected in types:
        hint["type"] = expected
    elif isinstance(expected, list) and all(
        isinstance(item, str) and item in types for item in expected
    ):
        hint["type"] = expected[:7]
    for key in ("minimum", "maximum", "minItems", "maxItems", "minLength", "maxLength"):
        value = schema.get(key)
        if isinstance(value, (int, float)) and not isinstance(value, bool):
            hint[key] = value
    if "items" in schema:
        hint["items"] = _disclosed_schema_type_hint(schema["items"], depth + 1)
    return hint


def _validate_disclosed_tool_arguments(
    definition: object,
    arguments: object,
) -> None:
    assert isinstance(definition, dict)
    schema = definition["input_schema"]
    error = next(Draft202012Validator(schema).iter_errors(arguments), None)
    if error is None:
        return
    schema_path = list(error.absolute_schema_path)
    declared_fields = {
        schema_path[index + 1]
        for index, part in enumerate(schema_path[:-1])
        if part == "properties"
    }
    # Dynamic object keys are caller data too; only disclose fixed schema fields.
    path = "/" + "/".join(
        (
            str(part).replace("~", "~0").replace("/", "~1")
            if isinstance(part, int) or part in declared_fields
            else "*"
        )
        for part in error.absolute_path
    )
    path = path[:256]
    message = f"YiChen tool arguments violate the disclosed schema at {path}."
    if error.validator == "type":
        expected = error.validator_value
        types = {"array", "boolean", "integer", "null", "number", "object", "string"}
        expected_types = [expected] if isinstance(expected, str) else expected
        if isinstance(expected_types, list) and all(
            isinstance(value, str) and value in types for value in expected_types
        ):
            message += f" Expected JSON type: {', '.join(expected_types)}."
    elif error.validator == "required":
        message += (
            " A required property is missing; check this object's disclosed schema."
        )
    # ValidationError.message can contain argument values; never echo it to the model.
    raise HubRuntimeError(
        HUB_CAPABILITY_ARGUMENTS_INVALID,
        message,
        details={
            "disclosed_schema_hint": {
                "path": path,
                "schema": _disclosed_schema_type_hint(error.schema),
                "partial": True,
            },
            "correction": (
                "Use the disclosed JSON types in arguments. Arrays contain their actual "
                "elements without an item wrapper; integers are JSON numbers, not quoted "
                "strings. This is a partial hint; the full described schema still applies."
            ),
        },
    )


def _validate_tool_search_host_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    allowed = {
        "catalog",
        "packages",
        "tools",
        "total",
        "truncated",
        "next_cursor",
    }
    if (
        not isinstance(response, dict)
        or not {"catalog", "packages", "tools"} <= set(response)
        or not set(response) <= allowed
        or not _is_catalog_binding(response.get("catalog"))
        or not isinstance(response.get("packages"), list)
        or not isinstance(response.get("tools"), list)
    ):
        raise _invalid_gateway_response(
            "YiChen tool search returned an invalid response."
        )
    package_fields = {"package_id", "version", "display_name", "summary", "tool_ids"}
    tool_fields = {
        "tool_id",
        "package_id",
        "version",
        "display_name",
        "summary",
        "execution_mode",
        "side_effect",
        "risk",
        "confirmation_policy",
    }
    packages = response["packages"]
    tools = response["tools"]
    assert isinstance(packages, list)
    assert isinstance(tools, list)
    if any(
        not isinstance(package, dict)
        or set(package) != package_fields
        or any(
            not isinstance(package[field], str)
            for field in package_fields - {"tool_ids"}
        )
        or not isinstance(package["tool_ids"], list)
        or any(not isinstance(tool_id, str) for tool_id in package["tool_ids"])
        for package in packages
    ) or any(
        not isinstance(tool, dict)
        or set(tool) != tool_fields
        or any(not isinstance(tool[field], str) for field in tool_fields)
        for tool in tools
    ):
        raise _invalid_gateway_response(
            "YiChen tool search returned invalid summaries."
        )
    total = response.get("total", len(tools))
    truncated = response.get("truncated", False)
    next_cursor = response.get("next_cursor")
    cursor = payload.get("cursor")
    cursor = cursor if isinstance(cursor, int) and not isinstance(cursor, bool) else 0
    if (
        not isinstance(total, int)
        or isinstance(total, bool)
        or total < len(tools)
        or not isinstance(truncated, bool)
        or (
            truncated
            and (
                not isinstance(next_cursor, int)
                or isinstance(next_cursor, bool)
                or next_cursor <= cursor
                or next_cursor >= total
            )
        )
        or (not truncated and next_cursor is not None)
    ):
        raise _invalid_gateway_response(
            "YiChen tool search returned invalid pagination."
        )
    return {
        "catalog": response["catalog"],
        "packages": packages,
        "tools": tools,
        "total": total,
        "truncated": truncated,
        "next_cursor": next_cursor,
    }


def _validate_tool_search_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    validated = _validate_tool_search_host_response(response, payload)
    return {key: value for key, value in validated.items() if key != "catalog"}


def _validate_tool_describe_host_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    if (
        not isinstance(response, dict)
        or set(response) != {"receipt", "definition"}
        or not _is_disclosure_binding(response.get("receipt"))
        or not isinstance(response.get("definition"), dict)
    ):
        raise _invalid_gateway_response(
            "YiChen tool disclosure returned an invalid response."
        )
    receipt = response["receipt"]
    definition = response["definition"]
    assert isinstance(receipt, dict)
    assert isinstance(definition, dict)
    if (
        receipt["catalog"] != payload.get("catalog")
        or receipt["tool_id"] != payload.get("tool_id")
        or definition.get("tool_id") != payload.get("tool_id")
        or not isinstance(definition.get("input_schema"), dict)
    ):
        raise _invalid_gateway_response("YiChen tool disclosure bindings do not match.")
    return response


def _validate_tool_describe_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    validated = _validate_tool_describe_host_response(response, payload)
    return {"definition": validated["definition"]}


def _resolve_current_tool_arguments(
    bridge: YichenHostBridge,
    context: ToolExecutionContext,
    arguments: dict[str, Any],
) -> dict[str, object]:
    _validate_invoke_arguments(arguments)
    call = arguments["call"]
    assert isinstance(call, dict)
    tool_id = str(call["tool_id"])
    search_payload: dict[str, object] = {
        "query": tool_id,
        "limit": 100,
        "cursor": None,
    }
    search = _validate_tool_search_host_response(
        _request_host_gateway(
            bridge,
            str(context.run_id),
            SEARCH_OPERATION,
            search_payload,
        ),
        search_payload,
    )
    tools = search["tools"]
    assert isinstance(tools, list)
    if (
        sum(
            1
            for tool in tools
            if isinstance(tool, dict) and tool.get("tool_id") == tool_id
        )
        != 1
    ):
        raise _dependency_error(
            "yichen.tool_gateway_registry_rejected",
            "The requested tool is not uniquely visible in the current YiChen registry.",
        )
    catalog = search["catalog"]
    assert isinstance(catalog, dict)
    describe_payload: dict[str, object] = {"catalog": catalog, "tool_id": tool_id}
    described = _validate_tool_describe_host_response(
        _request_host_gateway(
            bridge,
            str(context.run_id),
            DESCRIBE_OPERATION,
            describe_payload,
        ),
        describe_payload,
    )
    receipt = described["receipt"]
    definition = described["definition"]
    assert isinstance(receipt, dict)
    assert isinstance(definition, dict)
    return {
        "tool_id": tool_id,
        "catalog": catalog,
        "disclosure": receipt,
        "definition": definition,
        "arguments": dict(call["arguments"]),
    }


def _validate_query_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    pagination_fields = {"next_cursor", "snapshot_high_watermark", "restore_error_count"}
    pagination = {key: response[key] for key in pagination_fields if key in response}
    if pagination:
        if (set(pagination) != pagination_fields
            or payload["dataset"] not in _FORMAL_RECALL_DATASETS
            or any(not isinstance(pagination[key], int) or isinstance(pagination[key], bool)
                   or not 0 <= pagination[key] <= MAX_U64
                   for key in ("snapshot_high_watermark", "restore_error_count"))
            or (pagination["next_cursor"] is not None
                and (not isinstance(pagination["next_cursor"], str)
                     or not 0 < len(pagination["next_cursor"]) <= 32768))
            or bool(response.get("truncated")) != (pagination["next_cursor"] is not None)):
            raise ValueError("Formal recall cursor receipt is invalid")
    elif payload.get("cursor") is not None or payload.get("source_path") is not None:
        raise ValueError("Formal recall continuation lost its snapshot")
    page = {key: value for key, value in response.items() if key not in pagination_fields}
    if pagination:
        if page.get("next_offset") is not None:
            raise ValueError("Formal recall must not expose a live numeric offset")
        page["next_offset"] = len(page.get("records", [])) if page.get("truncated") else None
    result = _validate_paged_response(
        page,
        payload,
        expected_dataset=str(payload["dataset"]),
    )
    if pagination:
        source_filter = payload.get("source_path")
        for record in result["records"]:
            if not isinstance(record, dict):
                raise ValueError("Formal recall returned an invalid record")
            if "source_path" in record or source_filter is not None:
                canonical_path = ChannelPath.model_validate(record.get("source_path")).model_dump(mode="json")
                if isinstance(source_filter, dict) and any(canonical_path[key] != value for key, value in source_filter.items()):
                    raise ValueError("Formal recall returned a source path outside its filter")
    records = [_query_record_for_model(record) for record in result["records"]]
    result = {
        **result,
        **pagination,
        "records": records,
        "output_bytes": len(
            json.dumps(
                records, ensure_ascii=False, sort_keys=True, separators=(",", ":")
            ).encode("utf-8")
        ),
        "search_guidance": ("存在恢复错误，当前结果不代表完整记忆库；请检查正式记忆恢复错误记录。" if pagination.get("restore_error_count", 0) else "") + (
            XINGSHI_QUERY_MATCH_GUIDANCE
            if result["records"]
            else XINGSHI_QUERY_NO_MATCH_GUIDANCE
        ),
    }
    if pagination:
        result["next_offset"] = None
        def encoded(value: dict[str, object]) -> int:
            return len(json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8"))
        if encoded(result) > payload["max_output_bytes"]:
            result["search_guidance"] = (
                "存在恢复错误，结果不完整。沿 next_cursor 续查；省略 cursor 才追新。"
                if pagination["restore_error_count"] else
                "沿 next_cursor 续查；省略 cursor 才追新。用 read_dataset 精读。"
            )
        if encoded(result) > payload["max_output_bytes"]:
            raise ValueError("Formal recall response exceeds its complete output budget")
    return result


def _query_record_for_model(record: object) -> object:
    if not isinstance(record, dict):
        return record
    # Only project structured storage metadata, never rewrite business content.
    internal_fields = {
        "source_path_ref",
        "origin_m01_seq",
        "origin_m01_information_id",
        "error_record_id",
    }
    projected = {
        key: value
        for key, value in record.items()
        if key not in internal_fields and not key.endswith(("_hash", "_sha256"))
    }
    if record.get("record_kind") == "restore_error":
        error = record.get("restore_error")
        if isinstance(error, dict):
            projected["restore_error"] = {
                key: value
                for key, value in error.items()
                if key
                in {
                    "target_key",
                    "operation",
                    "error_code",
                    "created_at_unix_ms",
                    "updated_at_unix_ms",
                }
            }
    return projected


def _validate_xingshi_business_mutation_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    if (
        next(
            Draft202012Validator(
                _xingshi_business_mutation_output_schema()
            ).iter_errors(response),
            None,
        )
        is not None
    ):
        raise _invalid_gateway_response(
            "YiChen Xingshi business mutation returned an invalid receipt."
        )
    dataset = payload["dataset"]
    action = payload["action"]
    if response["dataset"] != dataset or response["action"] != action:
        raise _invalid_gateway_response(
            "YiChen Xingshi business mutation receipt does not match the request."
        )
    expected_disposition = {
        "create": "created",
        "update": "updated",
        "delete": "deleted",
        "retire": "retired",
        "membership_attach": "membership_attached",
        "membership_update": "membership_updated",
        "membership_detach": "membership_detached",
    }[str(action)]
    unchanged = (
        action in {"update", "membership_update"}
        and response["disposition"] == "unchanged"
    )
    if response["disposition"] != expected_disposition and not unchanged:
        raise _invalid_gateway_response(
            "YiChen Xingshi business mutation disposition is invalid."
        )
    if payload["dataset"] == "relationship_records":
        if action == "create":
            person_id = response["person_id"]
            if not isinstance(person_id, str) or re.fullmatch(r"PID_[0-9A-HJKMNP-TV-Z]{26}", person_id) is None or response["record_id"] != person_id:
                raise _invalid_gateway_response("YiChen Xingshi person creation must return its real domain-issued PID.")
        elif response["person_id"] != payload["person_id"]:
            raise _invalid_gateway_response(
                "YiChen Xingshi relationship mutation target does not match the request."
            )
    elif action != "create" and response["record_id"] != payload["record_id"]:
        raise _invalid_gateway_response(
            "YiChen Xingshi business mutation target does not match the request."
        )
    modified_at = response["modified_at"]
    removed = action in {"delete", "retire"}
    if (removed and modified_at is not None) or (
        not removed and not _is_xingshi_modified_at(modified_at)
    ):
        raise _invalid_gateway_response(
            "YiChen Xingshi business mutation modified_at receipt is invalid."
        )
    if unchanged and _parse_xingshi_content_time(str(modified_at)) != _parse_xingshi_content_time(
        str(payload["expected_modified_at"])
    ):
        raise _invalid_gateway_response(
            "YiChen Xingshi unchanged receipt must retain the requested content version."
        )
    return response


def _validate_audit_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    if payload.get("action") == "read":
        return _validate_chunk_response(
            response,
            payload,
            identifier_field="revision_id",
            include_dataset=True,
            include_revision=False,
            expected_dataset="cognition_revision_ledger",
        )
    result = _validate_paged_response(
        response,
        payload,
        expected_dataset="cognition_revision_ledger",
    )
    for record in result["records"]:
        _validate_audit_summary_record(record)
    return result


def _validate_audit_summary_record(record: object) -> None:
    expected_fields = {
        "revision_id",
        "new_cognition_id",
        "origin_run_id",
        "origin_step_id",
        "origin_item_index",
        "commit_id",
        "created_at_unix_ms",
        "model_judgment",
        "model_reasoning_summary",
        "operation_kinds",
    }
    if not isinstance(record, dict) or set(record) != expected_fields:
        raise ValueError("Xingshi cognition audit summary fields are invalid")
    for field in (
        "revision_id",
        "origin_run_id",
        "origin_step_id",
        "commit_id",
    ):
        value = record[field]
        if not isinstance(value, str) or not value or len(value.encode("utf-8")) > 256:
            raise ValueError("Xingshi cognition audit summary identifier is invalid")
    new_cognition_id = record["new_cognition_id"]
    if new_cognition_id is not None and (
        not isinstance(new_cognition_id, str)
        or not new_cognition_id
        or len(new_cognition_id.encode("utf-8")) > 256
    ):
        raise ValueError("Xingshi cognition audit summary cognition is invalid")
    origin_item_index = record["origin_item_index"]
    created_at_unix_ms = record["created_at_unix_ms"]
    if (
        not isinstance(origin_item_index, int)
        or isinstance(origin_item_index, bool)
        or origin_item_index < 0
        or not isinstance(created_at_unix_ms, int)
        or isinstance(created_at_unix_ms, bool)
        or created_at_unix_ms <= 0
    ):
        raise ValueError("Xingshi cognition audit summary ordering is invalid")
    for field, byte_limit in (
        ("model_judgment", 512),
        ("model_reasoning_summary", 2048),
    ):
        value = record[field]
        if (
            not isinstance(value, str)
            or not value
            or len(value.encode("utf-8")) > byte_limit
        ):
            raise ValueError("Xingshi cognition audit summary text is invalid")
    operation_kinds = record["operation_kinds"]
    if (
        not isinstance(operation_kinds, list)
        or len(operation_kinds) > 64
        or any(
            not isinstance(value, str) or not value or len(value.encode("utf-8")) > 64
            for value in operation_kinds
        )
        or len(operation_kinds) != len(set(operation_kinds))
    ):
        raise ValueError("Xingshi cognition audit operation kinds are invalid")


def _validate_paged_response(
    response: dict[str, object],
    payload: dict[str, object],
    *,
    expected_dataset: str,
) -> dict[str, object]:
    expected_fields = {
        "dataset",
        "records",
        "limit",
        "offset",
        "next_offset",
        "output_bytes",
        "truncated",
    }
    if set(response) != expected_fields:
        raise ValueError("Xingshi query response fields are invalid")
    records = response["records"]
    limit = payload["limit"]
    offset = payload["offset"]
    output_budget = payload["max_output_bytes"]
    if (
        response["dataset"] != expected_dataset
        or not isinstance(records, list)
        or not isinstance(limit, int)
        or isinstance(limit, bool)
        or len(records) > limit
        or response["limit"] != limit
        or response["offset"] != offset
    ):
        raise ValueError("Xingshi query response binding is invalid")
    encoded_records = json.dumps(
        records,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    output_bytes = response["output_bytes"]
    if (
        not isinstance(output_bytes, int)
        or isinstance(output_bytes, bool)
        or output_bytes != len(encoded_records)
        or not isinstance(output_budget, int)
        or output_bytes > output_budget
    ):
        raise ValueError("Xingshi query response budget is invalid")
    next_offset = response["next_offset"]
    truncated = response["truncated"]
    if not isinstance(truncated, bool):
        raise ValueError("Xingshi query truncation receipt is invalid")
    if next_offset is None:
        if truncated:
            raise ValueError("Xingshi query truncation receipt is inconsistent")
    elif (
        not isinstance(next_offset, int)
        or isinstance(next_offset, bool)
        or not isinstance(offset, int)
        or len(records) == 0
        or next_offset != offset + len(records)
        or next_offset <= offset
        or next_offset > 10000
        or not truncated
    ):
        raise ValueError("Xingshi query next offset is invalid")
    return response


def _validate_cognition_chunk_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    return _validate_chunk_response(
        response,
        payload,
        identifier_field="cognition_id",
        include_revision=False,
        include_modified_at=True,
    )


def _validate_business_chunk_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    return _validate_chunk_response(
        response,
        payload,
        identifier_field="record_id",
        include_dataset=True,
        include_revision=False,
        include_modified_at=True,
    )


def _validate_chunk_response(
    response: dict[str, object],
    payload: dict[str, object],
    *,
    identifier_field: str,
    include_dataset: bool = False,
    include_revision: bool = True,
    include_modified_at: bool = False,
    expected_dataset: str | None = None,
) -> dict[str, object]:
    expected_fields = {
        identifier_field,
        "byte_offset",
        "chunk_text",
        "chunk_bytes",
        "total_bytes",
        "next_offset",
    }
    if include_revision:
        expected_fields.add("revision")
    if include_modified_at:
        expected_fields.add("modified_at")
    if include_dataset:
        expected_fields.add("dataset")
    if set(response) - {"chunk_sha256", "record_sha256"} != expected_fields:
        raise ValueError("Xingshi chunk response fields are invalid")
    if (
        response[identifier_field] != payload[identifier_field]
        or response["byte_offset"] != payload["byte_offset"]
        or (include_revision and response["revision"] != payload["revision"])
        or (
            include_modified_at
            and (
                response["modified_at"] != payload["modified_at"]
                or not _is_xingshi_modified_at(response["modified_at"])
            )
        )
        or (
            include_dataset
            and response["dataset"]
            != (
                expected_dataset if expected_dataset is not None else payload["dataset"]
            )
        )
    ):
        raise ValueError("Xingshi chunk response binding is invalid")
    chunk_text = response["chunk_text"]
    if not isinstance(chunk_text, str):
        raise ValueError("Xingshi chunk text is invalid")
    chunk = chunk_text.encode("utf-8")
    chunk_bytes = response["chunk_bytes"]
    total_bytes = response["total_bytes"]
    byte_offset = response["byte_offset"]
    max_output_bytes = payload["max_output_bytes"]
    if (
        not isinstance(chunk_bytes, int)
        or isinstance(chunk_bytes, bool)
        or chunk_bytes != len(chunk)
        or not isinstance(max_output_bytes, int)
        or chunk_bytes <= 0
        or chunk_bytes > max_output_bytes
        or not isinstance(total_bytes, int)
        or isinstance(total_bytes, bool)
        or not 1 <= total_bytes <= MAX_XINGSHI_LEDGER_RECORD_BYTES
        or not isinstance(byte_offset, int)
        or isinstance(byte_offset, bool)
        or not 0 <= byte_offset <= MAX_XINGSHI_LEDGER_RECORD_BYTES
        or byte_offset + chunk_bytes > total_bytes
    ):
        raise ValueError("Xingshi chunk byte receipt is invalid")
    next_offset = response["next_offset"]
    end_offset = byte_offset + chunk_bytes
    if next_offset is None:
        if end_offset != total_bytes:
            raise ValueError("Xingshi final chunk is incomplete")
    elif (
        not isinstance(next_offset, int)
        or isinstance(next_offset, bool)
        or next_offset != end_offset
        or next_offset >= total_bytes
        or next_offset > MAX_XINGSHI_LEDGER_RECORD_BYTES
        or chunk_bytes == 0
    ):
        raise ValueError("Xingshi chunk continuation is invalid")
    return {
        key: value
        for key, value in response.items()
        if key not in {"chunk_sha256", "record_sha256"}
    }


def _validate_formal_run_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    if payload.get("action") == "status":
        if (
            next(
                Draft202012Validator(_formal_status_output_schema()).iter_errors(
                    response
                ),
                None,
            )
            is not None
        ):
            raise ValueError("Xingshi organizer status response is invalid")
        requested_run_id = payload.get("run_id")
        run = response.get("run")
        if requested_run_id is not None and (
            not isinstance(run, dict) or run.get("run_id") != requested_run_id
        ):
            raise ValueError("Xingshi organizer status run binding is invalid")
        return response
    if set(response) != {
        "task_group_id",
        "run_id",
        "job_id",
        "duplicate",
    }:
        raise ValueError("Xingshi formal run response fields are invalid")
    for field in ("task_group_id", "run_id", "job_id"):
        value = response[field]
        if not isinstance(value, str) or not value or len(value) > 256:
            raise ValueError("Xingshi formal run identifier is invalid")
    if not isinstance(response["duplicate"], bool):
        raise ValueError("Xingshi formal duplicate receipt is invalid")
    return response


def _validate_xingshi_basic_store_probe_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    if payload:
        raise ValueError("Xingshi basic-store probe payload is invalid")
    schema = _xingshi_basic_store_probe_output_schema()
    if next(Draft202012Validator(schema).iter_errors(response), None) is not None:
        raise ValueError("Xingshi basic-store probe response is invalid")
    state = response["state"]
    diagnostic_code = response["diagnostic_code"]
    quarantine_reason = response["quarantine_reason"]
    failure_confirmed = response["storage_failure_confirmed"]
    replacement_available = response["connection_replacement_available"]
    if state == "healthy":
        valid = (
            diagnostic_code is None
            and quarantine_reason is None
            and failure_confirmed is False
            and replacement_available is False
        )
    elif state == "quarantined":
        valid = (
            isinstance(diagnostic_code, str)
            and isinstance(quarantine_reason, str)
            and failure_confirmed is True
        )
    else:
        valid = (
            isinstance(diagnostic_code, str)
            and quarantine_reason is None
            and failure_confirmed is False
            and replacement_available is False
        )
    if not valid:
        raise ValueError("Xingshi basic-store probe state is inconsistent")
    return response


def _validate_xingshi_basic_store_recover_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    if payload != {"effect_confirmed": True}:
        raise ValueError("Xingshi basic-store recovery payload is invalid")
    schema = _xingshi_basic_store_recover_output_schema()
    if next(Draft202012Validator(schema).iter_errors(response), None) is not None:
        raise ValueError("Xingshi basic-store recovery receipt is invalid")
    return response


def _validate_xingshi_row_restore_request(
    request: object,
) -> dict[str, object]:
    expected_fields = {"backup_id", "table_name", "target_key"}
    if not isinstance(request, dict) or set(request) != expected_fields:
        raise HubRuntimeError(
            HUB_CAPABILITY_ARGUMENTS_INVALID,
            "Xingshi row restore accepts only backup_id, table_name, and target_key.",
        )
    if not _is_xingshi_backup_id(request["backup_id"]):
        raise _invalid_xingshi_row_restore_request()
    if not _is_xingshi_table_identifier(request["table_name"]):
        raise _invalid_xingshi_row_restore_request()

    target_key = request["target_key"]
    target_key_bytes = _canonical_restore_json_bytes(target_key)
    if (
        not isinstance(target_key, dict)
        or target_key_bytes is None
        or len(target_key_bytes) > MAX_XINGSHI_ROW_RESTORE_TARGET_KEY_BYTES
    ):
        raise _invalid_xingshi_row_restore_request()

    encoded_request = _canonical_restore_json_bytes(request)
    if (
        encoded_request is None
        or len(encoded_request) > MAX_XINGSHI_ROW_RESTORE_REQUEST_BYTES
    ):
        raise _invalid_xingshi_row_restore_request()
    return request


def _invalid_xingshi_row_restore_request() -> HubRuntimeError:
    return HubRuntimeError(
        HUB_CAPABILITY_ARGUMENTS_INVALID,
        "Xingshi row restore request values are invalid.",
    )


def _validate_xingshi_row_restore_response(
    response: dict[str, object],
    payload: dict[str, object],
) -> dict[str, object]:
    request = _validate_xingshi_row_restore_request(payload)
    # The host returns its full immutable audit receipt. Validate that receipt
    # here, then expose only the business result to the model.
    expected_fields = {
        "disposition",
        "restore_attempt_id",
        "backup_id",
        "source_run_id",
        "workspace_id",
        "period_key",
        "backup_created_at_unix_ms",
        "expected_manifest_sha256",
        "manifest_sha256",
        "table_name",
        "target_key",
        "target_key_sha256",
        "source_row_key",
        "source_row_sha256",
        "expected_current",
        "restored_row_sha256",
        "error_code",
        "restored_at_unix_ms",
    }
    if not isinstance(response, dict) or set(response) != expected_fields:
        raise ValueError("Xingshi row restore receipt fields are invalid")
    anchors = (
        ("backup_id", request["backup_id"]),
        ("table_name", request["table_name"]),
        ("target_key", request["target_key"]),
    )
    if any(response[field] != expected for field, expected in anchors):
        raise ValueError("Xingshi row restore receipt anchors are invalid")

    if response["disposition"] not in {
        "restored",
        "existing",
        "row_error",
        "rebuild_required",
    }:
        raise ValueError("Xingshi row restore disposition is invalid")
    if not _is_xingshi_identifier(response["restore_attempt_id"]):
        raise ValueError("Xingshi row restore receipt identifier is invalid")
    if not _is_xingshi_backup_id(response["backup_id"]):
        raise ValueError("Xingshi row restore receipt backup is invalid")
    for field in ("source_run_id", "workspace_id", "period_key"):
        if not _is_xingshi_identifier(response[field]):
            raise ValueError("Xingshi row restore receipt identifier is invalid")
    if not _is_u64_timestamp(response["backup_created_at_unix_ms"]):
        raise ValueError("Xingshi row restore timestamp is invalid")
    if not _is_sha256(response["expected_manifest_sha256"]):
        raise ValueError("Xingshi row restore manifest anchor is invalid")
    if response["manifest_sha256"] is not None and not _is_sha256(
        response["manifest_sha256"]
    ):
        raise ValueError("Xingshi row restore manifest receipt is invalid")
    if not _is_xingshi_table_identifier(response["table_name"]):
        raise ValueError("Xingshi row restore table is invalid")

    target_key = response["target_key"]
    target_key_bytes = _canonical_restore_json_bytes(target_key)
    if (
        not isinstance(target_key, dict)
        or target_key_bytes is None
        or len(target_key_bytes) > MAX_XINGSHI_ROW_RESTORE_TARGET_KEY_BYTES
        or not _is_sha256(response["target_key_sha256"])
        or hashlib.sha256(target_key_bytes).hexdigest() != response["target_key_sha256"]
    ):
        raise ValueError("Xingshi row restore target key is invalid")
    if not _valid_xingshi_expected_current(response["expected_current"]):
        raise ValueError("Xingshi row restore expected current is invalid")
    if not _is_u64_timestamp(response["restored_at_unix_ms"]):
        raise ValueError("Xingshi row restore timestamp is invalid")
    _validate_nullable_restore_sha(response, "source_row_sha256")
    _validate_nullable_restore_sha(response, "restored_row_sha256")
    _validate_nullable_restore_sha(response, "manifest_sha256")
    _validate_nullable_restore_text(
        response["source_row_key"], MAX_XINGSHI_ROW_RESTORE_LOGICAL_KEY_BYTES
    )
    _validate_nullable_restore_text(
        response["error_code"], MAX_XINGSHI_ROW_RESTORE_ERROR_CODE_BYTES
    )

    disposition = response["disposition"]
    manifest = response["manifest_sha256"]
    expected_manifest = response["expected_manifest_sha256"]
    source_row_key = response["source_row_key"]
    source_row_sha256 = response["source_row_sha256"]
    restored_row_sha256 = response["restored_row_sha256"]
    error_code = response["error_code"]
    if disposition in {"restored", "existing"}:
        if (
            manifest != expected_manifest
            or not isinstance(source_row_key, str)
            or not isinstance(source_row_sha256, str)
            or not isinstance(restored_row_sha256, str)
            or error_code is not None
        ):
            raise ValueError("Xingshi row restore success receipt is inconsistent")
    elif disposition == "row_error":
        if (
            (manifest is not None and manifest != expected_manifest)
            or not isinstance(source_row_key, str)
            or restored_row_sha256 is not None
            or not isinstance(error_code, str)
        ):
            raise ValueError("Xingshi row restore error receipt is inconsistent")
    elif (
        manifest != expected_manifest
        or source_row_key is not None
        or source_row_sha256 is not None
        or restored_row_sha256 is not None
        or error_code is not None
    ):
        raise ValueError("Xingshi row restore rebuild receipt is inconsistent")
    return {
        "disposition": disposition,
        "backup_id": response["backup_id"],
        "table_name": response["table_name"],
        "target_key": response["target_key"],
        "source_row_key": source_row_key,
        "error_code": error_code,
    }


def _is_xingshi_identifier(value: object) -> bool:
    if not isinstance(value, str):
        return False
    encoded = value.encode("utf-8", errors="surrogatepass")
    if not 1 <= len(encoded) <= MAX_XINGSHI_ROW_RESTORE_IDENTIFIER_BYTES:
        return False
    allowed = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._:/-"
    return all(byte in allowed for byte in encoded)


def _is_xingshi_table_identifier(value: object) -> bool:
    if not isinstance(value, str):
        return False
    encoded = value.encode("utf-8", errors="surrogatepass")
    if not 1 <= len(encoded) <= MAX_XINGSHI_ROW_RESTORE_IDENTIFIER_BYTES or value in {
        ".",
        "..",
    }:
        return False
    allowed = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-"
    return all(byte in allowed for byte in encoded)


def _is_xingshi_backup_id(value: object) -> bool:
    if not _is_xingshi_identifier(value):
        return False
    assert isinstance(value, str)
    return value not in {".", ".."} and not any(
        character in value for character in ("/", "\\", ":")
    )


def _is_u64_timestamp(value: object) -> bool:
    return (
        isinstance(value, int) and not isinstance(value, bool) and 1 <= value <= MAX_U64
    )


def _valid_xingshi_expected_current(value: object) -> bool:
    if not isinstance(value, dict):
        return False
    if set(value) == {"kind"}:
        return value["kind"] == "absent"
    return (
        set(value) == {"kind", "row_sha256"}
        and value["kind"] == "row_sha256"
        and _is_sha256(value["row_sha256"])
    )


def _canonical_restore_json_bytes(value: object) -> bytes | None:
    try:
        return json.dumps(
            value,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
    except (TypeError, ValueError, UnicodeError):
        return None


def _validate_nullable_restore_sha(
    response: dict[str, object],
    field: str,
) -> None:
    value = response[field]
    if value is not None and not _is_sha256(value):
        raise ValueError("Xingshi row restore digest is invalid")


def _validate_nullable_restore_text(value: object, max_bytes: int) -> None:
    if value is None:
        return
    if not isinstance(value, str):
        raise ValueError("Xingshi row restore text is invalid")
    encoded = value.encode("utf-8", errors="surrogatepass")
    if (
        not encoded
        or len(encoded) > max_bytes
        or any(byte in {0, 10, 13} for byte in encoded)
    ):
        raise ValueError("Xingshi row restore text is invalid")


def _is_sha256(value: object) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(character in "0123456789abcdef" for character in value)
    )


def _safe_gateway_dependency_code(code: str) -> str:
    if code in _SAFE_GATEWAY_DEPENDENCY_CODES:
        return code
    return _UNKNOWN_GATEWAY_DEPENDENCY_CODE


def _call_key(request: ToolExecutionRequest) -> str:
    return ":".join((str(request.run_id), request.arguments_hash))


def _context_call_key(
    arguments: dict[str, Any],
    context: ToolExecutionContext,
) -> str:
    from ..contracts import canonical_json_hash

    return ":".join(
        (
            str(context.run_id),
            canonical_json_hash(arguments),
        )
    )
