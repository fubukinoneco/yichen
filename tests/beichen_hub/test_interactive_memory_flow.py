"""Generate real M01 experience pages for the isolated PostgreSQL acceptance."""

from __future__ import annotations

import json
import os
from copy import deepcopy
from pathlib import Path

import pytest

from core.beichen_hub import (
    CompositeContextProvider,
    HubResponseKind,
    ResponseTextItem,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
    adapt_chat_invocation,
    project_model_output,
)
from core.beichen_hub.connectors import (
    ConnectorRuntimeBridge,
    NapCatQQConnector,
    NapCatQQSettings,
    NapCatReplyConfig,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.delivery import ResponseDeliveryService
from core.beichen_hub.experience_journal import (
    ExperienceJournalConfig,
    ExperienceJournalService,
)
from core.beichen_hub.information_control import InformationControlService
from core.beichen_hub.prompting.manager import _represented_information_ids
from core.beichen_hub.prompting.modules.memory_context import render_memory_context
from core.beichen_hub.xingshi_graph.context_provider import HostFormalMemoryContextProvider
from core.llm_core import ChatMessage, ChatOutput, ContentPart, ReasoningOutputItem, TextOutputItem, ToolCall, ToolCallOutputItem

from .test_model_output_adapter import invocation_result
from .test_prompt_context import context_query


STAGE_ONE = "Stage alpha: I will inspect the inventory before changing anything."
STAGE_TWO = (
    "Stage beta: the inspection found the missing bolts. "
    + "Every numbered shelf remains accounted for. " * 20
    + "End-of-stage marker: shelf forty-seven is intact."
)
FINAL = "Final gamma: the inventory is reconciled and no stock was changed."
REPEATED = "The receiving window is Tuesday at 14:00."
SILENT = "Record-only delta: the loading bay is closed on Friday."
NOISE = "PRIVATE_PROTOCOL_TRACE_SENTINEL"
UNSENT = "UNDELIVERED_CANDIDATE_SENTINEL"


def test_real_delivery_pages_preserve_interactive_memory(tmp_path) -> None:
    runtime = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    runtime.start()
    journal.start()
    try:
        delivery = ResponseDeliveryService(runtime.response_outbox)
        information = InformationControlService(runtime.information_control, journal)
        delivery.bind_result_observer(information.record_response_delivery_result)
        information.start()
        connector = NapCatQQConnector(
            settings=NapCatQQSettings(reply=NapCatReplyConfig(refused_qq_ids=["20002"]))
        )

        def receive(index: int, actor: int, text: str, group: int = 10001):
            event = ConnectorRuntimeBridge().to_inbound_event(
                connector.information_from_onebot_event({
                    "post_type": "message",
                    "message_type": "group",
                    "message_id": index,
                    "group_id": group,
                    "user_id": actor,
                    "self_id": 30003,
                    "sender": {"user_id": actor, "card": f"Test actor {actor}"},
                    "message": [
                        {"type": "at", "data": {"qq": "30003"}},
                        {"type": "text", "data": {"text": text}},
                    ],
                })
            )
            submitted = runtime.run_repository.register_event(
                event,
                scheduling_key=scheduling_key_for_event(event),
                confirmation_policy=SameActorConfirmationPolicy(),
            )
            runtime.run_repository.claim_for_execution(
                submitted.run_id, generation=1, lease_id=f"memory-flow-{index}"
            )
            prepared = information.prepare_inbound(event, submitted.run_id)
            return event, submitted.run_id, prepared

        def say(event, run_id, sequence: int, text: str, *, tool=False, acknowledge=True):
            items = [ReasoningOutputItem(text=NOISE), TextOutputItem(text=text)]
            if tool:
                items.append(ToolCallOutputItem(tool_call=ToolCall(
                    call_id=f"call-{sequence}",
                    name="inventory.inspect",
                    arguments={"private_protocol": NOISE},
                )))
            output = adapt_chat_invocation(invocation_result(ChatOutput(items=items)))
            response = project_model_output(
                output, run_id=run_id, inbound_event_id=event.event_id,
                reply_target=event.reply_target, sequence=sequence,
            )
            assert response is not None
            assert response.kind == (HubResponseKind.PROGRESS if tool else HubResponseKind.FINAL)
            assert response.items == [ResponseTextItem(text=text)]
            emission_key = f"interactive-memory:{sequence}"
            delivery.publish(response, emission_key=emission_key)
            if acknowledge:
                leased = delivery.claim_any(consumer_id="memory-acceptance")
                assert leased is not None and leased.response.response_id == response.response_id
                delivered = delivery.ack(
                    response.response_id, consumer_id="memory-acceptance", lease_id=leased.lease_id
                )
                before = journal.page(limit=100).high_watermark
                # Replaying the same delivery must not create another expression.
                information.record_delivered_response(delivered)
                delivery.publish(response, emission_key=emission_key)
                assert journal.page(limit=100).high_watermark == before
            return response

        first, first_run, _ = receive(1, 20001, "Please inspect the inventory.")
        stage_one = say(first, first_run, 1, STAGE_ONE, tool=True)
        silent, _, silent_info = receive(2, 20002, SILENT)
        assert silent.source.metadata["reply_policy"] == "no_reply"
        assert silent_info.model_visible_information is None
        continuation, next_run, _ = receive(3, 20003, "Also check the numbered shelves.")
        stage_two = say(continuation, next_run, 1, STAGE_TWO, tool=True)
        final = say(continuation, next_run, 2, FINAL)
        repeat_one, repeat_one_run, repeat_one_info = receive(4, 20001, REPEATED)
        repeat_two, _, repeat_two_info = receive(5, 20003, REPEATED)
        receive(6, 20004, "Other-room epsilon: this must not enter the inventory context.", 10002)
        say(repeat_one, repeat_one_run, 1, UNSENT, acknowledge=False)

        page = journal.page(limit=100)
        snapshots = [entry.envelope.content.inline_snapshot for entry in page.items]
        expressions = [s for s in snapshots if s["category"] == "beichen_expression"]
        assert [s["information_id"] for s in expressions] == [
            stage_one.response_id, stage_two.response_id, final.response_id
        ]
        assert [s["content"][0]["text"] for s in expressions] == [STAGE_ONE, STAGE_TWO, FINAL]
        repeated = [s for s in snapshots if any(p.get("text") == REPEATED for p in s["content"])]
        assert len(repeated) == 2
        assert repeat_one.event_id != repeat_two.event_id
        assert {s["information_id"] for s in repeated} == {
            repeat_one_info.final_information.information_id,
            repeat_two_info.final_information.information_id,
        }
        assert len(snapshots) == 9
        serialized = page.model_dump_json(indent=2)
        assert NOISE not in serialized
        assert UNSENT not in serialized
        # Export the existing ExperiencePage contract, not a test-only envelope.
        destination = os.environ.get("YICHEN_INTERACTIVE_MEMORY_PAGE")
        if destination:
            Path(destination).write_text(serialized, encoding="utf-8")
    finally:
        journal.stop()
        runtime.stop()


def test_real_postgres_context_dedup_preserves_edited_and_compacted_sources() -> None:
    destination = os.environ.get("YICHEN_INTERACTIVE_MEMORY_RESULTS")
    if not destination:
        pytest.skip("requires the isolated PostgreSQL functional result artifact")
    path = Path(destination)
    results = json.loads(path.read_text(encoding="utf-8"))
    original = results["same_group_full_context"]
    original_stage = next(row for row in original["records"] if row["origin_m01_seq"] == 2)
    assert original_stage["memory_status"]["state"] == "complete"
    assert original_stage["memory_status"]["objective_report"] is None
    source_id = original_stage["source_identity"]["source"]["information_id"]
    live_message = ChatMessage(
        role="assistant", content=[ContentPart(type="text", text=STAGE_ONE)],
        context_source_information_id=source_id,
    )
    query = context_query().model_copy(update={
        "session_id": original_stage["path"]["activity_scope"],
        "excluded_information_ids": _represented_information_ids(None, [live_message], []),
    })

    class ActualPostgresResultBridge:
        def __init__(self, response):
            self.response = response

        def request(self, run_id, operation, payload):
            assert operation == "xingshi.business.query"
            assert payload["dataset"] == "formal_memory_context"
            assert payload["activity_scope"] == query.session_id
            return self.response

    def retrieve(response):
        provider = HostFormalMemoryContextProvider(ActualPostgresResultBridge(response))
        snapshot = CompositeContextProvider(
            providers=(provider,), max_characters=100_000,
        ).retrieve(query)
        assert provider.health()["status"] == "ready"
        assert len(snapshot.selected) == 8
        for selected in snapshot.selected:
            assert '"revision"' not in selected.fragment.content
            assert '"created_at_unix_ms"' not in selected.fragment.content
        return snapshot

    snapshot = retrieve(original)
    stage_fragment = next(
        item.fragment for item in snapshot.selected
        if item.fragment.metadata["source_information_id"] == source_id
    )
    assert stage_fragment.metadata["eligible_for_live_source_dedup"] is True
    rendered = render_memory_context(snapshot)
    assert STAGE_ONE not in rendered
    assert STAGE_TWO in rendered and FINAL in rendered and SILENT in rendered
    assert rendered.count(REPEATED) == 2

    compacted = snapshot.model_copy(update={
        "query": query.model_copy(update={
            "excluded_information_ids": _represented_information_ids(None, [], []),
        }),
    })
    assert STAGE_ONE in render_memory_context(compacted)

    edited = retrieve(results["edited_same_group_full_context"])
    edited_fragment = next(
        item.fragment for item in edited.selected
        if item.fragment.metadata["source_information_id"] == source_id
    )
    assert edited_fragment.metadata["eligible_for_live_source_dedup"] is False
    corrected_body = "Corrected alpha: the inventory inspection was deferred until Wednesday."
    assert corrected_body in render_memory_context(edited)
    results["python_host_context_dedup"] = {
        "status": "passed",
        "known_source_information_id": source_id,
        "original_revision": original_stage["revision"],
        "original_state": original_stage["memory_status"]["state"],
        "selected_records": len(snapshot.selected),
        "original_known_source_hidden": True,
        "other_stages_and_record_only_input_visible": True,
        "same_text_distinct_sources_retained": 2,
        "source_visible_after_history_compaction": True,
        "edited_revision_body_visible": corrected_body,
        "internal_revision_and_created_at_not_present_in_model_body": True,
    }
    path.write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding="utf-8")


