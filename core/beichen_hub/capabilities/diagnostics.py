from __future__ import annotations

import json
from collections.abc import Callable, Mapping
from typing import Any, Protocol

from ..contracts import (
    CapabilityDefinition,
    CapabilitySideEffect,
    ControlMode,
    InvocationId,
    PromptInspectionKind,
    PromptInspectionRequest,
    PromptModuleId,
)
from ..prompting import PromptInspectionService
from ..prompting.persona_store import PersonaStateStore
from .provider import CapabilityRegistration, ToolExecutionContext


class TraceRepository(Protocol):
    def trace_for_run(
        self,
        run_id: str,
        *,
        limit: int = 100,
    ) -> tuple[Any, ...]: ...


class SystemEventAccess(Protocol):
    def latest_system_events(
        self,
        *,
        limit: int = 100,
        offset: int = 0,
    ) -> list[dict[str, Any]]: ...

    def read_system_event(self, event_ref: str) -> dict[str, Any]: ...

    def query_system_events(
        self, *, limit: int = 20, cursor: str | None = None,
        filters: dict[str, str] | None = None, after_event_ref: str | None = None,
    ) -> dict[str, Any]: ...


_COGNITION_DIAGNOSTIC_DEFAULT_BYTES = 12 * 1024
_COGNITION_DIAGNOSTIC_MAX_BYTES = 16 * 1024
_COGNITION_DIAGNOSTIC_TRANSPORT_BYTES = 20 * 1024
_COGNITION_DIAGNOSTIC_EVENT_SUMMARY_BYTES = 768


