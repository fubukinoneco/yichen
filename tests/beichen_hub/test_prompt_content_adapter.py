import json
from datetime import timedelta

import pytest

from core.beichen_hub import (
    ActorKind,
    ActorReference,
    AttachmentContentPart,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    ControlMode,
    CurrentContentAdapter,
    EventType,
    ExecutionContext,
    InboundEvent,
    MentionContentPart,
    MentionTargetKind,
    MessagePayload,
    ScheduledTaskTriggerPayload,
    SessionContext,
    SessionScope,
    SourceContext,
    TextContentPart,
)
from core.beichen_hub.contracts import utc_now
from core.beichen_hub.errors import (
    HUB_PROMPT_ATTACHMENT_MATERIALIZE_FAILED,
    HubRuntimeError,
)
from core.beichen_hub.information_control.contracts import (
    AttachmentInformationPart,
)

from .runtime_factories import message_event


def test_current_text_is_preserved_as_its_own_user_part() -> None:
    marker = "  原始文本\n第二行  "
    event = message_event("prompt-content:1", text=marker).model_copy(
        update={"raw_payload": {"secret": "must-not-enter"}}
    )
    message = CurrentContentAdapter().to_user_message(event)
    assert message.role == "user"
    assert message.content[0].text == marker
    assert "must-not-enter" not in str(message.model_dump(mode="json"))


def test_structured_parts_are_added_without_rewriting_text() -> None:
    event = message_event("prompt-content:2", text="hello")
    payload = MessagePayload(
        content=[
            event.payload.content[0],
            MentionContentPart(
                target_kind=MentionTargetKind.USER,
                external_id="u2",
                display_name="second",
            ),
        ]
    )
    message = CurrentContentAdapter().to_user_message(
        event.model_copy(update={"payload": payload})
    )
    assert message.content[0].text == "hello"
    assert message.content[1].text is not None
    assert message.content[1].text.startswith("[BEICHEN_MENTION]")


def test_unresolved_file_attachment_is_explicitly_unavailable_without_model_input() -> None:
    event = message_event("prompt-content:3")
    payload = MessagePayload(
        content=[
            AttachmentContentPart(
                attachment=AttachmentReference(
                    media_type=AttachmentMediaType.FILE,
                    filename="large.bin",
                    locators=[
                        AttachmentLocator(
                            kind=AttachmentLocatorKind.ARTIFACT,
                            value="artifact-1",
                        )
                    ],
                )
            )
        ]
    )
    message = CurrentContentAdapter().to_user_message(
        event.model_copy(update={"payload": payload})
    )
    assert message.content[0].type == "text"
    assert '"status":"unavailable"' in message.content[0].text.replace(" ", "")
    assert message.content[0].media is None


def test_attachment_remains_structured_media_not_system_text() -> None:
    event = message_event("prompt-content:4")
    payload = MessagePayload(
        content=[
            AttachmentContentPart(
                attachment=AttachmentReference(
                    media_type=AttachmentMediaType.IMAGE,
                    filename="image.png",
                    locators=[
                        AttachmentLocator(
                            kind=AttachmentLocatorKind.URL,
                            value="https://example.invalid/image.png",
                        )
                    ],
                )
            )
        ]
    )
    message = CurrentContentAdapter().to_user_message(
        event.model_copy(update={"payload": payload})
    )
    assert message.content[0].type == "image"
    assert message.content[0].media is not None
    assert (
        message.content[0].media.sources[0].value
        == "https://example.invalid/image.png"
    )


def test_projected_attachment_reference_keeps_integrity_hash_host_only() -> None:
    event = message_event("prompt-content:projected-attachment")
    part = AttachmentInformationPart(
        part_id="attachment-part-1",
        media_type="file",
        durable_reference="artifact:report-1",
        evidence_sha256="a" * 64,
        filename="report.txt",
        mime_type="text/plain",
        size_bytes=12,
    )

    projected = CurrentContentAdapter()._convert_projected_part(
        part,
        source_event=event,
    )

    assert projected.text is not None
    assert "artifact:report-1" in projected.text
    assert "evidence_sha256" not in projected.text
    assert "a" * 64 not in projected.text


