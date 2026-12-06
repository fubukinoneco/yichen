from __future__ import annotations

import base64
import binascii
import json
from enum import StrEnum
from typing import Annotated, Any, Literal

from pydantic import Field, field_validator, model_validator

from .common import (
    AttachmentId,
    ContractModel,
    ensure_json_serializable,
    new_attachment_id,
)


MAX_INLINE_ATTACHMENT_BYTES = 256 * 1024
MAX_INLINE_ATTACHMENT_BASE64_CHARS = (
    (MAX_INLINE_ATTACHMENT_BYTES + 2) // 3
) * 4
MAX_STRUCTURED_CONTENT_BYTES = 64 * 1024


class AttachmentMediaType(StrEnum):
    IMAGE = "image"
    AUDIO = "audio"
    VIDEO = "video"
    FILE = "file"


class AttachmentLocatorKind(StrEnum):
    LOCAL_PATH = "local_path"
    NATIVE_BORROWED_FILE = "native_borrowed_file"
    URL = "url"
    ARTIFACT = "artifact"
    PROVIDER = "provider"
    BASE64 = "base64"


class AttachmentLocator(ContractModel):
    kind: AttachmentLocatorKind
    value: str = Field(min_length=1)
    provider: str | None = None
    temporary: bool = False
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")

    @model_validator(mode="after")
    def validate_locator(self) -> "AttachmentLocator":
        if self.kind == AttachmentLocatorKind.PROVIDER and not self.provider:
            raise ValueError("provider locator requires provider")
        if self.kind != AttachmentLocatorKind.PROVIDER and self.provider is not None:
            raise ValueError("provider is valid only for provider locator")
        if self.kind == AttachmentLocatorKind.BASE64:
            if len(self.value) > MAX_INLINE_ATTACHMENT_BASE64_CHARS:
                raise ValueError(
                    "base64 locator exceeds the inline attachment size limit"
                )
            try:
                decoded = base64.b64decode(self.value, validate=True)
            except (ValueError, binascii.Error) as exc:
                raise ValueError("base64 locator contains invalid data") from exc
            if len(decoded) > MAX_INLINE_ATTACHMENT_BYTES:
                raise ValueError(
                    "base64 locator exceeds the inline attachment size limit"
                )
        return self


class AttachmentReference(ContractModel):
    attachment_id: AttachmentId = Field(default_factory=new_attachment_id)
    media_type: AttachmentMediaType
    filename: str | None = None
    mime_type: str | None = None
    size_bytes: int | None = Field(default=None, ge=0)
    locators: list[AttachmentLocator] = Field(min_length=1)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")

    @model_validator(mode="after")
    def validate_inline_size(self) -> "AttachmentReference":
        if (
            self.size_bytes is not None
            and self.size_bytes > MAX_INLINE_ATTACHMENT_BYTES
            and any(
                locator.kind == AttachmentLocatorKind.BASE64
                for locator in self.locators
            )
        ):
            raise ValueError("large attachments cannot use a base64 locator")
        return self


class TextContentPart(ContractModel):
    kind: Literal["text"] = "text"
    text: str = Field(min_length=1)


class AttachmentContentPart(ContractModel):
    kind: Literal["attachment"] = "attachment"
    attachment: AttachmentReference


class MentionTargetKind(StrEnum):
    USER = "user"
    SERVICE = "service"
    CHANNEL = "channel"
    EVERYONE = "everyone"
    UNKNOWN = "unknown"


class MentionContentPart(ContractModel):
    kind: Literal["mention"] = "mention"
    target_kind: MentionTargetKind
    external_id: str | None = None
    display_name: str | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")

    @model_validator(mode="after")
    def validate_target(self) -> "MentionContentPart":
        if self.target_kind != MentionTargetKind.EVERYONE and not self.external_id:
            raise ValueError("mention target requires external_id")
        if self.target_kind == MentionTargetKind.EVERYONE and self.external_id is not None:
            raise ValueError("everyone mention cannot include external_id")
        return self


class ReferenceKind(StrEnum):
    MESSAGE = "message"
    CONTENT = "content"
    URL = "url"
    EVENT = "event"
    RUN = "run"


class ReferenceContentPart(ContractModel):
    kind: Literal["reference"] = "reference"
    reference_kind: ReferenceKind
    reference_id: str = Field(min_length=1)
    excerpt: str | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


class StructuredContentPart(ContractModel):
    kind: Literal["structured"] = "structured"
    content_type: str = Field(min_length=1)
    data: dict[str, Any]

    @field_validator("data")
    @classmethod
    def validate_data(cls, value: dict[str, Any]) -> dict[str, Any]:
        ensure_json_serializable(value, field_name="data")
        encoded = json.dumps(
            value,
            ensure_ascii=False,
            separators=(",", ":"),
        ).encode("utf-8")
        if len(encoded) > MAX_STRUCTURED_CONTENT_BYTES:
            raise ValueError("structured content exceeds the size limit")
        return value


ContentPart = Annotated[
    TextContentPart
    | AttachmentContentPart
    | MentionContentPart
    | ReferenceContentPart
    | StructuredContentPart,
    Field(discriminator="kind"),
]
