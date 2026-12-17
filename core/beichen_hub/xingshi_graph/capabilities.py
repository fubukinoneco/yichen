from __future__ import annotations

import hashlib
import json
from collections.abc import Callable
from typing import Any, Protocol

from core.web_search.research_policy import (
    SEARCH_FETCH_LIMIT,
    SEARCH_STRATEGY_GUIDANCE,
    SearchPageNotice,
    SearchPages,
)

from ..contracts import (
    CapabilityDefinition,
    CapabilitySideEffect,
    ControlMode,
)
from ..contracts.capability import TOOL_RESULT_INLINE_MAX_BYTES
from ..errors import (
    HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
    HubRuntimeError,
)
from ..capabilities.provider import (
    CapabilityRegistration,
    ToolExecutionContext,
)
from .design_store import XingshiDesignWorkspace


_SYSTEM_EVENTS_DEFAULT_LIMIT = 10
_SYSTEM_EVENTS_MAX_LIMIT = 20
_SYSTEM_EVENTS_DEFAULT_BYTES = 24_576
_SYSTEM_EVENT_SUMMARY_MAX_BYTES = 512
_SYSTEM_EVENT_READ_DEFAULT_BYTES = 16_384
# The selected channel may wait 30s for a permit, run for 60s, and finish
# an in-flight synchronous read on its 60s socket timeout before returning an error.
_NETWORK_SEARCH_TIMEOUT_SECONDS = 155.0
_DEFAULT_FORMAL_BUSINESS_TABLE_NAMES = frozenset(
    {
        "formal_memory_records",
        "event_records",
        "cognition_records",
        "cognition_revision_ledger",
        "cognition_fast_map",
        "temporary_knowledge_records",
        "relationship_records",
        "relationship_person_edges",
        "relationship_account_bindings",
        "social_organizations",
        "social_organization_memberships",
        "weekly_journals",
        "monthly_journals",
        "yearly_journals",
    }
)
_GOVERNED_FORMAL_MUTATION_CAPABILITY_IDS = frozenset(
    {
        "xsy.table.create_draft",
        "xsy.table.apply_declaration",
        "xsy.table.insert",
        "xsy.table.update",
        "xsy.table.delete",
        "xsy.yanxian.upsert_node",
        "xsy.yanxian.connect",
        "xsy.yanxian.publish",
    }
)


class SystemEventAccess(Protocol):
    def query_system_events(
        self, *, limit: int = 20, cursor: str | None = None,
        filters: dict[str, str] | None = None, after_event_ref: str | None = None,
    ) -> dict[str, Any]: ...

    def read_system_event(self, event_ref: str) -> dict[str, Any]: ...


class _Handler:
    def __init__(
        self,
        callback: Callable[[dict[str, Any], ToolExecutionContext], Any],
    ) -> None:
        self._callback = callback

    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        return self._callback(arguments, context)


def _model_search_output(page: dict[str, Any]) -> dict[str, Any]:
    pagination = page["pagination"]
    rows = page["rows"]
    output = {
        **page["metadata"],
        "success": bool(pagination["total_results"]),
        "result_count": pagination["total_results"],
        "top_5": rows,
        "pagination": pagination,
    }

    def encoded_size(value: Any) -> int:
        return len(json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))

    if encoded_size(output) > TOOL_RESULT_INLINE_MAX_BYTES:
        # Preserve structured pagination, titles and snippets. Never shorten a URL into a new target.
        links = (row for row in rows if isinstance(row.get("href"), str))
        for row in sorted(links, key=lambda item: encoded_size(item["href"]), reverse=True):
            row.update(href=None, url_omitted=True)
            if encoded_size(output) <= TOOL_RESULT_INLINE_MAX_BYTES:
                break
    return output


