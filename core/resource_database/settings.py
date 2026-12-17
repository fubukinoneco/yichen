"""Owner-local settings for future database tasks, never for past publications."""

import json
import re
import stat
from pathlib import Path
from threading import Lock

from .db_slice_tool import METHODS
from .storage import atomic_json, ordinary


_FIELD_LIMIT = 24
_FIELD_ITEM_LIMIT = 64
_SETTINGS_BYTES = 3 * 1024 * 1024 - 256
_SAFE_INTEGER = (1 << 53) - 1
_NAME = "database-index-settings.json"
_KEY = re.compile(r"[a-z][a-z0-9_]{0,63}\Z")
_CONTROL = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]")
_LOCK = Lock()
_FIELD_DESCRIPTIONS = {
    "clues": "与本片相关的伏笔、疑点或传闻；注明哪些仍待证实。",
    "characters": "对本片有影响的人物、行动和关系；区分明确关系与人物说法。",
    "places": "事件发生或叙述涉及的可辨认场所。",
    "time": "已知时点、先后或叙事时间层；不要把回忆误作当下。",
    "plot": "概括本片发生的事及变化，不把未证实线索写成事件。",
    "knowledge_points": "本片提出并有材料依据的知识、解释或论点。",
    "context_links": "说明与前后章节或其他论点的承接、前提、对照或引用，不重复本片知识点。",
    "questions": "本片回答的问题，或仍待辨明的具体问题。",
    "keywords": "可用于定位本片关键概念的词，不堆泛化术语。",
    "purpose": "这一部分适用的任务及预期用途。",
    "prerequisites": "开始操作或适用条款前必须满足的条件。",
    "steps": "保留有意义的次序，概括可独立查阅的操作或条款。",
    "warnings": "会改变操作或适用范围的风险、例外和限制。",
    "references": "有明确依赖或引用的章节，并说明关系。",
    "topics": "本片统摄的主题及对象。",
    "key_points": "支撑主题的关键信息，不复述其余内容。",
}


class IndexProfileError(ValueError):
    def __init__(self, detail):
        self.code = f"resource_manager.database_settings_{detail}"
        super().__init__(self.code)


def is_profile_key(value):
    return isinstance(value, str) and _KEY.fullmatch(value) is not None


def effective_max_slice_chars(settings, method):
    limits = (limit for limit in (settings["max_slice_chars"], method["max_slice_chars"]) if limit is not None)
    return min(limits, default=None)


def default_database_settings():
    return {"max_slice_chars": None, "methods": [
        {"id": key, "label": item["label"], "description": item["description"], "reading": item["reading"],
         "requirements": "", "max_slice_chars": None,
         "fields": [{"key": field["key"], "label": field["label"],
                     "description": _FIELD_DESCRIPTIONS.get(field["key"], ""),
                     "kind": "tags" if field["key"] == "keywords" else "text", "count": None}
                    for field in item["fields"]]}
        for key, item in METHODS.items()
    ]}


def _shape(value, keys):
    if not isinstance(value, dict) or value.keys() != keys:
        raise ValueError("unexpected settings keys")


def _key(value):
    if not is_profile_key(value):
        raise ValueError("invalid settings key")
    return value


def _text(value, budget, *, required=False, trim=False):
    if (not isinstance(value, str) or len(value) > budget or _CONTROL.search(value)
            or (required and not value.strip()) or len(value.encode("utf-8")) > budget):
        raise ValueError("invalid settings text")
    return value.strip() if trim else value


def _optional_integer(value, maximum):
    if value is not None and (type(value) is not int or not 1 <= value <= maximum):
        raise ValueError("invalid settings integer")
    return value


def _rows(rows, convert, key, *, maximum=None):
    if not isinstance(rows, list) or (maximum is not None and len(rows) > maximum):
        raise ValueError("invalid settings list")
    result = [convert(row) for row in rows]
    if len({row[key] for row in result}) != len(result):
        raise ValueError("duplicate settings key")
    return result


def _field(value):
    _shape(value, {"key", "label", "description", "kind", "count"})
    if value["kind"] not in ("text", "tags"):
        raise ValueError("invalid field kind")
    return {"key": _key(value["key"]), "label": _text(value["label"], 160, required=True, trim=True),
            "description": _text(value["description"], 1024), "kind": value["kind"],
            "count": _optional_integer(value["count"], _FIELD_ITEM_LIMIT)}


def _database_method(value):
    _shape(value, {"id", "label", "description", "reading", "requirements", "max_slice_chars", "fields"})
    return {"id": _key(value["id"]), "label": _text(value["label"], 160, required=True, trim=True),
            "description": _text(value["description"], 1024), "reading": _text(value["reading"], 8192),
            "requirements": _text(value["requirements"], 8192),
            "max_slice_chars": _optional_integer(value["max_slice_chars"], _SAFE_INTEGER),
            "fields": _rows(value["fields"], _field, "key", maximum=_FIELD_LIMIT)}


def normalize_database_method(value):
    """A queued or historical snapshot is independent of current defaults."""
    try:
        return _database_method(value)
    except (ValueError, RecursionError) as exc:
        raise IndexProfileError("invalid") from exc


def _database(value):
    _shape(value, {"max_slice_chars", "methods"})
    return {"max_slice_chars": _optional_integer(value["max_slice_chars"], _SAFE_INTEGER),
            "methods": _rows(value["methods"], _database_method, "id")}


def _checked_path(root):
    if not stat.S_ISDIR(ordinary(root).st_mode):
        raise ValueError("expected the owner settings directory")
    path = root / _NAME
    try:
        info = ordinary(path)
    except FileNotFoundError:
        return path, False
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError("expected an ordinary settings file")
    return path, True


def load_database_settings(root: Path):
    with _LOCK:
        try:
            path, exists = _checked_path(root)
            if not exists:
                return default_database_settings()
            with path.open("rb") as source:
                data = source.read(_SETTINGS_BYTES + 1)
            if len(data) > _SETTINGS_BYTES:
                raise ValueError("settings file is too large")
            return _database(json.loads(data.decode("utf-8")))
        except (OSError, ValueError, RecursionError) as exc:
            raise IndexProfileError("unavailable") from exc


def save_database_settings(root: Path, value):
    try:
        result = _database(value)
        if len(json.dumps(result, ensure_ascii=False, separators=(",", ":")).encode("utf-8")) > _SETTINGS_BYTES:
            raise ValueError("settings file is too large")
    except (ValueError, RecursionError) as exc:
        raise IndexProfileError("invalid") from exc
    with _LOCK:
        try:
            path, _ = _checked_path(root)
            atomic_json(path, result)
        except (OSError, ValueError) as exc:
            raise IndexProfileError("save_unconfirmed") from exc
    return result
