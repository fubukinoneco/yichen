"""Declarative plugin UI and bounded records; neither is executable content."""

from __future__ import annotations

import json
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, field_validator, model_validator

from ..agent_runtime.contracts import ObjectId
from .manifest import PluginPackageError, _unique_object


MAX_PAGE_SCHEMA_BYTES = 64 * 1024
MAX_PAGE_RECORDS = 128
MAX_PAGE_RECORD_BYTES = 192 * 1024
MAX_PAGE_FIELDS = 12
MAX_SAFE_INTEGER = (1 << 53) - 1

FieldId = Annotated[str, StringConstraints(pattern=r"^[a-z][a-z0-9_]{0,31}$")]
Label = Annotated[str, StringConstraints(min_length=1, max_length=80)]
TextValue = Annotated[str, StringConstraints(max_length=2048)]
IntValue = Annotated[int, Field(ge=-MAX_SAFE_INTEGER, le=MAX_SAFE_INTEGER)]
FloatValue = Annotated[float, Field(ge=-MAX_SAFE_INTEGER, le=MAX_SAFE_INTEGER, allow_inf_nan=False)]
PageValues = Annotated[dict[FieldId, TextValue | IntValue | FloatValue | bool], Field(max_length=MAX_PAGE_FIELDS)]


def _text(value: str, *, nonblank: bool = False) -> str:
    if "\0" in value or (nonblank and not value.strip()):
        raise ValueError("invalid page text")
    value.encode("utf-8")
    return value


class _Strict(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)


class PageOption(_Strict):
    value: str = Field(min_length=1, max_length=128)
    label: Label

    @field_validator("value", "label")
    @classmethod
    def valid_text(cls, value: str) -> str:
        return _text(value, nonblank=True)


class PageField(_Strict):
    id: FieldId
    label: Label
    kind: Literal["text", "textarea", "number", "checkbox", "select"]
    required: bool = False
    options: tuple[PageOption, ...] = Field(default=(), max_length=16)

    @field_validator("label")
    @classmethod
    def valid_label(cls, value: str) -> str:
        return _text(value, nonblank=True)

    @model_validator(mode="after")
    def valid_options(self):
        if ((self.kind == "select") != bool(self.options)
                or len({item.value for item in self.options}) != len(self.options)):
            raise ValueError("invalid page field options")
        return self


class PageCollection(_Strict):
    id: FieldId
    title: Label
    item_label: Label
    fields: tuple[PageField, ...] = Field(min_length=1, max_length=MAX_PAGE_FIELDS)

    @field_validator("title", "item_label")
    @classmethod
    def valid_text(cls, value: str) -> str:
        return _text(value, nonblank=True)

    @model_validator(mode="after")
    def unique_fields(self):
        if len({item.id for item in self.fields}) != len(self.fields):
            raise ValueError("duplicate page field")
        return self

    def check_values(self, values: PageValues) -> None:
        if not values.keys() <= {field.id for field in self.fields}:
            raise PluginPackageError("plugin_interactive_change_invalid")
        for field in self.fields:
            if field.id not in values:
                if field.required:
                    raise PluginPackageError("plugin_interactive_change_invalid")
                continue
            value = values[field.id]
            if field.kind in ("text", "textarea"):
                valid = type(value) is str and (not field.required or bool(value.strip()))
            elif field.kind == "number":
                valid = type(value) in (int, float)
            elif field.kind == "checkbox":
                valid = type(value) is bool
            else:
                valid = type(value) is str and any(item.value == value for item in field.options)
            if not valid:
                raise PluginPackageError("plugin_interactive_change_invalid")


class PluginPageDefinition(_Strict):
    schema_id: Literal["yichen.llm_workbench.plugin-page.v1"]
    title: Label
    description: str = Field(default="", max_length=512)
    collections: tuple[PageCollection, ...] = Field(max_length=4)
    allow_conversation_context: bool = False

    @field_validator("title", "description")
    @classmethod
    def valid_text(cls, value: str, info) -> str:
        return _text(value, nonblank=info.field_name == "title")

    @model_validator(mode="after")
    def unique_collections(self):
        if len({item.id for item in self.collections}) != len(self.collections):
            raise ValueError("duplicate page collection")
        return self

    def collection(self, collection_id: str) -> PageCollection:
        for collection in self.collections:
            if collection.id == collection_id:
                return collection
        raise PluginPackageError("plugin_interactive_change_invalid")


def parse_interactive_page(content: bytes) -> PluginPageDefinition:
    if not 1 <= len(content) <= MAX_PAGE_SCHEMA_BYTES:
        raise PluginPackageError("plugin_interactive_page_invalid")
    try:
        json.loads(content.decode("utf-8"), object_pairs_hook=_unique_object)
        return PluginPageDefinition.model_validate_json(content)
    except (ValueError, RecursionError) as error:
        raise PluginPackageError("plugin_interactive_page_invalid") from error


class _RecordValues(_Strict):
    values: PageValues

    @field_validator("values")
    @classmethod
    def valid_text(cls, values: PageValues) -> PageValues:
        for value in values.values():
            if type(value) is str:
                _text(value)
        return values


class PageRecord(_RecordValues):
    record_id: ObjectId
    collection_id: FieldId


class PageCreate(_RecordValues):
    kind: Literal["create"]
    collection_id: FieldId


class PageReplace(_RecordValues):
    kind: Literal["replace"]
    record_id: ObjectId


class PageRemove(_Strict):
    kind: Literal["remove"]
    record_id: ObjectId


PageChange = Annotated[PageCreate | PageReplace | PageRemove, Field(discriminator="kind")]