@pytest.mark.parametrize("projected", [False, True])
def test_current_attachment_ids_are_visible_without_private_source_data(projected) -> None:
    from .test_prompt_source_provenance import _projection

    attachment = AttachmentReference(
        media_type=AttachmentMediaType.IMAGE,
        filename=r"C:\PRIVATE_DIRECTORY\selected.png",
        mime_type="image/png",
        size_bytes=12,
        locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value="C:/PRIVATE_SOURCE/selected.png")],
        metadata={"private_key": "PRIVATE_METADATA", "sha256": "a" * 64},
    )
    event = message_event("visible-attachment-id").model_copy(update={
        "payload": MessagePayload(content=[AttachmentContentPart(attachment=attachment)]),
    })
    adapter = CurrentContentAdapter()
    message = adapter.to_projected_user_message(_projection(event), source_event=event) if projected else adapter.to_user_message(event)
    assert message.content[0].type == "image"
    assert message.content[0].media.asset_id == attachment.attachment_id
    text = message.content[-1].text
    manifest = json.loads(text.removeprefix("[BEICHEN_MESSAGE_ATTACHMENTS]"))
    assert manifest["source_event_id"] == str(event.event_id)
    assert manifest["attachments"] == [{
        "part_id": f"{event.event_id}:part:0",
        "attachment_id": attachment.attachment_id,
        "filename": "selected.png",
        "media_type": "image",
        "mime_type": "image/png",
        "size_bytes": 12,
        "content_access": "local_or_embedded",
    }]
    assert "PRIVATE_" not in text and "a" * 64 not in text
    assert "不能用它读取历史附件" in manifest["usage"]


def test_attachment_manifest_follows_selected_parts_and_not_durable_only_references() -> None:
    from .test_prompt_source_provenance import _projection

    attachments = [AttachmentReference(
        media_type=AttachmentMediaType.IMAGE,
        filename=f"image-{index}.png",
        locators=[AttachmentLocator(kind=AttachmentLocatorKind.URL, value=f"https://private.invalid/{index}")],
    ) for index in range(2)]
    event = message_event("selected-attachment-ids").model_copy(update={
        "payload": MessagePayload(content=[AttachmentContentPart(attachment=value) for value in attachments]),
    })
    information = _projection(event)
    durable = AttachmentInformationPart(
        part_id="durable-only-part", media_type="image", durable_reference="artifact:only-reference",
        evidence_sha256="b" * 64,
    )
    information = information.model_copy(update={"content": (information.content[1], durable)})
    message = CurrentContentAdapter().to_projected_user_message(information, source_event=event)
    text = message.content[-1].text
    manifest = json.loads(text.removeprefix("[BEICHEN_MESSAGE_ATTACHMENTS]"))
    assert [value["attachment_id"] for value in manifest["attachments"]] == [attachments[1].attachment_id]
    assert manifest["attachments"][0]["content_access"] == "reference_only"
    assert attachments[0].attachment_id not in text
    assert "durable-only-part" not in text and "artifact:only-reference" not in text
    assert "private.invalid" not in text


def test_trusted_schedule_trigger_projects_goal_and_make_up_contract() -> None:
    scheduled_for = utc_now() - timedelta(hours=2)
    metadata = {
        "execution_mode": "non_automation_script",
        "goal": "完成一次真实补做",
        "make_up": True,
        "make_up_instructions": "按原定时间顺序检查后合并执行。",
        "missed_scheduled_for": [scheduled_for.isoformat()],
        "missed_count": 1,
        "untrusted_extra": "must-not-enter",
    }
    event = InboundEvent(
        deduplication_key="schedule:content-adapter",
        event_type=EventType.SCHEDULED_TASK_TRIGGER,
        occurred_at=utc_now(),
        source=SourceContext(
            adapter="beichen_internal",
            instance_id="automation_scheduler",
            module_id="beichen.automation",
            metadata={
                "trusted_internal_event": True,
                "beichen_automation_task": True,
            },
        ),
        actor=ActorReference(
            kind=ActorKind.SERVICE,
            external_id="beichen-automation-scheduler",
        ),
        session=SessionContext(
            session_id="automation:sched_test",
            scope=SessionScope.INTERNAL,
        ),
        execution=ExecutionContext(control_mode=ControlMode.PROJECT),
        payload=ScheduledTaskTriggerPayload(
            schedule_id="sched_" + "1" * 32,
            scheduled_for=scheduled_for,
            content=[TextContentPart(text="执行计划正文")],
            metadata=metadata,
        ),
        metadata={
            "trusted_internal_event": True,
            "beichen_automation_task": True,
        },
    )

    message = CurrentContentAdapter().to_user_message(event)
    descriptor_text = message.content[-1].text
    assert descriptor_text is not None
    descriptor = json.loads(
        descriptor_text.removeprefix("[BEICHEN_SCHEDULE_TRIGGER]")
    )
    assert descriptor["goal"] == "完成一次真实补做"
    assert descriptor["make_up_instructions"] == "按原定时间顺序检查后合并执行。"
    assert descriptor["missed_count"] == 1
    assert descriptor["missed_scheduled_for"] == [scheduled_for.isoformat()]
    assert "untrusted_extra" not in descriptor
