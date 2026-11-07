"""Public chart contracts shared by the fixed tools and their design ability."""

from __future__ import annotations

from typing import Any

from core.shared.data_chart_contracts import DOCUMENT_TYPES, document_data_schemas, render_input_schema


CHART_TYPES = (
    "architecture", "workflow", "sequence", "dataflow", "lifecycle", "erd", "class",
    "tree", "timeline", "waterfall", "mindmap", "line", "bar", "pie",
)
SUPPORTED_TYPES = CHART_TYPES + DOCUMENT_TYPES
_RESERVED_ID = "^(con|prn|aux|nul|com[1-9]|lpt[1-9])$"


def _identifier(length: int = 64) -> dict[str, Any]:
    return {
        "type": "string", "pattern": f"^[a-z][a-z0-9_-]{{0,{length - 1}}}$",
        "not": {"pattern": _RESERVED_ID},
    }


def _text(limit: int = 8000, description: str | None = None) -> dict[str, Any]:
    value: dict[str, Any] = {"type": "string", "minLength": 1, "maxLength": limit, "pattern": "\\S"}
    if description:
        value["description"] = description
    return value


def _object(properties: dict[str, Any], required: list[str], *, extra: bool = False) -> dict[str, Any]:
    return {"type": "object", "properties": properties, "required": required, "additionalProperties": extra}


def _array(items: dict[str, Any], minimum: int = 1, maximum: int = 150) -> dict[str, Any]:
    return {"type": "array", "items": items, "minItems": minimum, "maxItems": maximum}


def _caption_fields() -> dict[str, Any]:
    return {
        "title": _text(180), "prototype": _text(4000),
        "purpose": _text(4000), "limits": _text(4000),
    }


def design_input_schema() -> dict[str, Any]:
    branch = {"enum": [f"{kind}.general.v2" for kind in SUPPORTED_TYPES], "description": "导航首列 branch 的完整叶子 ID，例如 bar.general.v2；不是图实例 id。"}
    roles = {"object": _text(), "angle": _text(), "purpose": _text(4000)}
    selection_item = _object({
        "id": {**_identifier(), "description": "自定本图实例 ID，例如 sales_bar；不含点，不是 branch。"},
        "branch": branch, **roles,
    }, ["id", "branch"])
    selection_item['allOf'] = [{'if': {'properties': {'branch': {'enum': [f'{kind}.general.v2' for kind in DOCUMENT_TYPES]}}},
                              'then': {'propertyNames': {'enum': ['id', 'branch']}}}]
    registration = _object({
        "id": _identifier(), "branch": branch, "type": {"enum": list(CHART_TYPES)},
        **_caption_fields(), **{key: _text() for key in ("note_id", "audience", "question", "object", "angle", "source")},
        "note_version": {"type": "integer", "minimum": 1},
        "semantics": {"type": "object", "additionalProperties": _text(), "description": "只回答 select 返回的所选表单 semanticFields。"},
        "data": {"type": "object", "description": "遵循 select 返回的所选 dataContract；不提供代码。"},
    }, ["id", "title", "note_id", "note_version", "audience", "question", "prototype", "source", "limits", "semantics", "data"], extra=True)
    registration["description"] = "每个所选实例一项。branch/type 自动继承；object/angle/purpose 已在 select 填写时沿用，可省略，重填必须逐字一致；未选角色须在此填写。"
    registration['properties']['branch'] = {'enum': [f'{kind}.general.v2' for kind in CHART_TYPES]}
    document_registration = _object({
        'id': _identifier(), 'branch': {'enum': [f'{kind}.general.v2' for kind in DOCUMENT_TYPES]},
        'type': {'enum': list(DOCUMENT_TYPES)}, 'data': {'anyOf': list(document_data_schemas().values())},
    }, ['id', 'data'])
    registration = {'oneOf': [registration, document_registration], 'description': '旧14图沿用原登记；text_custom/reading/table仅id/data，branch/type自动继承，不填note或论证字段。'}
    request = _object({
        "action": {"enum": ["navigate", "select", "submit", "exit"]},
        "session": {**_identifier(), "description": "同一可信 Run 内三阶段沿用同一 session；新任务使用新 ID。"},
        "trigger": {"enum": ["teaching", "explicit_visual_request", "persistent_confusion"]},
        **{key: _text() for key in ("trigger_evidence", "need", "expected_gain", "confusion_evidence", "reason", "single_insufficient")},
        "prior_explanation_refs": _array(_text(), maximum=32),
        "selection": _array(selection_item, maximum=14),
        "pairwise": {**_array(_object({
            "ids": {**_array(_identifier(), minimum=2, maximum=2), "uniqueItems": True},
            "distinction": _text(),
        }, ["ids", "distinction"]), maximum=91), "description": "多图覆盖每一对所选实例且每对只填一次，数量为 n*(n-1)/2；ids 填实例 id，不填 branch。"},
        "registrations": _array(registration, maximum=14),
    }, ["action", "session"])
    request["allOf"] = [
        {"if": {"required": ["action"], "properties": {"action": {"const": "navigate"}}},
         "then": {"required": ["trigger", "trigger_evidence", "need", "expected_gain"], "allOf": [
             {"if": {"required": ["trigger"], "properties": {"trigger": {"const": "persistent_confusion"}}},
              "then": {"required": ["prior_explanation_refs", "confusion_evidence"]}},
         ]}},
        {"if": {"required": ["action"], "properties": {"action": {"const": "select"}}},
         "then": {"required": ["selection"], "allOf": [
             {'if': {'properties': {'selection': {'contains': {'properties': {'branch': {'enum': [f'{kind}.general.v2' for kind in DOCUMENT_TYPES]}}}}}},
              'then': {'properties': {'selection': {'maxItems': 1}}}},
             {"if": {"required": ["selection"], "properties": {"selection": {"minItems": 2}}},
              "then": {"required": ["single_insufficient", "pairwise"],
                       "properties": {"selection": {"items": {"required": ["object", "angle", "purpose"]}}}}},
         ]}},
        {"if": {"required": ["action"], "properties": {"action": {"const": "submit"}}}, "then": {"required": ["registrations"]}},
        {"if": {"required": ["action"], "properties": {"action": {"const": "exit"}}}, "then": {"required": ["reason"]}},
    ]
    request["description"] = "先 navigate 完整导航，再 select 只披露所选表单，最后 submit 直接出 PNG；也可在前两阶段 exit。生成不会自动发送。"
    request["examples"] = [{"action": "navigate", "session": "lesson_1", "trigger": "explicit_visual_request", "trigger_evidence": "用户要求用图比较类别", "need": "比较相同口径的数量", "expected_gain": "直接比较类别差异"}]
    return _object({"request": request}, ["request"])

