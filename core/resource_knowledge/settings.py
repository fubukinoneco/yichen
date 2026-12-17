"""Owner-local settings for future Beichen knowledge runs."""

from __future__ import annotations

import json
from pathlib import Path
import re
import stat
from tempfile import NamedTemporaryFile
from threading import Lock

from .tasks import KnowledgeError, MAX_SOURCE_WINDOW_BYTES


_MAX_PROMPT_BYTES = 32 * 1024
_MAX_FIELDS = 16
_MAX_FIELD_VALUES = 64
_MAX_SETTINGS_BYTES = 256 * 1024
_FIELD_KEY = re.compile(r"[a-z][a-z0-9_]{0,63}\Z")
_CONTROL = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]")
_COMMON = {"read_window_bytes", "related_limit", "fields"}
_LEARN_SECTIONS = (("definition", "知识定义"), ("selection", "选择与判断"), ("writing", "写入临时知识"))
_INTERNALIZE_SECTIONS = (("review", "审查与证据"), ("reconciliation", "正式知识对照"), ("writing", "写入与修订"))

_LEARN_PROMPT = (
    "## 知识定义\n"
    "知识是对物质世界和精神世界探索的结果总和，包括事实描述、技能体系及系统化认知，"
    "既包含可表达的显性知识，也包含需要通过实践体悟的隐性维度。"
    "信息指相对原始的特殊事实，知识强调经过处理的系统化解释。\n\n"
    "## 选择与判断\n"
    "选择有材料依据、能帮助理解或实践的解释，不把原始信息或对材料的概述直接当作知识。"
    "单一来源足以支撑初步判断时可以记录，说明依据、适用范围和未核实之处，不写成公认结论。\n"
    "小说等文学作品：整理对作品的理解和有出处的传播、接受或评论，不复述剧情。"
    "区分文本证据、他人观点和自己的解释。\n"
    "哲学：关注概念的提出、构造与修正，交代所回应的问题和论证，并区分作者、流派与时期。\n"
    "技能：提炼机制、可观察的条件和结果、适用范围与限制；不假装已经实践过或掌握隐性经验。\n"
    "科学与历史：标明证据、来源及主张者，区分研究结果、史料记载、解释和未决争议。\n\n"
    "## 写入临时知识\n"
    "用能独立理解的标题和正文写出可复用的解释，说明对象、依据、联系和适用条件。"
    "把来源的主张、自己的推断及不确定之处写清楚。可以追溯时给出具体出处或材料位置；"
    "不能确认就说明局限，不造引用，不因标题或关键词相同就合并。"
)
_INTERNALIZE_PROMPT = (
    "## 审查与证据\n"
    "核对临时条目中的知识主张、可追溯的来源和证据，以及适用条件、限制或争议。"
    "区分来源的观点、有证据支持的结论、自行推断与未决问题，不把推测写成事实。\n\n"
    "## 正式知识对照\n"
    "查阅正式知识的正文，与临时来源逐项对照。判断已有条目是否充分覆盖，或应修订、新增或合并；"
    "同名或同标签不等于同一条知识。保留有依据的并存观点和流派，"
    "说明证据不足之处，不强造共识。无法妥善判断的条目留待处理。\n\n"
    "## 写入与修订\n"
    "让正式条目脱离本次任务也能长期独立理解和查证。保留来源、关键证据、适用条件及观点归属。"
    "有新依据可以修订既有结论，但不用空值、缺省项或新的字段定义覆盖已有字段及其值。"
)


def default_knowledge_settings() -> dict:
    return {
        "read_window_bytes": MAX_SOURCE_WINDOW_BYTES,
        "related_limit": 8,
        "learn_prompt": _LEARN_PROMPT,
        "internalize_prompt": _INTERNALIZE_PROMPT,
        "fields": [
            {"key": "subject_tags", "label": "学科标签", "description": "条目涉及的学科或知识领域，优先用通行名称。",
             "kind": "tags", "count": None},
            {"key": "content_tags", "label": "内容标签", "description": "能定位这条知识主张、概念或主题的关键词。",
             "kind": "tags", "count": None},
            {"key": "source", "label": "出处", "description": "可回查的来源、证据或材料位置；不能确认时省略，不造出处。",
             "kind": "text", "count": None},
            {"key": "change_log", "label": "修改记录", "description": "说明本次写入或修订的理由；由宿主记录真实时间并追加，保留历史。",
             "kind": "text", "count": None},
        ],
    }


def _text(value: object, maximum: int, *, required: bool = False) -> str:
    if (not isinstance(value, str) or len(value) > maximum or _CONTROL.search(value)
            or len(value.encode("utf-8")) > maximum or (required and not value.strip())):
        raise ValueError("invalid knowledge settings text")
    return value