@pytest.mark.parametrize("memory_type,kind,state", [
    ("outbound.beichen_expression", "attachment", "partial"),
    ("outbound.beichen_expression", "text", "conflict"),
    ("outbound.beichen_expression", "text", "damaged"),
    ("inbound.human_message", "text", "partial"),
])
def test_partial_expression_dedup_does_not_hide_other_content(memory_type, kind, state) -> None:
    destination = os.environ.get("YICHEN_INTERACTIVE_MEMORY_RESULTS")
    if not destination:
        pytest.skip("requires the isolated PostgreSQL functional result artifact")
    results = json.loads(Path(destination).read_text(encoding="utf-8"))
    response = deepcopy(results["same_group_full_context"])
    record = next(row for row in response["records"] if row["origin_m01_seq"] == 2)
    record["memory_type"] = memory_type
    record["memory_status"] = {"state": state, "objective_report": {"reason": "negative guard fixture"}}
    if kind == "attachment":
        record["body_parts"] = [{
            "kind": "attachment", "part_id": "attachment-guard", "media_type": "image",
            "durable_reference": "synthetic-attachment-guard",
        }]
    query = context_query().model_copy(update={
        "excluded_information_ids": [record["source_identity"]["source"]["information_id"]],
    })

    class GuardBridge:
        def request(self, run_id, operation, payload):
            return response

    snapshot = CompositeContextProvider(
        providers=(HostFormalMemoryContextProvider(GuardBridge()),), max_characters=100_000,
    ).retrieve(query)
    selected = next(item.fragment for item in snapshot.selected
                    if item.fragment.metadata["canonical_memory_id"] == record["canonical_memory_id"])
    assert selected.metadata["eligible_for_live_source_dedup"] is False
    assert record["canonical_memory_id"] in render_memory_context(snapshot)


