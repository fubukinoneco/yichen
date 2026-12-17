"""Model-facing tools for the single Xingshi knowledge store."""

from __future__ import annotations

from collections.abc import Callable
from typing import Any

from ..capabilities.provider import CapabilityRegistration, ToolExecutionContext
from ..contracts import CapabilityDefinition, CapabilitySideEffect


def _object(properties: dict[str, Any], *required: str) -> dict[str, Any]:
    return {
        "type": "object",
        "properties": properties,
        "required": list(required),
        "additionalProperties": False,
    }


_SCOPES = ("temporary", "pending", "formal")
_ID = {"type": "string", "minLength": 1, "maxLength": 160}
_REVISION = {"type": "integer", "minimum": 1}
_TARGET = _object({"id": _ID, "revision": _REVISION}, "id", "revision")
FIELD_KEY_PATTERN = r"^[a-z][a-z0-9_]{0,63}$"
MAX_CUSTOM_FIELDS = 16
MAX_FIELD_VALUES = 64
MAX_FIELD_VALUE_BYTES = 512
_CUSTOM_FIELDS = {
    "type": "object", "description": "仅使用本任务学习口径中已配置的 key。每项独立，以字符串数组提交。",
    "maxProperties": MAX_CUSTOM_FIELDS, "propertyNames": {"pattern": FIELD_KEY_PATTERN},
    "additionalProperties": {
        "type": "array", "maxItems": MAX_FIELD_VALUES,
        "items": {"type": "string", "minLength": 1, "maxLength": MAX_FIELD_VALUE_BYTES},
    },
}
_ENTRY_FIELDS = {
    "title": {"type": "string", "minLength": 1, "maxLength": 2048},
    "content": {"type": "string", "minLength": 1, "maxLength": 65536},
    "tags": {"type": "array", "items": {"type": "string", "maxLength": 256}, "maxItems": 64},
}
_TOOLS = (
    (
        "list",
        "列出星识知识库条目。temporary 是与既有临时知识同一张表；pending 只列当前版本未内化的临时条目；"
        "formal 是正式知识条目，不是正式记忆。query 可按标题或标签查找。沿 next_offset 翻页，"
        "处理过的条目会移出 pending，逐批内化时从首屏再查。正文用 xingshi_knowledge_read 读取。",
        _object({
            "scope": {"enum": list(_SCOPES)},
            "query": {"type": "string"},
            "limit": {"type": "integer", "minimum": 1, "maximum": 50},
            "offset": {"type": "integer", "minimum": 0, "maximum": 2**32 - 1},
        }, "scope"),
        CapabilitySideEffect.READ,
    ),
    (
        "read",
        "按实际条目 id 读取正文。结果若有 next_offset，保留回执中的 revision，"
        "用 next_offset 作为 byte_offset 继续读取同一版直到返回 null。不要把正文外发。",
        _object({
            "scope": {"enum": list(_SCOPES)}, "id": _ID, "revision": _REVISION,
            "byte_offset": {"type": "integer", "minimum": 0},
        }, "scope", "id"),
        CapabilitySideEffect.READ,
    ),
    (
        "write",
        "登记一个标题、正文和标签组成的临时知识条目，scope 用 temporary。省略 target 则新建；"
        "更新传实际 id 和 revision，并给出更新后的完整内容。回执 related 是同表内的同名或共标签候选，"
        "不含刚写入的条目。先辨别关系再决定是否合并、更新或保留并列；相同标题或标签不是重复的证明。"
        "正式知识的内化由用户从知识库发起，不通过本工具写入。",
        _object({
            "scope": {"enum": ["temporary"]}, **_ENTRY_FIELDS, "target": _TARGET,
        }, "scope", "title", "content"),
        CapabilitySideEffect.WRITE,
    ),
    (
        "internalize",
        "将一个或多个已审阅的临时版本内化到一条正式知识。每条来源使用实际 id、revision；"
        "确有新知识时传 entry 新建，不抵触的增补或合并传已精读的正式 target 和整合后的 entry，"
        "已有目标完整覆盖知识时传 target 而不必改写。成功同时提交正式条目和临时版本处理标记；"
        "临时原文会保留。写入回执的 related 仅供后续判断，不要求自动合并。"
        "若版本已变化，读取当前待内化行和对应正式条目再判断，勿重放旧版本。",
        _object({
            "sources": {"type": "array", "items": _TARGET, "minItems": 1, "maxItems": 50},
            "target": _TARGET,
            "entry": _object(_ENTRY_FIELDS, "title", "content"),
        }, "sources"),
        CapabilitySideEffect.WRITE,
    ),
)


def knowledge_tool_specs(*, configurable_fields: bool = False):
    """Shared field contracts; the caller owns its execution authorization."""
    if not configurable_fields:
        return _TOOLS
    specs = []
    for operation, description, schema, effect in _TOOLS:
        properties = dict(schema["properties"])
        if operation == "write":
            properties["custom_fields"] = _CUSTOM_FIELDS
            description += " 附加字段按任务中的 key 提交，更新时省略不改的字段；tags 是既有旧字段，不代替附加字段。"
        elif operation == "internalize":
            properties["entry"] = _object({**_ENTRY_FIELDS, "custom_fields": _CUSTOM_FIELDS}, "title", "content")
            description += " entry.custom_fields 只提交按本次设置新增或修改的字段；其余既有字段由宿主保存。"
        elif operation == "read":
            properties["field_offset"] = {"type": "integer", "minimum": 0}
            description += " 若有 next_field_offset，用同一条目的 id、revision 和 field_offset 单独翻阅附加字段；不要同时传 byte_offset。"
        specs.append((operation, description, _object(properties, *schema["required"]), effect))
    return tuple(specs)


class _KnowledgeHandler:
    def __init__(self, operation: str, invoke: Callable[..., dict[str, Any]]) -> None:
        self._operation = operation
        self._invoke = invoke

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> dict[str, Any]:
        return self._invoke(self._operation, arguments, context)


class XingshiKnowledgeCapabilityProvider:
    provider_id = "xingshi_knowledge"

    def __init__(
        self,
        invoke: Callable[[str, dict[str, Any], ToolExecutionContext], dict[str, Any]],
        *,
        configurable_fields: bool = False,
    ) -> None:
        self._invoke = invoke
        self._configurable_fields = configurable_fields

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return tuple(
            CapabilityRegistration(
                definition=CapabilityDefinition(
                    capability_id=f"beichen.xingshi.knowledge.{operation}",
                    llm_name=f"xingshi_knowledge_{operation}",
                    description=description,
                    input_schema=input_schema,
                    output_schema={"type": "object"},
                    side_effect=side_effect,
                ),
                handler=_KnowledgeHandler(operation, self._invoke),
            )
            for operation, description, input_schema, side_effect in knowledge_tool_specs(
                configurable_fields=self._configurable_fields)
        )
