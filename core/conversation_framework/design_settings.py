"""Account-local settings for the private design window, not a Workbench preference."""

from __future__ import annotations

from typing import Annotated

from pydantic import Field, StringConstraints, field_validator, model_validator

from .contracts import FrameworkError
from .wire import StrictModel


SETTINGS_GET = "conversation.framework.design.settings.get"
SETTINGS_SAVE = "conversation.framework.design.settings.save"
DEFAULT_TEMPLATE_ID = "classroom-lesson"
MAX_TEMPLATES = 16
MAX_PROMPT_BYTES = 4096
ZOOM_PERCENTAGES = (80, 90, 100, 110, 125, 150)
_MAX_REVISION = 2**53 - 1

_DEFAULT_TEMPLATE_NAME = "课堂教案"
_DEFAULT_TEMPLATE_PROMPT = (
    "从学生已有的经验和可能的误解出发，结合学段、课时和所给资料，想清楚下课时学生能解释什么、做成什么，"
    "用什么表现判断他们学会了。教案写清重难点、活动时间、师生任务和评价依据；投给学生看的页面直接呈现问题和材料。\n\n"
    "把一节课讲成一条能追问下去的线索。用生活中的现象唤起已有知识，让学生先猜、再观察或试做，用证据解释。"
    "刚弄懂一点，就从它还解释不了的现象自然引出下一问；下一段接住这个问题，而非逐项罗列知识。"
    "围绕易错点安排例子或反例，用随堂练习和有针对性的反馈检查理解，最后给一个能迁移到新情境的实践问题。\n\n"
    "课堂展示重视多重编码：用图呈现事物和空间关系，表格对比证据，动画或操作呈现变化，短句点明看哪里、为什么。"
    "把问题放到对应图表或演示旁。给观察、讨论、动手等环节各选一个有含义的小图标；"
    "比较时让关键词跟图中对象同色，如“:red[红光] 和 :violet[紫光]，哪一种偏折更大？”"
    "同一概念前后同色，保留文字标注，黑白打印也能读。"
    "有合适图片或视频时结合材料提问，留出暂停讨论的时机。控制连续纯文字的篇幅，图文互补而非重复或堆砌，"
    "不必每段套用同一种版式。投影每页一个焦点；讲义给观察、计算和作答留出空间。"
    "把随堂题与上下文分开，题干、选项和反馈之间适当留白。线索多时，结尾用简短的思维导图（yc1 tree）帮助学生自己复述。"
)

_TABLE = """
CREATE TABLE IF NOT EXISTS design_settings(
    owner_key TEXT PRIMARY KEY NOT NULL,
    revision INTEGER NOT NULL CHECK(revision >= 1),
    settings_json TEXT NOT NULL
) WITHOUT ROWID
"""

_TemplateId = Annotated[str, StringConstraints(
    pattern=r"^(classroom-lesson|[a-f0-9]{32}|[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12})$",
)]


def _text(value: str, *, multiline: bool = False) -> str:
    if any((ord(char) < 32 and (not multiline or char not in "\t\r\n")) or char in "\x7f\ufeff" for char in value):
        raise ValueError("invalid design template text")
    value.encode("utf-8")
    return value if multiline else value.strip()


class DesignTemplate(StrictModel):
    id: _TemplateId
    name: str = Field(min_length=1, max_length=60)
    prompt: str = Field(max_length=MAX_PROMPT_BYTES)

    @field_validator("name")
    @classmethod
    def nonempty_name(cls, value):
        value = _text(value)
        if not value:
            raise ValueError("empty design template name")
        return value

    @field_validator("prompt")
    @classmethod
    def bounded_prompt(cls, value):
        value = _text(value, multiline=True)
        if len(value.encode("utf-8")) > MAX_PROMPT_BYTES:
            raise ValueError("oversized design template prompt")
        return value


class DesignViewSettings(StrictModel):
    right_width_percent: int = Field(default=30, ge=20, le=54)
    default_zoom_percent: int = 100

    @field_validator("default_zoom_percent")
    @classmethod
    def supported_zoom(cls, value):
        if value not in ZOOM_PERCENTAGES:
            raise ValueError("unsupported design zoom")
        return value


class DesignSettings(StrictModel):
    active_template_id: _TemplateId
    templates: list[DesignTemplate] = Field(min_length=1, max_length=MAX_TEMPLATES)
    view: DesignViewSettings

    @model_validator(mode="after")
    def complete_template_list(self):
        ids = {template.id for template in self.templates}
        if len(ids) != len(self.templates) or not {self.active_template_id, DEFAULT_TEMPLATE_ID} <= ids:
            raise ValueError("invalid design template selection")
        return self

    def active_prompt(self):
        return next(template.prompt for template in self.templates if template.id == self.active_template_id)


class DesignSettingsGet(StrictModel):
    pass


class DesignSettingsSave(DesignSettings):
    expected_revision: int = Field(ge=0, le=_MAX_REVISION)


def _default_template():
    return DesignTemplate(id=DEFAULT_TEMPLATE_ID, name=_DEFAULT_TEMPLATE_NAME, prompt=_DEFAULT_TEMPLATE_PROMPT)


def _current(db, owner_key):
    if db is not None and db.execute(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='design_settings'",
    ).fetchone() is not None:
        row = db.execute("SELECT revision, settings_json FROM design_settings WHERE owner_key=?", (owner_key,)).fetchone()
        if row is not None:
            revision, encoded = row
            if type(revision) is not int or not 1 <= revision <= _MAX_REVISION or type(encoded) is not str:
                raise FrameworkError("design_storage_unavailable")
            try:
                return revision, DesignSettings.model_validate_json(encoded)
            except ValueError as error:
                raise FrameworkError("design_storage_unavailable") from error
    return 0, DesignSettings(active_template_id=DEFAULT_TEMPLATE_ID, templates=[_default_template()], view=DesignViewSettings())


def read_settings(store, owner_key):
    with store.transaction() as db:
        return _current(db, owner_key)


def save_settings(store, owner_key, request):
    settings = DesignSettings(active_template_id=request.active_template_id, templates=request.templates, view=request.view)
    with store.transaction(write=True, create=True) as db:
        revision, current = _current(db, owner_key)
        if request.expected_revision != revision:
            raise FrameworkError("settings_conflict")
        if settings == current:
            return revision, current
        if revision >= _MAX_REVISION:
            raise FrameworkError("design_limit_exceeded")
        # Existing v1 files remain readable as-is; the first settings write adds only this table.
        db.execute(_TABLE)
        db.execute("INSERT INTO design_settings VALUES (?, ?, ?) ON CONFLICT(owner_key) DO UPDATE "
                   "SET revision=excluded.revision, settings_json=excluded.settings_json",
                   (owner_key, revision + 1, settings.model_dump_json()))
        return revision + 1, settings


def settings_response(revision, settings):
    return {"settings": {"revision": revision, **settings.model_dump(mode="json")},
            "default_template": _default_template().model_dump(mode="json")}
