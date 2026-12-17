from __future__ import annotations

from hashlib import sha256
from math import ceil

import pytest

from core.beichen_hub.agent.messages import (
    TRANSCRIPT_COMPACTION_MARKER,
    budget_request_context,
    compact_transcript,
    consume_page_capture_model_messages,
    estimate_messages_tokens,
    minimum_recent_transcript_tokens,
    tool_result_delivery_sources,
    tool_results_to_messages,
    transcript_size_bytes,
)
from core.beichen_hub.contracts import (
    AgentToolResultDelivery,
    AttachmentReference,
    ToolCallItem,
    ToolExecutionResult,
    new_execution_id,
    new_invocation_id,
    new_run_id,
    utc_now,
)
from core.beichen_hub.contracts.capability import (
    NOTE_PAGE_CAPABILITY,
    NOTE_PAGE_IMAGE_DIGEST,
    TOOL_MODEL_ATTACHMENT_MARKER,
    ToolModelAttachment,
)
from core.llm_core import ChatMessage, ContentPart, ToolCall


def _user(text):
    return ChatMessage(role="user", content=[ContentPart(type="text", text=text)])


def _batch(tmp_path, run_id, batch_id):
    invocation_id = new_invocation_id()
    now = utc_now()
    calls, results, deliveries = [], [], []
    for index, tool in enumerate(("notes_read_page", "notes_get_default", "notes_read_page")):
        call = ToolCallItem(tool_name=tool, provider_call_id=f"{batch_id}-{index}", arguments={})
        execution_id = new_execution_id()
        page = index + 1
        output, model_attachments = {"format": "docx"}, ()
        if tool == "notes_read_page":
            digest = sha256(f"synthetic page {page}".encode()).hexdigest()
            attachment = AttachmentReference(
                media_type="image", mime_type="image/png", filename=f"page-{page}.png", size_bytes=240 + page,
                locators=[{"kind": "local_path", "value": str(tmp_path / f"{batch_id}-{page}.png"), "temporary": True}],
                metadata={NOTE_PAGE_IMAGE_DIGEST: digest},
            )
            output = {"status": "page_rendered", "attachment_id": attachment.attachment_id,
                      "sha256": digest, "size_bytes": attachment.size_bytes, "page": page,
                      "box": [10, 20, 45, 60] if index else None}
            model_attachments = (ToolModelAttachment(
                attachment=attachment, description=f"Note page {page}",
                expires_at_unix_ms=int(now.timestamp() * 1000) + 120_000,
            ),)
        result = ToolExecutionResult(
            execution_id=execution_id, run_id=run_id, invocation_id=invocation_id,
            tool_call_id=call.tool_call_id, provider_call_id=call.provider_call_id, item_index=index,
            capability_id=NOTE_PAGE_CAPABILITY if model_attachments else "beichen.notes.get_default",
            llm_name=tool, status="succeeded", output=output, model_attachments=model_attachments,
            catalog_generation=1, catalog_hash="0" * 64, started_at=now, finished_at=now,
        )
        calls.append(call)
        results.append(result)
        deliveries.append(AgentToolResultDelivery(
            execution_id=execution_id, source_run_id=run_id, source_invocation_id=invocation_id,
            provider_call_id=call.provider_call_id,
        ))
    assistant = ChatMessage(role="assistant", tool_calls=[
        ToolCall(call_id=call.provider_call_id, name=call.tool_name, arguments=call.arguments) for call in calls
    ])
    return [assistant, *tool_results_to_messages(calls, results)], tuple(deliveries)


def _trim_older(messages, tail):
    limit = transcript_size_bytes(tail) + 250
    return compact_transcript(messages, max_tokens=ceil(limit / 3), max_bytes=limit, target_ratio=0.5)


@pytest.mark.parametrize("legacy", [False, True])
def test_compaction_keeps_latest_note_images_and_all_matching_calls_and_results(tmp_path, legacy):
    run_id = new_run_id()
    older, old_deliveries = _batch(tmp_path, run_id, "old")
    latest, new_deliveries = _batch(tmp_path, run_id, "latest")
    if legacy:
        for part in latest[-1].content:
            if part.media is not None:
                part.media.metadata[TOOL_MODEL_ATTACHMENT_MARKER].pop("provider_call_id")
    summary_input = _user("older context " * 1_000)
    transcript = [summary_input, *older, *latest]

    compacted = _trim_older(transcript, latest)

    assert compacted.removed_messages == 1 + len(older)
    assert compacted.messages[0].content[0].text.startswith(TRANSCRIPT_COMPACTION_MARKER)
    assert compacted.messages[1:] == latest
    assert compacted.estimated_tokens == estimate_messages_tokens(compacted.messages)
    assert minimum_recent_transcript_tokens(transcript) > estimate_messages_tokens(latest[:-1])
    assert tool_result_delivery_sources(compacted.messages, (*old_deliveries, *new_deliveries)) == new_deliveries
    assert consume_page_capture_model_messages(compacted.messages) == compacted.messages[:-1]


