import base64

import pytest
from pydantic import TypeAdapter, ValidationError

from core.beichen_hub.contracts import (
    MAX_INLINE_ATTACHMENT_BYTES,
    MAX_STRUCTURED_CONTENT_BYTES,
    AttachmentContentPart,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    ContentPart,
    MentionContentPart,
    MentionTargetKind,
    StructuredContentPart,
    TextContentPart,
)


def test_ordered_content_parts_round_trip() -> None:
    values = [
        TextContentPart(text="hello"),
        MentionContentPart(
            target_kind=MentionTargetKind.USER,
            external_id="10001",
            display_name="user",
        ),
        AttachmentContentPart(
            attachment=AttachmentReference(
                media_type=AttachmentMediaType.IMAGE,
                filename="image.png",
                locators=[
                    AttachmentLocator(
                        kind=AttachmentLocatorKind.ARTIFACT,
                        value="artifact-1",
                    )
                ],
            )
        ),
        StructuredContentPart(
            content_type="location",
            data={"latitude": 1.0, "longitude": 2.0},
        ),
    ]
    adapter = TypeAdapter(list[ContentPart])
    restored = adapter.validate_python(
        adapter.dump_python(values, mode="json")
    )
    assert [part.kind for part in restored] == [
        "text",
        "mention",
        "attachment",
        "structured",
    ]


def test_base64_locator_accepts_only_small_valid_inline_content() -> None:
    small = base64.b64encode(b"small").decode()
    locator = AttachmentLocator(
        kind=AttachmentLocatorKind.BASE64,
        value=small,
    )
    assert locator.kind == AttachmentLocatorKind.BASE64

    too_large = base64.b64encode(
        b"x" * (MAX_INLINE_ATTACHMENT_BYTES + 1)
    ).decode()
    with pytest.raises(ValidationError, match="size limit"):
        AttachmentLocator(
            kind=AttachmentLocatorKind.BASE64,
            value=too_large,
        )
    with pytest.raises(ValidationError, match="invalid"):
        AttachmentLocator(
            kind=AttachmentLocatorKind.BASE64,
            value="not-base64",
        )


def test_structured_content_is_bounded_and_json_only() -> None:
    with pytest.raises(ValidationError, match="size limit"):
        StructuredContentPart(
            content_type="oversized",
            data={"value": "x" * (MAX_STRUCTURED_CONTENT_BYTES + 1)},
        )
    with pytest.raises(ValidationError, match="JSON serializable"):
        StructuredContentPart(
            content_type="invalid",
            data={"value": object()},
        )


def test_everyone_mention_does_not_use_external_id() -> None:
    assert MentionContentPart(
        target_kind=MentionTargetKind.EVERYONE,
    ).external_id is None
    with pytest.raises(ValidationError):
        MentionContentPart(
            target_kind=MentionTargetKind.USER,
        )
