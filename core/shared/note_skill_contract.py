"""Fixed interface names and argument schemas for the desktop notes tools."""
from __future__ import annotations


NOTE_SKILL_ID = "beichen.notes.organize"
NOTE_SKILL_VERSION = "1.1.3"
NOTE_TOOLS_GROUP = "beichen.tools.notes"
NOTE_TOOL_NAMES = {
    "inspect": "识别待整理的笔记",
    "convert": "笔记机械转换为 DOCX",
    "read_page": "读取笔记页面或局部图像",
    "export": "导出整理后的笔记",
    "get_default": "读取笔记默认格式",
    "set_default": "更改笔记默认格式",
}
NOTE_TOOL_DESCRIPTIONS = {
    "inspect": "识别当前已授权的笔记附件或文件，报告笔记类型、转换选项，并区分现成的机械合订 DOCX。不识字、不执行模型、不产生输出文件。",
    "convert": "仅将笔记照片、笔记页面或受支持的笔记原件机械合订为一个 DOCX。默认保持原图；仅按明确要求校正照片、选页或处理笔迹。不要重转已转换资料。不识字、不覆盖文件。",
    "read_page": "从已授权的笔记原件、图片、PDF 或机械合订 DOCX 获取一张真实整页或局部图。页码从 1 开始；合订件按输出页序。局部按整页坐标指定左、上、右、下百分比。仅返回图像，不做 OCR。",
    "export": "导出笔记或独立审阅单。title 自动写为首行标题，blocks 从正文或小节开始，不重复添加文档标题。默认 DOCX，可选易辰原生 .ycnote；不使用 OCR、不嵌入原图或来源说明、不覆盖已有文件。清稿传 blocks，审阅单另传 review_items（每条只含 kind、location、text，kind 为 unclear/conflict/possible_error/suggestion），两者互斥。",
    "get_default": "读取当前宿主、本机用户和工作区专属的笔记成稿默认格式和版本。初始默认 DOCX，不推定与另一宿主同步。",
    "set_default": "只有用户明确要求改变后续笔记的默认格式时才用。提交 format 和刚读取的 expected_revision，必须获得本机用户确认；只改变当前宿主、用户和工作区的笔记成稿偏好。",
}


def _object(required=(), **properties):
    return {"type": "object", "required": list(required), "properties": properties, "additionalProperties": False}


def _string(max_length, *, min_length=1):
    return {"type": "string", "minLength": min_length, "maxLength": max_length}


def _array(items, maximum):
    return {"type": "array", "items": items, "minItems": 1, "maxItems": maximum}


_PATH = _string(4096)
_SOURCE = {"oneOf": [_object(("path",), path=_PATH), _object(("attachment_id",), attachment_id=_string(128))]}
_COORD = {"type": "array", "items": {"type": "number", "minimum": 0, "maximum": 16384}, "minItems": 2, "maxItems": 2}
_COLOR = {"type": "string", "pattern": "^#[0-9A-Fa-f]{6}$"}
_BOOLEAN = {"type": "boolean"}
_RUN = _object(("text",), text=_string(4096),
    style={"enum": ["body", "structure", "enumerator", "topic", "exact", "definition", "example", "confusable", "judgment"]},
    color=_COLOR, bold=_BOOLEAN, italic=_BOOLEAN, underline=_BOOLEAN, script={"enum": ["superscript", "subscript"]},
    highlight={"oneOf": [_COLOR, {"type": "null"}]})
_RUNS = _array(_RUN, 16)
_CELL = _object(("runs",), runs={**_RUNS, "minItems": 0},
    colspan={"type": "integer", "minimum": 1, "maximum": 8}, rowspan={"type": "integer", "minimum": 1, "maximum": 50})
_BLOCK = {"oneOf": [
    _object(("kind", "runs"), kind={"const": "paragraph"}, runs=_RUNS,
            indent={"type": "integer", "minimum": 0, "maximum": 4},
            label={"enum": ["definition", "example", "confusable", "judgment", "takeaway"]}),
    _object(("kind", "level", "runs"), kind={"const": "heading"}, runs=_RUNS,
            level={"type": "integer", "minimum": 1, "maximum": 4}),
    _object(("kind", "rows"), kind={"const": "table"}, rows=_array({**_array(_CELL, 8), "minItems": 0}, 50),
            header_rows={"type": "integer", "minimum": 0, "maximum": 4},
            column_weights=_array({"type": "integer", "minimum": 1, "maximum": 12}, 8)),
    _object(("kind", "items"), kind={"const": "list"}, items=_array(_object(("marker", "runs"),
            marker=_string(32), runs=_RUNS, indent={"type": "integer", "minimum": 0, "maximum": 4}), 100)),
]}
_REVIEW_ITEM = _object(("kind", "location", "text"),
    kind={"enum": ["unclear", "conflict", "possible_error", "suggestion"]}, location=_string(200), text=_string(2048))


def note_tool_schema(operation):
    if operation == "get_default":
        return _object()
    if operation == "set_default":
        return _object(("format", "expected_revision"), format={"enum": ["docx", "ycnote"]},
                       expected_revision={"type": "integer", "minimum": 0, "maximum": 2**31 - 2})
    if operation == "inspect":
        return _object(("sources",), sources=_array(_SOURCE, 16))
    if operation == "convert":
        return _object(("sources",), sources=_array(_SOURCE, 16), output_path=_PATH,
            options=_object(process_photos=_BOOLEAN, mode={"enum": ["auto", "image", "photo"]},
                quality={"enum": ["original", "high", "balanced", "preview"]},
                corners={"type": "array", "items": _COORD, "minItems": 4, "maxItems": 4,
                         "description": "四个已按原图朝向换算的像素坐标，仅纸张照片校正可用。"},
                full_page=_BOOLEAN, trace={"enum": ["off", "color", "pixel"]}, pages=_string(256),
                samsung_order={"enum": ["ink-top", "source"]}))
    if operation == "read_page":
        return _object(("source", "page"), source=_SOURCE,
            page={"type": "integer", "minimum": 1, "maximum": 64},
            box={"type": "array", "items": {"type": "number", "minimum": 0, "maximum": 100},
                 "minItems": 4, "maxItems": 4,
                 "description": "整页的 [左, 上, 右, 下] 百分比（0–100）；宽、高各至少 0.01 个百分点。省略表示整页。"})
    if operation == "export":
        result = _object(("title",), title=_string(200), blocks=_array(_BLOCK, 100),
            review_items={**_array(_REVIEW_ITEM, 50), "minItems": 0}, output_path=_PATH, format={"enum": ["docx", "ycnote"]})
        return {**result, "oneOf": [{"required": ["blocks"]}, {"required": ["review_items"]}]}
    raise ValueError("unknown note operation")


def note_format(operation, arguments):
    return arguments.get("format", "docx") if operation == "export" else "docx"