def test_real_restore_error_preserves_other_context_and_dedup() -> None:
    destination = os.environ.get("YICHEN_INTERACTIVE_MEMORY_RESULTS")
    if not destination:
        pytest.skip("requires the isolated PostgreSQL functional result artifact")
    path = Path(destination)
    results = json.loads(path.read_text(encoding="utf-8"))
    response = results["restore_error_same_group_context"]
    stage = next(row for row in response["records"] if row["origin_m01_seq"] == 5)
    source_id = stage["source_identity"]["source"]["information_id"]
    query = context_query().model_copy(update={"excluded_information_ids": [source_id]})

    class RestoreContextBridge:
        def request(self, run_id, operation, payload):
            return response

    snapshot = CompositeContextProvider(
        providers=(HostFormalMemoryContextProvider(RestoreContextBridge()),), max_characters=100_000,
    ).retrieve(query)
    assert len(snapshot.selected) == 7
    rendered = render_memory_context(snapshot)
    assert STAGE_TWO not in rendered
    assert FINAL in rendered and SILENT in rendered
    assert "Corrected alpha:" in rendered
    error_rows = [row for row in results["restore_error_formal_page"]["records"]
                  if row.get("record_kind") == "restore_error"]
    assert len(error_rows) == 1
    assert error_rows[0]["record_id"] not in rendered
    results["python_restore_error_context"] = {
        "status": "passed", "human_restore_placeholders": 1,
        "automatic_context_records": 7, "known_unmodified_stage_deduplicated": True,
        "other_stages_and_record_only_input_preserved": True,
    }
    path.write_text(json.dumps(results, ensure_ascii=False, indent=2), encoding="utf-8")