@pytest.mark.parametrize("mismatch", ["older_image", "other_call_id", "ordinary_tool"])
def test_compaction_drops_wrong_note_handoffs_without_reassigning_receipts(tmp_path, mismatch):
    run_id = new_run_id()
    latest, deliveries = _batch(tmp_path, run_id, "latest")
    if mismatch == "older_image":
        older, _ = _batch(tmp_path, run_id, "earlier")
        handoff = older[-1]
    elif mismatch == "other_call_id":
        # Identical attachment and render metadata are not sufficient for a
        # current handoff whose saved provider call points to the other page.
        handoff = latest[-1].model_copy(deep=True)
        pages = [part.media for part in handoff.content if part.type == "image"]
        pages[0].metadata[TOOL_MODEL_ATTACHMENT_MARKER]["provider_call_id"] = "latest-2"
    else:
        assistant, *results, handoff = latest
        calls = [call.model_copy(update={"name": "notes_get_default"}) for call in assistant.tool_calls]
        latest = [assistant.model_copy(update={"tool_calls": calls}), *results, handoff]
    transcript = [_user("older " * 3_000), *latest[:-1], handoff]

    compacted = _trim_older(transcript, latest[:-1])

    assert compacted.removed_messages == 2
    assert compacted.messages[1:] == latest[:-1]
    assert not any(part.type == "image" for message in compacted.messages for part in message.content)
    assert tool_result_delivery_sources(compacted.messages, deliveries) == deliveries


def test_unmarked_user_photo_and_copied_note_notice_are_not_tool_evidence(tmp_path):
    latest, deliveries = _batch(tmp_path, new_run_id(), "latest")
    ordinary = latest[-1].model_copy(deep=True)
    for part in ordinary.content:
        if part.media is not None:
            part.media.metadata.pop(TOOL_MODEL_ATTACHMENT_MARKER)
    transcript = [_user("older " * 3_000), *latest[:-1], ordinary]

    compacted = _trim_older(transcript, [ordinary])

    assert compacted.messages[1:] == [ordinary]
    assert tool_result_delivery_sources(compacted.messages, deliveries) == ()
    assert consume_page_capture_model_messages(compacted.messages) == compacted.messages


@pytest.mark.parametrize("limit_on", ["transcript_bytes", "context_tokens"])
@pytest.mark.parametrize("has_older_context", [False, True])
def test_over_budget_note_handoff_keeps_only_actual_calls_and_results(tmp_path, limit_on, has_older_context):
    batch, deliveries = _batch(tmp_path, new_run_id(), "latest")
    receipt_bytes = transcript_size_bytes(batch[:-1])
    max_bytes = receipt_bytes if limit_on == "transcript_bytes" else transcript_size_bytes(batch) + 10
    max_tokens = ceil(receipt_bytes / 3) if limit_on == "context_tokens" else ceil(max_bytes / 3)
    older = [_user("older context " * 1_000)] if has_older_context else []

    compacted = compact_transcript([*older, *batch], max_tokens=max_tokens, max_bytes=max_bytes, target_ratio=0.75)

    assert compacted.removed_messages == 1 + len(older)
    assert compacted.messages == batch[:-1]
    assert transcript_size_bytes(compacted.messages) <= max_bytes
    assert compacted.estimated_tokens <= max_tokens
    assert tool_result_delivery_sources(compacted.messages, deliveries) == deliveries


def test_exactly_fitting_note_batch_takes_priority_over_older_summary(tmp_path):
    batch, _ = _batch(tmp_path, new_run_id(), "latest")
    limit = transcript_size_bytes(batch)
    compacted = compact_transcript(
        [_user("older context " * 1_000), *batch],
        max_tokens=ceil(limit / 3), max_bytes=limit, target_ratio=0.75,
    )

    assert compacted.removed_messages == 1
    assert compacted.messages == batch


def test_over_budget_receipts_cannot_be_split_or_claimed_fit(tmp_path):
    batch, _ = _batch(tmp_path, new_run_id(), "latest")
    budget = budget_request_context(
        fixed_messages=(), transcript=batch, tools=(), max_context_tokens=350,
        reserved_output_tokens=50, max_transcript_bytes=2_000, target_ratio=0.75,
    )

    assert budget.compaction.messages == batch[:-1]
    assert budget.compaction.removed_messages == 1
    assert not budget.fits