def _integer(value: object, minimum: int, maximum: int) -> int:
    if type(value) is not int or not minimum <= value <= maximum:
        raise ValueError("invalid knowledge settings integer")
    return value


def _legacy_prompt(value: object, sections: tuple[tuple[str, str], ...]) -> str:
    if not isinstance(value, dict) or set(value) != {key for key, _ in sections}:
        raise ValueError("invalid legacy knowledge settings")
    return "\n\n".join(f"## {label}\n{text}" for key, label in sections
                       if (text := _text(value[key], 8192)).strip())


def normalize_settings(value: object, *, stored: bool = False) -> dict:
    modern_keys = _COMMON | {"learn_prompt", "internalize_prompt"}
    legacy_keys = _COMMON | {key for key, _ in _LEARN_SECTIONS}
    if stored and isinstance(value, dict) and set(value) in (legacy_keys, legacy_keys | {"internalization"}):
        # Only read old owner settings. Never copy or rewrite a test shell configuration.
        value = {**{key: value[key] for key in _COMMON},
                 "learn_prompt": _legacy_prompt({key: value[key] for key, _ in _LEARN_SECTIONS}, _LEARN_SECTIONS),
                 "internalize_prompt": _legacy_prompt(value["internalization"], _INTERNALIZE_SECTIONS)
                 if "internalization" in value else _INTERNALIZE_PROMPT}
    if not isinstance(value, dict) or set(value) != modern_keys:
        raise ValueError("invalid knowledge settings shape")
    rows = value["fields"]
    if not isinstance(rows, list) or len(rows) > _MAX_FIELDS:
        raise ValueError("invalid knowledge settings fields")
    fields, keys = [], set()
    for row in rows:
        if not isinstance(row, dict) or set(row) != {"key", "label", "description", "kind", "count"}:
            raise ValueError("invalid knowledge settings field")
        key, kind, count = row["key"], row["kind"], row["count"]
        if not isinstance(key, str) or not _FIELD_KEY.fullmatch(key) or key in keys or kind not in ("text", "tags"):
            raise ValueError("invalid knowledge settings field key or kind")
        keys.add(key)
        fields.append({"key": key, "label": _text(row["label"], 160, required=True).strip(),
                       "description": _text(row["description"], 1024), "kind": kind,
                       "count": None if count is None else _integer(count, 1, _MAX_FIELD_VALUES)})
    return {"learn_prompt": _text(value["learn_prompt"], _MAX_PROMPT_BYTES),
            "internalize_prompt": _text(value["internalize_prompt"], _MAX_PROMPT_BYTES),
            "read_window_bytes": _integer(value["read_window_bytes"], 1024, MAX_SOURCE_WINDOW_BYTES),
            "related_limit": _integer(value["related_limit"], 0, 8), "fields": fields}


def _ordinary(path: Path) -> stat.stat_result:
    info = path.lstat()
    if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
        raise OSError("linked knowledge settings are not supported")
    return info


class KnowledgeSettings:
    def __init__(self, path: Path) -> None:
        self.path = path
        self._lock = Lock()

    def _existing(self) -> bool:
        try:
            if not stat.S_ISDIR(_ordinary(self.path.parent).st_mode):
                raise OSError("invalid knowledge settings directory")
            info = _ordinary(self.path)
        except FileNotFoundError:
            return False
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise OSError("invalid knowledge settings file")
        return True

    def load(self) -> dict:
        with self._lock:
            try:
                if not self._existing():
                    return default_knowledge_settings()
                with self.path.open("rb") as handle:
                    raw = handle.read(_MAX_SETTINGS_BYTES + 1)
                if len(raw) > _MAX_SETTINGS_BYTES:
                    raise ValueError("invalid knowledge settings size")
                return normalize_settings(json.loads(raw), stored=True)
            except (OSError, ValueError, RecursionError) as exc:
                raise KnowledgeError("knowledge.settings_unavailable") from exc

    def save(self, value: object) -> dict:
        try:
            settings = normalize_settings(value)
        except ValueError as exc:
            raise KnowledgeError("knowledge.settings_invalid") from exc
        temp = None
        with self._lock:
            try:
                self.path.parent.mkdir(parents=True, exist_ok=True)
                self._existing()
                with NamedTemporaryFile(mode="w", encoding="utf-8", dir=self.path.parent, prefix=".settings-",
                                        delete=False) as handle:
                    temp = Path(handle.name)
                    json.dump(settings, handle, ensure_ascii=False)
                temp.replace(self.path)
            except OSError as exc:
                raise KnowledgeError("knowledge.settings_save_unconfirmed") from exc
            finally:
                if temp is not None:
                    try:
                        temp.unlink(missing_ok=True)
                    except OSError:
                        pass
        return settings