def _diagnostic_json_bytes(value: Any) -> int:
    return len(
        json.dumps(
            value,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
    )


def _diagnostic_integer(
    arguments: Mapping[str, Any],
    key: str,
    *,
    default: int,
    minimum: int,
    maximum: int | None = None,
) -> int:
    value = arguments.get(key, default)
    if not isinstance(value, int) or isinstance(value, bool) or value < minimum:
        raise ValueError(f"{key} must be an integer >= {minimum}")
    if maximum is not None and value > maximum:
        raise ValueError(f"{key} must be <= {maximum}")
    return value


def _diagnostic_utf8_boundary(encoded: bytes, offset: int) -> bool:
    return (
        offset == 0
        or offset == len(encoded)
        or encoded[offset] & 0b1100_0000 != 0b1000_0000
    )


def _diagnostic_utf8_prefix(value: str, max_bytes: int) -> str:
    encoded = value.encode("utf-8")
    end = min(len(encoded), max_bytes)
    while end > 0 and not _diagnostic_utf8_boundary(encoded, end):
        end -= 1
    return encoded[:end].decode("utf-8")


def _diagnostic_event_summary(record: Mapping[str, Any]) -> dict[str, Any]:
    projected = _diagnostic_event_reference(record)
    for source_key, public_key in (
        ("category", "category"),
        ("name", "name"),
        ("severity", "severity"),
        ("source_component", "component"),
        ("record_kind", "kind"),
        ("timestamp", "occurred_at"),
        ("run_id", "run_id"),
        ("event_id", "event_id"),
        ("task_id", "task_id"),
        ("tool_call_id", "tool_call_id"),
        ("invocation_id", "invocation_id"),
        ("trace_record_id", "trace_record_id"),
    ):
        value = record.get(source_key)
        if value is not None and not isinstance(value, (dict, list)):
            projected[public_key] = _diagnostic_utf8_prefix(str(value), 256)
    for key in ("message", "description", "text_content", "summary"):
        value = record.get(key)
        if isinstance(value, str) and value.strip():
            projected["summary"] = _diagnostic_utf8_prefix(
                value.strip(),
                _COGNITION_DIAGNOSTIC_EVENT_SUMMARY_BYTES,
            )
            break
    return projected


def _diagnostic_event_reference(record: Mapping[str, Any]) -> dict[str, str]:
    event_ref = record.get("event_ref")
    return {"event_ref": event_ref} if isinstance(event_ref, str) and event_ref else {}


def _diagnostic_model_event(value: Any) -> Any:
    if isinstance(value, Mapping):
        return _diagnostic_event_summary(value)
    if isinstance(value, list | tuple):
        return [_diagnostic_model_event(item) for item in value]
    return value


def _diagnostic_chunk_result(
    encoded: bytes,
    *,
    offset: int,
    max_output_bytes: int,
    metadata: Mapping[str, Any],
) -> dict[str, Any]:
    if offset > len(encoded):
        raise ValueError("offset exceeds the diagnostic content")
    if not _diagnostic_utf8_boundary(encoded, offset):
        raise ValueError("offset must be on a UTF-8 boundary")
    chunk_end = min(offset + max_output_bytes, len(encoded))
    while chunk_end > offset and not _diagnostic_utf8_boundary(encoded, chunk_end):
        chunk_end -= 1
    while True:
        result = {
            **metadata,
            "offset": offset,
            "content": encoded[offset:chunk_end].decode("utf-8"),
            "next_offset": chunk_end if chunk_end < len(encoded) else None,
        }
        if (
            _diagnostic_json_bytes(result) <= _COGNITION_DIAGNOSTIC_TRANSPORT_BYTES
            or chunk_end == offset
        ):
            return result
        chunk_end = max(offset, chunk_end - 1_024)
        while chunk_end > offset and not _diagnostic_utf8_boundary(encoded, chunk_end):
            chunk_end -= 1


class _PromptInspectHandler:
    def __init__(self, service: PromptInspectionService) -> None:
        self._service = service

    def execute(self, arguments, context: ToolExecutionContext) -> Any:
        kind = PromptInspectionKind(str(arguments.get("kind", "full")))
        module_id = arguments.get("module_id")
        request = PromptInspectionRequest(
            kind=kind,
            module_id=(
                PromptModuleId(str(module_id)) if module_id is not None else None
            ),
        )
        text = self._service.inspect_scoped(
            request,
            control_mode=context.control_mode,
            current_run_id=context.run_id,
            invocation_id=context.invocation_id,
        )
        return {"inspection": text}


class _CognitionContextDiagnosticHandler:
    def __init__(
        self,
        *,
        prompt_inspection: PromptInspectionService,
        system_event_access: SystemEventAccess,
    ) -> None:
        self._prompt_inspection = prompt_inspection
        self._system_event_access = system_event_access

    def execute(self, arguments, context: ToolExecutionContext) -> Any:
        view = str(arguments.get("view", "overview"))
        if view not in {"overview", "prompt", "system_log", "system_event"}:
            raise ValueError(
                "view must be overview, prompt, system_log, or system_event"
            )
        prompt_ref = InvocationId(
            str(arguments.get("prompt_ref") or context.invocation_id)
        )
        if view == "overview":
            page = self._system_event_access.query_system_events(limit=4)
            return {
                "scope": "current_invocation",
                "prompt_ref": prompt_ref,
                "view": "overview",
                "recent_system_logs": [
                    _diagnostic_event_summary(record) for record in page["records"]
                ],
                "prompt_read": {
                    "view": "prompt",
                    "prompt_ref": prompt_ref,
                    "offset": 0,
                },
                "system_log_read": {
                    "view": "system_log",
                    "cursor": page["next_cursor"],
                } if page["next_cursor"] is not None else None,
                "system_log_snapshot_end_ref": page["snapshot_end_ref"],
                "system_event_read": {
                    "view": "system_event",
                    "event_ref": "copy_from_system_log",
                    "offset": 0,
                },
            }
        offset = _diagnostic_integer(
            arguments,
            "offset",
            default=0,
            minimum=0,
        )
        if view == "prompt":
            prompt = self._prompt_inspection.inspect_scoped(
                PromptInspectionRequest(kind=PromptInspectionKind.FULL),
                control_mode=context.control_mode,
                current_run_id=context.run_id,
                invocation_id=prompt_ref,
            )
            return _diagnostic_chunk_result(
                prompt.encode("utf-8"),
                offset=offset,
                max_output_bytes=_COGNITION_DIAGNOSTIC_DEFAULT_BYTES,
                metadata={
                    "scope": "current_invocation",
                    "prompt_ref": prompt_ref,
                    "view": "prompt",
                },
            )

        if view == "system_event":
            event_ref = str(arguments.get("event_ref") or "")
            if not event_ref:
                raise ValueError("event_ref is required for view=system_event")
            record = _diagnostic_model_event(
                self._system_event_access.read_system_event(event_ref)
            )
            encoded_record = json.dumps(
                record,
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
            return _diagnostic_chunk_result(
                encoded_record,
                offset=offset,
                max_output_bytes=_COGNITION_DIAGNOSTIC_DEFAULT_BYTES,
                metadata={
                    "view": "system_event",
                    "event_ref": event_ref,
                },
            )

        if offset:
            raise ValueError("system_log uses next_cursor, not offset; omit cursor to start a new snapshot")
        page = self._system_event_access.query_system_events(
            limit=20, cursor=arguments.get("cursor"), filters=arguments.get("filters"),
            after_event_ref=arguments.get("after_event_ref"),
        )
        records = [_diagnostic_event_summary(row) for row in page["records"]]
        result = {
            **page,
            "view": "system_log",
            "records": records,
        }
        while _diagnostic_json_bytes(result) > _COGNITION_DIAGNOSTIC_TRANSPORT_BYTES:
            candidates = [i for i, row in enumerate(records) if len(row) > 1]
            if not candidates:
                raise ValueError("system log query metadata exceeds the output limit")
            index = max(candidates, key=lambda i: _diagnostic_json_bytes(records[i]))
            records[index] = _diagnostic_event_reference(records[index])
            result["truncated"] = True
        return result


class _TraceInspectHandler:
    def __init__(self, repository: TraceRepository) -> None:
        self._repository = repository

    def execute(self, arguments, context: ToolExecutionContext) -> Any:
        limit = min(int(arguments.get("limit", 50)), 100)
        records = self._repository.trace_for_run(
            context.run_id,
            limit=limit,
        )
        rendered: list[dict[str, Any]] = []
        used = 0
        limit_reached = False
        for record in records:
            item = _trace_model_summary(record)
            size = len(json.dumps(item, ensure_ascii=False, separators=(",", ":")))
            if used + size > 512 * 1024:
                limit_reached = True
                break
            rendered.append(item)
            used += size
        return {
            "scope": "current_run",
            "records": rendered,
            "truncated": limit_reached or len(records) == limit,
        }


def _trace_model_summary(record: Any) -> dict[str, Any]:
    summary: str | None = None
    payload = record.payload
    if isinstance(payload, Mapping):
        for key in ("public_message", "message", "reason", "status"):
            value = payload.get(key)
            if isinstance(value, str) and value.strip():
                summary = " ".join(value.split())[:2048]
                break
    projected = {
        "category": record.category.value,
        "name": record.name,
        "component": record.source_component,
        "severity": record.severity.value,
        "occurred_at": record.occurred_at.isoformat(),
    }
    if summary is not None:
        projected["summary"] = summary
    return projected


class _HealthHandler:
    def __init__(
        self,
        provider: Callable[[], Mapping[str, Any]],
    ) -> None:
        self._provider = provider

    def execute(self, arguments, context) -> Any:
        del arguments, context
        snapshot = dict(self._provider())
        component_health = snapshot.get("component_health")
        components: list[dict[str, str]] = []
        if isinstance(component_health, Mapping):
            for name, value in sorted(
                component_health.items(), key=lambda item: str(item[0])
            ):
                if not isinstance(value, Mapping):
                    continue
                status = value.get("status")
                components.append(
                    {
                        "component": str(name),
                        "status": status if isinstance(status, str) else "unknown",
                    }
                )
        return {
            "status": (
                snapshot["status"]
                if isinstance(snapshot.get("status"), str)
                else "unknown"
            ),
            "accepting_events": bool(snapshot.get("accepting_events", False)),
            "counts": {
                "queued": _nonnegative_count(snapshot.get("queued_runs")),
                "active": _nonnegative_count(snapshot.get("active_runs")),
                "waiting": _nonnegative_count(snapshot.get("waiting_runs")),
                "responses_pending": _nonnegative_count(
                    snapshot.get("response_queue_size")
                ),
                "components": len(components),
            },
            "components": components,
        }


def _nonnegative_count(value: Any) -> int:
    if isinstance(value, int) and not isinstance(value, bool) and value >= 0:
        return value
    return 0


class _PersonalityGetHandler:
    def __init__(self, store: PersonaStateStore) -> None:
        self._store = store

    def execute(self, arguments, context) -> Any:
        del arguments, context
        state = self._store.snapshot()
        content = state.personality
        return {
            "content": content,
            "work_modes": [
                {
                    "mode_id": mode.mode_id,
                    "title": mode.title,
                    "prompt": mode.prompt,
                }
                for mode in sorted(state.work_modes, key=lambda item: item.mode_id)
            ],
        }


class _ReloadHandler:
    def __init__(
        self,
        capability_reload: Callable[[], int],
        prompt_reload: Callable[[], Any],
    ) -> None:
        self._capability_reload = capability_reload
        self._prompt_reload = prompt_reload

    def execute(self, arguments, context) -> Any:
        del context
        module_name = str(arguments["module_name"])
        requested = (
            [
                "capabilities",
                "prompting",
                "xingshi_graph",
                "external_adapters",
                "scheduler",
            ]
            if module_name == "all"
            else [module_name]
        )
        results: dict[str, Any] = {}
        for name in requested:
            if name == "capabilities":
                self._capability_reload()
                results[name] = {"status": "reloaded"}
            elif name == "prompting":
                self._prompt_reload()
                results[name] = {"status": "reloaded"}
            else:
                results[name] = {"status": "not_supported"}
        return {"modules": results}


class DiagnosticsCapabilityProvider:
    provider_id = "beichen.diagnostics"

    def __init__(
        self,
        *,
        prompt_inspection: PromptInspectionService,
        trace_repository: TraceRepository,
        system_event_access: SystemEventAccess,
        health_provider: Callable[[], Mapping[str, Any]],
        persona_store: PersonaStateStore,
        capability_reload: Callable[[], int],
        prompt_reload: Callable[[], Any],
        disabled_capability_ids: frozenset[str] = frozenset(),
    ) -> None:
        self._prompt_inspection = prompt_inspection
        self._trace_repository = trace_repository
        self._system_event_access = system_event_access
        self._health_provider = health_provider
        self._persona_store = persona_store
        self._capability_reload = capability_reload
        self._prompt_reload = prompt_reload
        self._disabled_capability_ids = disabled_capability_ids

    def load(self) -> tuple[CapabilityRegistration, ...]:
        object_output = {"type": "object"}
        project_and_workspace = (
            ControlMode.WORKSPACE,
            ControlMode.PROJECT,
        )
        registrations = (
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.xingshi.context_diagnostics",
                    llm_name="xingshi_diagnose_context",
                    description=(
                        "诊断认知与运行时，不代替正式记忆检索。view=overview 返回近期日志和当前提示词入口；"
                        "system_log 用 filters 按 run_id/event_id/task_id 精确定位，首次固定上界，按 next_cursor 向旧日志续读，"
                        "空 records 但 next_cursor 非空表示扫描未结束。"
                        "不要按 offset 翻日志。明确刷新范围时省略 cursor；after_event_ref 只读日志排列中锚点之后的部分，"
                        "要包含回填的旧日期日志则不传 after_event_ref。"
                        "prompt/system_event 按 next_offset 续读同一份内容；单条日志用 event_ref。不能读取其他 Run 的完整提示词。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {
                            "view": {
                                "type": "string",
                                "enum": [
                                    "overview",
                                    "prompt",
                                    "system_log",
                                    "system_event",
                                ],
                            },
                            "offset": {
                                "type": "integer",
                                "minimum": 0,
                                "description": "只用于 prompt/system_event 的 UTF-8 正文续读，不用于日志列表。",
                            },
                            "cursor": {"type": "string", "minLength": 1, "maxLength": 8192},
                            "after_event_ref": {"type": "string", "minLength": 81, "maxLength": 85},
                            "filters": {
                                "type": "object", "additionalProperties": False,
                                "properties": {key: {"type": "string", "minLength": 1, "maxLength": 256}
                                               for key in ("run_id", "event_id", "invocation_id", "tool_call_id",
                                                           "task_id", "trace_record_id", "name", "severity", "source_component")},
                            },
                            "prompt_ref": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": 128,
                            },
                            "event_ref": {
                                "type": "string",
                                "minLength": 1,
                            },
                        },
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    strict=False,
                    side_effect=CapabilitySideEffect.READ,
                    allowed_control_modes=(ControlMode.PROJECT,),
                ),
                handler=_CognitionContextDiagnosticHandler(
                    prompt_inspection=self._prompt_inspection,
                    system_event_access=self._system_event_access,
                ),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.prompt.inspect",
                    llm_name="beichen_prompt_inspect",
                    description="查看当前模型调用的提示词快照。",
                    input_schema={
                        "type": "object",
                        "properties": {
                            "kind": {
                                "type": "string",
                                "enum": ["full", "order", "module"],
                            },
                            "module_id": {
                                "type": "string",
                                "enum": [item.value for item in PromptModuleId],
                            },
                        },
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    strict=False,
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                    allowed_control_modes=project_and_workspace,
                ),
                handler=_PromptInspectHandler(self._prompt_inspection),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.trace.inspect",
                    llm_name="beichen_trace_inspect",
                    description="查看当前任务的简要业务诊断。",
                    input_schema={
                        "type": "object",
                        "properties": {
                            "limit": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 100,
                            },
                        },
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    strict=False,
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                    allowed_control_modes=project_and_workspace,
                ),
                handler=_TraceInspectHandler(self._trace_repository),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.health.check",
                    llm_name="beichen_health_check",
                    description=(
                        "读取脱敏组件健康状态及计数。counts.active/queued/waiting 统计 Run，responses_pending 统计回复，components 统计组件。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {},
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    strict=False,
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                    allowed_control_modes=project_and_workspace,
                ),
                handler=_HealthHandler(self._health_provider),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.personality.get",
                    llm_name="beichen_personality_get",
                    description=(
                        "读取完整主人格及已有工作状态的 mode_id、title、prompt，用于起草人格或指定工作状态提案；不会修改或切换状态。"
                    ),
                    input_schema={
                        "type": "object",
                        "properties": {},
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    strict=False,
                    foundational=True,
                    side_effect=CapabilitySideEffect.READ,
                    allowed_control_modes=project_and_workspace,
                ),
                handler=_PersonalityGetHandler(self._persona_store),
            ),
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id="beichen.module.reload",
                    llm_name="beichen_reload_module",
                    canonical_action_ref="system.maintenance",
                    description="重新加载能力或提示词配置；不重新加载 Python 代码。",
                    input_schema={
                        "type": "object",
                        "properties": {
                            "module_name": {
                                "type": "string",
                                "enum": [
                                    "capabilities",
                                    "prompting",
                                    "xingshi_graph",
                                    "external_adapters",
                                    "scheduler",
                                    "all",
                                ],
                            }
                        },
                        "required": ["module_name"],
                        "additionalProperties": False,
                    },
                    output_schema=object_output,
                    strict=False,
                    foundational=True,
                    side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                    allowed_control_modes=project_and_workspace,
                ),
                handler=_ReloadHandler(
                    self._capability_reload,
                    self._prompt_reload,
                ),
            ),
        )
        return tuple(
            registration
            for registration in registrations
            if registration.definition.capability_id
            not in self._disabled_capability_ids
        )