class XingshiCapabilityProvider:
    provider_id = "xingshi.graph"

    def __init__(
        self,
        workspace: XingshiDesignWorkspace,
        system_event_access: SystemEventAccess | None = None,
        workspace_availability_provider: Callable[[], bool] | None = None,
        search_provider: Callable[..., dict[str, Any]] | None = None,
    ) -> None:
        self._workspace = workspace
        self._search_provider = search_provider
        self._search_pages = SearchPages()
        self._system_event_access = system_event_access
        self._workspace_availability_provider = workspace_availability_provider

    def load(self) -> tuple[CapabilityRegistration, ...]:
        registrations = (
            self._cap(
                "xsy.system_events.latest",
                "xsy_system_events_latest",
                (
                    "查询系统诊断日志，不是交互记忆。回忆对话、任务反馈先用 xingshi_query；"
                    "定位执行或投递故障时，从记忆取得 run_id/event_id/task_id 后用 filters 精确筛选，"
                    "不要把正常 info 日志当作故障。首次查询固定日志上界，按 next_cursor 向旧记录续读，"
                    "不要自行计算页码；查询产生的新日志不会混入。空 records 但 next_cursor 非空表示扫描未结束。"
                    "需要追新时明确开始无 cursor 的新查询，"
                    "可传 after_event_ref=上次 snapshot_end_ref 仅读日志排列中锚点之后的部分；"
                    "要包含回填的旧日期日志则不传 after_event_ref。单条详情用 xsy_system_event_read。"
                ),
                {
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": _SYSTEM_EVENTS_MAX_LIMIT,
                    },
                    "cursor": {
                        "type": "string", "minLength": 1, "maxLength": 8192,
                        "description": "原样使用 next_cursor；首次查询省略。",
                    },
                    "filters": {
                        "type": "object", "additionalProperties": False,
                        "description": "精确匹配关联 ID 或事件字段；续页可省略，沿用游标中的筛选。",
                        "properties": {key: {"type": "string", "minLength": 1, "maxLength": 256}
                                       for key in ("run_id", "event_id", "invocation_id", "tool_call_id",
                                                   "task_id", "trace_record_id", "name", "severity", "source_component")},
                    },
                    "after_event_ref": {
                        "type": "string", "minLength": 81, "maxLength": 85,
                        "description": "仅显式追新时使用，不包含此事件；过期或不存在会明确报错。",
                    },
                },
                self._system_events_latest,
                strict=False,
            ),
            self._cap(
                "xsy.system_events.read",
                "xsy_system_event_read",
                (
                    "精读近期事件列表中选定的一条系统事件业务诊断摘要。"
                ),
                {
                    "event_ref": {
                        "type": "string",
                        "minLength": 81,
                        "maxLength": 85,
                    },
                },
                self._system_event_read,
                required=("event_ref",),
                strict=False,
            ),
            self._cap(
                "xsy.network.search",
                "xsy_network_search",
                (
                    "执行常规网络搜索，检索公开网页资料与来源，也可用于星识索引。"
                    "渠道由北辰搜索设置决定，不传 provider、端点或 Key；"
                    "DeepSeek 搜索词最多128个Unicode字符。普通搜索与宿主浏览器按任务场景选择，"
                    "阅读、操作真实网页或搜索难以快速满足目标时可用浏览器，不设机械先后顺序。"
                    "无结果和失败如实返回，不自动换渠道、开浏览器或伪造证据。"
                    "backend/search_source只说明本次来源；local_no_api不表示未配置其他渠道或凭据。"
                    "新查传 query（可选 limit）；续页只传 pagination 中的 snapshot_id 和下一页 page，"
                    "只读同一快照，不再请求渠道。top_5 只含本页；url_omitted 表示链接过长未交付，不要猜补。\n"
                    f"{SEARCH_STRATEGY_GUIDANCE}"
                ),
                {
                    "query": {"type": "string", "minLength": 1, "maxLength": 512},
                    "limit": {"type": "integer", "minimum": 1, "maximum": SEARCH_FETCH_LIMIT},
                    "snapshot_id": {"type": "string", "minLength": 1, "maxLength": 128},
                    "page": {"type": "integer", "minimum": 2},
                    "after_miss": {
                        "type": "string", "minLength": 1, "maxLength": 128,
                        "description": "判断前次未命中、需要更换检索方案时，与新 query 一起传前次 snapshot_id。",
                    },
                },
                self._network_search,
                strict=False,
                timeout_seconds=_NETWORK_SEARCH_TIMEOUT_SECONDS,
            ),
            self._cap(
                "xsy.text.segment",
                "xsy_text_segment",
                "创建带来源锚点且有长度上限的 UTF-8 文本片段。",
                {
                    "source_ref": {"type": "string", "minLength": 1, "maxLength": 1024},
                    "offset_bytes": {"type": "integer", "minimum": 0},
                    "text": {"type": "string", "minLength": 1, "maxLength": 4096},
                },
                self._text_segment,
                required=("source_ref", "offset_bytes", "text"),
            ),
            self._cap(
                "xsy.table.list",
                "xsy_table_list",
                "列出星识表声明及权限。",
                {},
                self._table_list,
            ),
            self._cap(
                "xsy.table.declaration",
                "xsy_table_declaration",
                "读取一项星识表声明。",
                {
                    "table_name": {"type": "string"},
                },
                self._table_declaration,
                required=("table_name",),
            ),
            self._cap(
                "xsy.table.query",
                "xsy_table_query",
                (
                    "查询非正式用户表的简要记录摘要，再按需精读。默认正式业务表须使用各自专用的有界工具。"
                ),
                {
                    "table_name": {"type": "string"},
                    "contains_text": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200},
                },
                self._table_query,
                required=("table_name",),
                strict=False,
            ),
            self._cap(
                "xsy.table.read",
                "xsy_table_read",
                (
                    "读取非正式用户表的一条记录；默认正式业务记录须用各自专用的有界工具。"
                ),
                {"record_id": {"type": "string"}},
                self._table_read,
                required=("record_id",),
            ),
            self._cap(
                "xsy.table.copy_ref",
                "xsy_table_copy_ref",
                "为一条星识表记录生成标准引用。",
                {"record_id": {"type": "string"}},
                self._table_copy_ref,
                required=("record_id",),
            ),
            self._cap(
                "xsy.table.create_draft",
                "xsy_table_create_draft",
                "创建或更新星识表声明草稿。",
                {"declaration": {"type": "object"}},
                self._table_create_draft,
                required=("declaration",),
                side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                strict=False,
            ),
            self._cap(
                "xsy.table.apply_declaration",
                "xsy_table_apply_declaration",
                "应用已确认的星识表声明。",
                {"declaration": {"type": "object"}},
                self._table_create_draft,
                required=("declaration",),
                side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                strict=False,
            ),
            self._cap(
                "xsy.table.insert",
                "xsy_table_insert",
                "向星识表插入一条记录。",
                {
                    "table_name": {"type": "string"},
                    "summary": {"type": "string"},
                    "content": {"type": "object"},
                    "source_ref": {"type": "string"},
                },
                self._table_insert,
                required=("table_name", "summary", "content"),
                side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                strict=False,
            ),
            self._cap(
                "xsy.table.update",
                "xsy_table_update",
                "更新星识表的一条记录。",
                {
                    "record_id": {"type": "string"},
                    "summary": {"type": "string"},
                    "content": {"type": "object"},
                },
                self._table_update,
                required=("record_id",),
                side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                strict=False,
            ),
            self._cap(
                "xsy.table.delete",
                "xsy_table_delete",
                "删除星识表的一条记录。",
                {"record_id": {"type": "string"}},
                self._table_delete,
                required=("record_id",),
                side_effect=CapabilitySideEffect.ADMINISTRATIVE,
            ),
            self._cap(
                "xsy.doc.list",
                "xsy_doc_list",
                "列出星识文档与手册。",
                {},
                self._doc_list,
            ),
            self._cap(
                "xsy.doc.read",
                "xsy_doc_read",
                "读取一份星识文档。",
                {"doc_id": {"type": "string"}},
                self._doc_read,
                required=("doc_id",),
            ),
            self._cap(
                "xsy.yanxian.snapshot",
                "xsy_yanxian_snapshot",
                "读取衍线图工作区快照。",
                {},
                self._yanxian_snapshot,
            ),
            self._cap(
                "xsy.yanxian.upsert_node",
                "xsy_yanxian_upsert_node",
                "在衍线图草稿中创建或更新节点。",
                {
                    "draft_id": {"type": "string"},
                    "node": {"type": "object"},
                },
                self._yanxian_upsert_node,
                required=("draft_id", "node"),
                side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                strict=False,
            ),
            self._cap(
                "xsy.yanxian.connect",
                "xsy_yanxian_connect",
                "连接两个已声明的衍线节点端口。",
                {
                    "draft_id": {"type": "string"},
                    "edge": {"type": "object"},
                },
                self._yanxian_connect,
                required=("draft_id", "edge"),
                side_effect=CapabilitySideEffect.ADMINISTRATIVE,
                strict=False,
            ),
            self._cap(
                "xsy.yanxian.validate",
                "xsy_yanxian_validate",
                "校验一份衍线图草稿。",
                {"draft_id": {"type": "string"}},
                self._yanxian_validate,
                required=("draft_id",),
            ),
            self._cap(
                "xsy.yanxian.publish",
                "xsy_yanxian_publish",
                "发布已验证的衍线图草稿，供后续脚本绑定。",
                {"draft_id": {"type": "string"}},
                self._yanxian_publish,
                required=("draft_id",),
                side_effect=CapabilitySideEffect.ADMINISTRATIVE,
            ),
        )
        available = True
        if self._workspace_availability_provider is not None:
            try:
                available = bool(self._workspace_availability_provider())
            except Exception:
                available = False
        non_workspace_capabilities = {
            "xsy.system_events.latest",
            "xsy.system_events.read",
            "xsy.network.search",
            "xsy.text.segment",
        }
        return tuple(
            registration
            for registration in registrations
            if registration.definition.capability_id
            not in _GOVERNED_FORMAL_MUTATION_CAPABILITY_IDS
            and (
                available
                or registration.definition.capability_id
                in non_workspace_capabilities
            )
        )

    def _cap(
        self,
        capability_id: str,
        llm_name: str,
        description: str,
        properties: dict[str, Any],
        callback: Callable[[dict[str, Any], ToolExecutionContext], Any],
        *,
        required: tuple[str, ...] = (),
        side_effect: CapabilitySideEffect = CapabilitySideEffect.READ,
        strict: bool = True,
        timeout_seconds: float | None = None,
    ) -> CapabilityRegistration:
        return CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=capability_id,
                llm_name=llm_name,
                description=description,
                input_schema={
                    "type": "object",
                    "properties": properties,
                    "required": list(required),
                    "additionalProperties": False,
                },
                output_schema={"type": "object"},
                strict=strict,
                foundational=True,
                side_effect=side_effect,
                timeout_seconds=timeout_seconds,
                allowed_control_modes=(ControlMode.WORKSPACE, ControlMode.PROJECT),
            ),
            handler=_Handler(callback),
        )

    def _network_search(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        thread = context.logical_work_thread
        scope = (
            context.run_id, context.runtime_generation, context.source.adapter, context.source.instance_id,
            context.session.session_id, thread.thread_id if thread is not None else None,
            thread.generation if thread is not None else None,
        )
        try:
            if arguments.keys() == {"snapshot_id", "page"}:
                page = self._search_pages.read(scope, arguments["snapshot_id"], arguments["page"])
            elif "query" in arguments and arguments.keys() <= {"query", "limit", "after_miss"}:
                if self._search_provider is None:
                    raise HubRuntimeError("hub.search.unavailable", "未配置北辰搜索渠道。")
                attempt = self._search_pages.begin(scope, after_miss=arguments.get("after_miss"))
                result = self._search_provider(query=arguments["query"], limit=arguments.get("limit", SEARCH_FETCH_LIMIT))
                page = self._search_pages.first(
                    scope, result["_full_results"], attempt=attempt,
                    metadata={key: result[key] for key in (
                        "query", "backend", "search_source", "is_mock", "warning", "truncated",
                    ) if key in result},
                )
            else:
                raise HubRuntimeError(
                    "hub.search.arguments_invalid", "新查只传 query、可选的 limit 和 after_miss；续页只传 snapshot_id 和 page。",
                )
        except SearchPageNotice as exc:
            raise HubRuntimeError(f"hub.{exc.code}", exc.feedback) from None
        return _model_search_output(page)

    def _text_segment(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        text = str(arguments["text"])
        if not text:
            raise ValueError("Text segment cannot be empty.")
        offset = int(arguments["offset_bytes"])
        byte_length = len(text.encode("utf-8"))
        return {
            "success": True,
            "segment": {
                "source_ref": str(arguments["source_ref"]),
                "start_offset_bytes": offset,
                "end_offset_bytes": offset + byte_length,
                "text": text,
                "character_count": len(text),
                "line_count": text.count("\n") + 1,
            },
        }

    def _require_system_event_access(self) -> SystemEventAccess:
        if self._system_event_access is None:
            raise RuntimeError("Xingshi system event access is not configured.")
        return self._system_event_access

    def _system_events_latest(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        limit = _bounded_integer_argument(
            arguments,
            "limit",
            default=_SYSTEM_EVENTS_DEFAULT_LIMIT,
            minimum=1,
            maximum=_SYSTEM_EVENTS_MAX_LIMIT,
        )
        page = self._require_system_event_access().query_system_events(
            limit=limit, cursor=arguments.get("cursor"),
            filters=arguments.get("filters"), after_event_ref=arguments.get("after_event_ref"),
        )
        records: list[dict[str, Any]] = []
        summary_truncated = False
        for source in page["records"]:
            projected, truncated = _system_event_summary(source)
            if _canonical_json_bytes(projected) > 768:
                projected.pop("summary", None)
                truncated = True
            if _canonical_json_bytes(projected) > 768:
                projected = _system_event_minimal_summary(source)
            records.append(projected)
            summary_truncated = summary_truncated or truncated
        result = {
            **page,
            "records": records,
            "truncated": summary_truncated or page["next_cursor"] is not None,
        }
        # Keep every consumed record's reference even when the envelope is large.
        while _canonical_json_bytes(result) > _SYSTEM_EVENTS_DEFAULT_BYTES:
            candidates = [i for i, row in enumerate(records) if len(row) > 1]
            if not candidates:
                raise ValueError("system event query metadata exceeds the output limit")
            index = max(candidates, key=lambda i: _canonical_json_bytes(records[i]))
            records[index] = _system_event_minimal_summary(records[index])
            result["truncated"] = True
        return result

    def _system_event_read(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        event_ref = str(arguments["event_ref"])
        record = self._require_system_event_access().read_system_event(event_ref)
        projected, _ = _system_event_summary(
            record,
            summary_bytes=_SYSTEM_EVENT_READ_DEFAULT_BYTES,
        )
        return {"event": projected}

    def _table_list(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> Any:
        del arguments, context
        return {
            "tables": [
                _table_summary(item.model_dump(mode="json"))
                for item in self._workspace.list_tables()
            ]
        }

    def _table_declaration(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        return {
            "table": _table_declaration_projection(
                self._workspace.get_table(
                    str(arguments["table_name"])
                ).model_dump(mode="json")
            )
        }

    def _table_query(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        table_name = str(arguments["table_name"])
        self._reject_formal_table_access(
            table_name,
            operation="query",
        )
        return {
            "records": [
                _table_record_summary(item.model_dump(mode="json"))
                for item in self._workspace.query_records(
                    table_name,
                    contains_text=arguments.get("contains_text"),
                    limit=int(arguments.get("limit", 50)),
                )
            ]
        }

    def _table_read(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        record_id = str(arguments["record_id"])
        self._reject_formal_table_access(
            self._workspace.record_table_name(record_id),
            operation="read",
        )
        return {
            "record": _table_record_projection(
                self._workspace.read_record(record_id).model_dump(mode="json")
            )
        }

    def _table_copy_ref(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        record_id = str(arguments["record_id"])
        self._reject_formal_table_access(
            self._workspace.record_table_name(record_id),
            operation="copy_ref",
        )
        return self._workspace.copy_record_ref(record_id)

    def _table_create_draft(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        declaration = dict(arguments["declaration"])
        self._reject_formal_table_access(
            str(declaration.get("table_name") or ""),
            operation="change_declaration",
        )
        return {
            "table": _table_declaration_projection(
                self._workspace.upsert_table(declaration).model_dump(mode="json")
            )
        }

    def _table_insert(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        table_name = str(arguments["table_name"])
        self._reject_formal_table_access(
            table_name,
            operation="insert",
        )
        return {
            "record": _table_record_projection(
                self._workspace.insert_record(
                    table_name=table_name,
                    summary=str(arguments["summary"]),
                    content=dict(arguments["content"]),
                    source_ref=(
                        str(arguments["source_ref"])
                        if arguments.get("source_ref") is not None
                        else None
                    ),
                    require_llm_edit=True,
                ).model_dump(mode="json")
            )
        }

    def _table_update(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        record_id = str(arguments["record_id"])
        self._reject_formal_table_access(
            self._workspace.record_table_name(record_id),
            operation="update",
        )
        content = arguments.get("content")
        return {
            "record": _table_record_projection(
                self._workspace.update_record(
                    record_id=record_id,
                    summary=(
                        str(arguments["summary"])
                        if arguments.get("summary") is not None
                        else None
                    ),
                    content=dict(content) if isinstance(content, dict) else None,
                    require_llm_edit=True,
                ).model_dump(mode="json")
            )
        }

    def _table_delete(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        record_id = str(arguments["record_id"])
        self._reject_formal_table_access(
            self._workspace.record_table_name(record_id),
            operation="delete",
        )
        removed = self._workspace.delete_record(
            record_id,
            require_llm_edit=True,
        )
        return {
            "status": "deleted",
            "record": _table_record_summary(removed.model_dump(mode="json")),
        }

    @staticmethod
    def _reject_formal_table_access(
        table_name: str,
        *,
        operation: str,
    ) -> None:
        if table_name not in _DEFAULT_FORMAL_BUSINESS_TABLE_NAMES:
            return
        dedicated_tool = (
            "xingshi_query/xingshi_get_record/"
            "xingshi_get_cognition/xingshi_audit_cognition"
        )
        raise HubRuntimeError(
            HUB_XINGSHI_DESIGN_WORKSPACE_DENIED,
            (
                f"Generic table {operation} is denied for the protected "
                f"runtime table {table_name}; use {dedicated_tool}."
            ),
            details={
                "table_name": table_name,
                "operation": operation,
                "dedicated_tool": dedicated_tool,
            },
        )

    def _doc_list(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> Any:
        del arguments, context
        return {
            "documents": [
                _document_summary(item.model_dump(mode="json"))
                for item in self._workspace.list_documents()
            ]
        }

    def _doc_read(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        return {
            "document": _document_projection(
                self._workspace.get_document(
                    str(arguments["doc_id"])
                ).model_dump(mode="json")
            )
        }

    def _yanxian_snapshot(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del arguments, context
        snapshot = self._workspace.snapshot()
        state = snapshot.get("state")
        published = state.get("published_graphs", []) if isinstance(state, dict) else []
        return {
            "draft": _yanxian_draft_projection(snapshot.get("selected_draft")),
            "published_graphs": [
                _yanxian_published_summary(item)
                for item in published
                if isinstance(item, dict)
            ],
            "node_types": [
                _pick_present(item, "node_type", "name", "description")
                for item in snapshot.get("node_catalog", [])
                if isinstance(item, dict)
            ],
        }

    def _yanxian_upsert_node(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        return {
            "draft": _yanxian_draft_projection(
                self._workspace.upsert_node(
                    str(arguments["draft_id"]),
                    dict(arguments["node"]),
                ).model_dump(mode="json")
            )
        }

    def _yanxian_connect(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        return {
            "draft": _yanxian_draft_projection(
                self._workspace.connect_edge(
                    str(arguments["draft_id"]),
                    dict(arguments["edge"]),
                ).model_dump(mode="json")
            )
        }

    def _yanxian_validate(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        return {
            "validation": _pick_present(
                self._workspace.validate_draft(
                    str(arguments["draft_id"])
                ).model_dump(mode="json"),
                "valid",
                "errors",
                "warnings",
            )
        }

    def _yanxian_publish(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any:
        del context
        return {
            "published_graph": _yanxian_published_summary(
                self._workspace.publish_draft(
                    str(arguments["draft_id"])
                ).model_dump(mode="json")
            )
        }


def _pick_present(source: dict[str, Any], *keys: str) -> dict[str, Any]:
    return {key: source[key] for key in keys if source.get(key) is not None}


def _table_summary(source: dict[str, Any]) -> dict[str, Any]:
    return _pick_present(
        source,
        "table_name",
        "display_name",
        "purpose",
        "data_nature",
        "logical_views",
        "is_evidence_layer",
        "llm_query_enabled",
        "llm_edit_enabled",
        "user_edit_enabled",
    )


def _table_declaration_projection(source: dict[str, Any]) -> dict[str, Any]:
    return {
        **_table_summary(source),
        **_pick_present(
            source,
            "query_modes",
            "write_modes",
            "linked_tools",
            "linked_graphs",
            "recommended_fields",
            "notes",
        ),
    }


def _document_summary(source: dict[str, Any]) -> dict[str, Any]:
    return _pick_present(
        source,
        "doc_id",
        "title",
        "doc_format",
        "purpose",
        "logical_views",
        "llm_read_enabled",
        "llm_edit_enabled",
        "requires_user_confirmation",
        "linked_graphs",
    )


def _document_projection(source: dict[str, Any]) -> dict[str, Any]:
    return {
        **_document_summary(source),
        **_pick_present(source, "content"),
    }


def _table_record_summary(source: dict[str, Any]) -> dict[str, Any]:
    return _pick_present(
        source,
        "record_id",
        "table_name",
        "summary",
        "source_ref",
    )


def _table_record_projection(source: dict[str, Any]) -> dict[str, Any]:
    return {
        **_table_record_summary(source),
        **_pick_present(source, "content"),
    }


def _yanxian_port_projection(source: dict[str, Any]) -> dict[str, Any]:
    return _pick_present(
        source,
        "port_id",
        "name",
        "direction",
        "data_type",
        "required",
        "allow_multiple",
        "default_value",
        "description",
    )


def _yanxian_parameter_projection(source: dict[str, Any]) -> dict[str, Any]:
    return _pick_present(
        source,
        "param_id",
        "name",
        "control",
        "required",
        "default_value",
        "current_value",
        "options",
        "description",
    )


def _yanxian_node_projection(source: dict[str, Any]) -> dict[str, Any]:
    return {
        **_pick_present(
            source,
            "node_id",
            "node_type",
            "title",
            "description",
            "target_table",
            "target_document",
            "callable_tools",
            "failure_policy",
        ),
        "input_ports": [
            _yanxian_port_projection(item)
            for item in source.get("input_ports", [])
            if isinstance(item, dict)
        ],
        "output_ports": [
            _yanxian_port_projection(item)
            for item in source.get("output_ports", [])
            if isinstance(item, dict)
        ],
        "parameters": [
            _yanxian_parameter_projection(item)
            for item in source.get("parameters", [])
            if isinstance(item, dict)
        ],
    }


def _yanxian_edge_projection(source: dict[str, Any]) -> dict[str, Any]:
    return _pick_present(
        source,
        "edge_id",
        "from_node",
        "from_port",
        "to_node",
        "to_port",
        "data_type",
        "label",
        "condition",
        "allow_multicast",
        "allow_merge",
        "merge_strategy",
        "build_status",
    )


def _yanxian_annotation_projection(source: dict[str, Any]) -> dict[str, Any]:
    return _pick_present(
        source,
        "annotation_id",
        "title",
        "text",
        "included_nodes",
        "included_tables",
        "included_text_boxes",
    )


def _yanxian_view_projection(source: dict[str, Any]) -> dict[str, Any]:
    return _pick_present(
        source,
        "view_id",
        "name",
        "description",
        "included_tables",
        "included_documents",
        "included_nodes",
        "included_edges",
        "user_notes",
    )


def _yanxian_draft_projection(source: Any) -> dict[str, Any] | None:
    if not isinstance(source, dict):
        return None
    return {
        **_pick_present(
            source,
            "draft_id",
            "title",
            "purpose",
            "status",
            "max_loop_count",
            "notes",
        ),
        "nodes": [
            _yanxian_node_projection(item)
            for item in source.get("nodes", [])
            if isinstance(item, dict)
        ],
        "edges": [
            _yanxian_edge_projection(item)
            for item in source.get("edges", [])
            if isinstance(item, dict)
        ],
        "annotations": [
            _yanxian_annotation_projection(item)
            for item in source.get("annotations", [])
            if isinstance(item, dict)
        ],
        "view_groups": [
            _yanxian_view_projection(item)
            for item in source.get("view_groups", [])
            if isinstance(item, dict)
        ],
    }


def _yanxian_published_summary(source: dict[str, Any]) -> dict[str, Any]:
    return _pick_present(
        source,
        "graph_id",
        "source_draft_id",
        "title",
        "enabled",
        "trigger_conditions",
    )


def _bounded_integer_argument(
    arguments: dict[str, Any],
    name: str,
    *,
    default: int,
    minimum: int,
    maximum: int | None = None,
) -> int:
    raw_value = arguments.get(name, default)
    if isinstance(raw_value, bool) or not isinstance(raw_value, int):
        raise ValueError(f"{name} must be an integer")
    if raw_value < minimum or (maximum is not None and raw_value > maximum):
        raise ValueError(f"{name} is outside the supported range")
    return raw_value


def _utf8_prefix(value: str, max_bytes: int) -> tuple[str, bool]:
    encoded = value.encode("utf-8")
    if len(encoded) <= max_bytes:
        return value, False
    end = max(0, max_bytes)
    while end > 0 and not _is_utf8_boundary(encoded, end):
        end -= 1
    return encoded[:end].decode("utf-8"), True


def _system_event_summary(
    record: dict[str, Any],
    *,
    summary_bytes: int = _SYSTEM_EVENT_SUMMARY_MAX_BYTES,
) -> tuple[dict[str, Any], bool]:
    projected = _system_event_minimal_summary(record)
    truncated = False
    for source_key, public_key in (
        ("category", "category"),
        ("name", "name"),
        ("severity", "severity"),
        ("source_component", "component"),
        ("record_kind", "kind"),
        ("timestamp", "occurred_at"),
        ("run_id", "run_id"),
        ("event_id", "event_id"),
        ("invocation_id", "invocation_id"),
        ("tool_call_id", "tool_call_id"),
        ("task_id", "task_id"),
        ("trace_record_id", "trace_record_id"),
    ):
        value = record.get(source_key)
        if value is None or isinstance(value, (dict, list)):
            continue
        text, clipped = _utf8_prefix(str(value), 256)
        projected[public_key] = text
        truncated = truncated or clipped

    summary_source = _system_event_summary_text(record)
    if summary_source:
        summary, clipped = _utf8_prefix(
            summary_source,
            summary_bytes,
        )
        projected["summary"] = summary
        truncated = truncated or clipped
    return projected, truncated


def _system_event_minimal_summary(record: dict[str, Any]) -> dict[str, Any]:
    event_ref = record.get("event_ref")
    if not isinstance(event_ref, str) or not event_ref:
        digest = hashlib.sha256(_canonical_json(record).encode("utf-8")).hexdigest()
        event_ref = f"beichen-system-event:{digest}"
    return {"event_ref": event_ref}


def _system_event_summary_text(record: dict[str, Any]) -> str:
    for key in ("message", "description", "text_content", "summary"):
        value = record.get(key)
        if isinstance(value, str) and value.strip():
            return value.strip()
    error = record.get("error")
    if isinstance(error, dict):
        code = error.get("code")
        message = error.get("message")
        if code or message:
            return ": ".join(str(value) for value in (code, message) if value)
    if isinstance(error, str) and error.strip():
        return error.strip()
    payload = record.get("payload")
    if isinstance(payload, dict):
        for key in ("message", "description", "error"):
            value = payload.get(key)
            if isinstance(value, str) and value.strip():
                return value.strip()
    detail = record.get("detail")
    if isinstance(detail, dict):
        return _canonical_json(detail)
    return ""


def _is_utf8_boundary(encoded: bytes, offset: int) -> bool:
    return (
        offset == 0
        or offset == len(encoded)
        or encoded[offset] & 0b1100_0000 != 0b1000_0000
    )


def _canonical_json(value: Any) -> str:
    return json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    )


def _canonical_json_bytes(value: Any) -> int:
    return len(_canonical_json(value).encode("utf-8"))
