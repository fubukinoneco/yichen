from __future__ import annotations

import asyncio
from contextlib import closing
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path
import sqlite3
from types import SimpleNamespace

import pytest
from PIL import Image

from core.beichen_hub import RuntimeStateConfig, RuntimeStateService, SameActorConfirmationPolicy
from core.beichen_hub.capabilities.execution_evidence import ToolExecutionOriginKind
from core.beichen_hub.connectors.native import NativeInteractionConnector
from core.beichen_hub.contracts import (
    AttachmentContentPart, AttachmentLocator, AttachmentReference, HubResponse, HubRunStatus, InteractionKind,
    PendingInteraction, new_invocation_id,
)
from core.beichen_hub.contracts.capability import HISTORY_ORIGINAL_DIGEST
from core.beichen_hub.contracts.response import ResponseAttachmentItem
from core.beichen_hub.conversation_context import ConversationContext, native_dialogue_scope
from core.beichen_hub.conversation_history import ConversationHistoryStore, DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, history_attachment
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.delivery import ResponseDeliveryService
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.experience_journal import ExperienceJournalConfig, ExperienceJournalService
from core.beichen_hub.historical_attachments import HistoricalAttachments, HISTORY_OWNER_SCOPE, QQ_HISTORY_ORIGINAL
from core.beichen_hub.information_control import InformationControlService
from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge

from .test_napcat_reply_ingress import Socket, activate, event, make_server, ok, seg, text


OWNER, WORKSPACE = "source-person", "source-workspace"


@pytest.fixture
def storage(tmp_path):
    data = tmp_path / "data"
    artifacts = data / "artifacts"
    artifacts.mkdir(parents=True)
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(data / "state")))
    state.start()
    history = ConversationHistoryStore(data)
    try:
        def reader():
            return HistoricalAttachments(owner=OWNER, data_root=data, state_directory=data / "state", artifacts_root=artifacts,
                                         repository=state.run_repository, outbox=state.response_outbox, native_history=lambda: history,
                                         information_repository=state.information_control, channel_path=state.information_adapter.channel_path)

        yield data, state, history, reader
    finally:
        state.stop()


def _session(history):
    binding = history.mutate_native_session(
        source_workspace_id=WORKSPACE, actor_id=OWNER, operation="create",
        request={"mutation_id": "a" * 32, "target": {"kind": "beichen"}, "title": "History test"},
    )["session"]
    return binding["session"]["conversation_id"], binding["revision"]


def _native(session, name, *attachments, owner=OWNER, workspace=WORKSPACE):
    scope = {"owner_id": owner, "principal_id": "desktop-device-principal", "workspace_id": workspace,
             "desktop_session_id": session, "desktop_worker_generation": 2}
    captured = []
    NativeInteractionConnector().submit_text(
        None, text=name, channel_id="unused", model_id="unused", session_id=session, workspace_id=workspace,
        actor_id=owner, external_event_id=name, trusted_host_scope=scope, attachments=list(attachments),
        event_submitter=lambda value: captured.append(value) or SimpleNamespace(model_dump=lambda **_: {}),
    )
    return captured[0]


def _register(state, inbound):
    return state.run_repository.register_event(inbound, scheduling_key=scheduling_key_for_event(inbound),
                                               confirmation_policy=SameActorConfirmationPolicy())


def _record(history, event, role, *attachments):
    request = event.source.external_event_id
    history.record_message(workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id=OWNER,
                           session_id=event.session.session_id, message_id=f"{request}:{role}", request_id=request,
                           role=role, text=role, attachments=[history_attachment(item) for item in attachments])


def _png():
    output = BytesIO()
    with Image.new("RGB", (9, 7), (31, 177, 91)) as image:
        image.save(output, "PNG")
    return output.getvalue()


def _ref(path, mime="image/png", kind="image", **metadata):
    return AttachmentReference(filename=path.name, size_bytes=path.stat().st_size, media_type=kind, mime_type=mime,
                               locators=[AttachmentLocator(kind="local_path", value=str(path), temporary=True)],
                               metadata=metadata)


def _tool_context(caller, *, origin=ToolExecutionOriginKind.MODEL):
    return SimpleNamespace(trigger_event=caller, root_event=caller, current_execution_id="host-execution",
                           is_cancelled=lambda: False, execution_caller_binding=lambda: SimpleNamespace(origin_kind=origin))


def test_native_exact_role_owner_and_expiry_with_a_real_durable_run(storage):
    data, state, history, reader = storage
    originals = reader()
    session, revision = _session(history)
    path = data / "artifacts" / "original.png"
    raw = _png()
    path.write_bytes(raw)
    image = _ref(path)
    tool_image = _ref(path, beichen_one_time_page_capture=True)
    first = _native(session, "message-one", image, tool_image)
    duplicate_image = _native(session, "message-two", image)
    next_event = _native(session, "message-three")
    for event, attachments in ((first, [image, tool_image]), (duplicate_image, [image])):
        _register(state, event)
        _record(history, event, "user", *attachments)
        originals.remember_inbound(event, visible_ids={item.attachment_id for item in attachments})
    with closing(sqlite3.connect(originals._cache.path)) as db:
        assert db.execute("SELECT count(*), sum(length(data)) FROM original_bytes").fetchone() == (1, len(raw))
        assert db.execute("SELECT count(*) FROM originals").fetchone() == (2,)
    path.unlink()
    originals = reader()
    source_id = str(first.event_id)
    arguments = {"source_id": source_id, "attachment_id": image.attachment_id}
    listed, = originals.describe(source_id, caller=next_event)
    assert listed["attachment_id"] == image.attachment_id and str(path) not in json.dumps(listed)
    assert originals.describe(source_id, caller=_native(session, "other-actor", owner="foreign-person")) == []
    assert originals.describe(source_id, caller=_native(session, "other-workspace", workspace="foreign-workspace")) == []
    selected = originals.execute(arguments, _tool_context(next_event))
    assert selected.output["status"] == "selected_original"
    assert str(path) not in json.dumps(selected.model_attachments[0].model_dump(mode="json"))
    assert originals.execute(arguments, _tool_context(next_event, origin=ToolExecutionOriginKind.UI))["status"] == "unavailable"
    assert originals.original_image(source_id, image.attachment_id, caller=next_event, mime="image/png", maximum=4096) == raw
    assert originals.original_image(source_id, tool_image.attachment_id, caller=next_event, mime="image/png", maximum=4096) is None
    assert originals.original_image(source_id, image.attachment_id, caller=next_event, mime="image/jpeg", maximum=4096) is None
    with closing(sqlite3.connect(originals._cache.path)) as db, db:
        db.execute("UPDATE original_bytes SET data=?", (b"x" * len(raw),))
    assert originals.original_image(source_id, image.attachment_id, caller=next_event, mime="image/png", maximum=4096) is None
    with closing(sqlite3.connect(originals._cache.path)) as db, db:
        db.execute("UPDATE original_bytes SET data=?", (raw,))
        db.execute("UPDATE originals SET expires_at=0 WHERE source_id=?", (source_id,))
    assert originals.execute(arguments, _tool_context(next_event))["status"] == "original_unavailable"
    history.mutate_native_session(
        source_workspace_id=WORKSPACE, actor_id=OWNER, operation="close",
        request={"mutation_id": "b" * 32, "session": {"authority": "native", "source_workspace_id": WORKSPACE,
                                                    "conversation_id": session},
                 "expected_revision": revision},
    )
    assert originals.describe(str(duplicate_image.event_id), caller=next_event) == []
    originals.revoke_native_history(OWNER, WORKSPACE, session)
    with closing(sqlite3.connect(originals._cache.path)) as db:
        assert db.execute("SELECT count(*) FROM original_bytes").fetchone() == (0,)


def test_legacy_digested_owner_text_and_delivered_assistant_attachment(storage):
    data, state, history, reader = storage
    originals = reader()
    session, _ = _session(history)
    selected = data / "submitted-media"
    selected.mkdir()
    initial = data / "artifacts" / "kept.txt"
    content = "right original line\n" * 300
    initial.write_bytes(content.encode())
    source_file = _ref(initial, "text/plain", "file", transfer_id="transfer-original")
    legacy = _native(session, "legacy-message", source_file)
    registered = _register(state, legacy)
    state.run_repository.claim_for_execution(registered.run_id, generation=1, lease_id="legacy-test-lease")
    _record(history, legacy, "user", source_file)
    retained_name = source_file.attachment_id + "--transfer-original--kept.txt"
    retained = selected / retained_name
    initial.replace(retained)
    (selected / f"{source_file.attachment_id}.json").write_text(json.dumps({
        "version": 2, "owner": "yichen.conversation.selected-media.v1", "person_id": OWNER, "source_name": retained_name,
        "blob": {"kind": "file", "attachment": {"attachment_id": source_file.attachment_id, "transfer_id": "transfer-original"},
                 "file_ref": {"sha256": sha256(content.encode()).hexdigest(), "mime_type": "text/plain",
                              "byte_length": len(content.encode())}},
    }), encoding="utf-8")
    caller = _native(session, "follow-up")
    args = {"source_id": str(legacy.event_id), "attachment_id": source_file.attachment_id}
    page = originals.execute(args, _tool_context(caller))
    assert page["status"] == "text_read" and page["next_text_offset"] == 3072
    tail = originals.execute({**args, "text_offset": page["next_text_offset"]}, _tool_context(caller))
    assert page["text"] + tail["text"] == content and tail["next_text_offset"] is None
    retained.write_bytes(b"x" * len(content.encode()))
    assert originals.execute(args, _tool_context(caller))["status"] == "original_unavailable"

    path = data / "artifacts" / "delivered.png"
    raw = _png()
    path.write_bytes(raw)
    attachment = _ref(path)
    delivery = ResponseDeliveryService(state.response_outbox)
    delivery.bind_result_observer(originals.remember_delivered)
    response = HubResponse(run_id=registered.run_id, inbound_event_id=legacy.event_id, sequence=1, kind="final",
                           reply_target=legacy.reply_target, items=[ResponseAttachmentItem(attachment=attachment)])
    _record(history, legacy, "assistant", attachment)
    delivery.publish(response, emission_key="actually-sent-original")
    assert originals.describe(response.response_id, caller=caller) == []
    leased = delivery.claim_any(consumer_id="fixture")
    delivery.ack(response.response_id, consumer_id=leased.consumer_id, lease_id=leased.lease_id)
    path.unlink()
    assert originals.original_image(response.response_id, attachment.attachment_id, caller=caller, mime="image/png", maximum=4096) == raw
    assert originals.original_image(legacy.event_id, attachment.attachment_id, caller=caller, mime="image/png", maximum=4096) is None


def test_supplement_and_its_delivered_image_belong_to_the_supplement_not_the_first_message(storage):
    from base64 import b64decode

    from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter
    from .test_native_media_qa023 import frozen_test_routes, invoke_primary

    data, state, history, reader = storage
    session, _ = _session(history)
    first = _native(session, "first-message")
    run_id = _register(state, first).run_id
    _record(history, first, "user")
    claimed = state.run_repository.claim_for_execution(run_id, generation=1, lease_id="before-input")
    pending = PendingInteraction(kind=InteractionKind.INPUT, requested_by_invocation_id=new_invocation_id(),
                                 prompt="Which picture?")
    state.run_repository.replace_state(
        run_id, expected_revision=claimed.state.revision,
        state=claimed.state.transition(HubRunStatus.WAITING_FOR_INPUT, pending_interaction=pending),
    )
    path = data / "artifacts" / "provided.png"
    raw = _png()
    path.write_bytes(raw)
    image = _ref(path)
    submitted = NativeInteractionConnector().submit_interaction(
        None, run_id=run_id, interaction_id=pending.interaction_id, interaction_kind=InteractionKind.INPUT,
        text="This picture", channel_id="unused", model_id="unused", session_id=session, workspace_id=WORKSPACE,
        actor_id=OWNER, external_event_id="supplement", attachments=[image],
        trusted_host_scope=first.source.metadata["beichen_trusted_host_scope"],
        event_submitter=lambda event: _register(state, event),
    )
    assert submitted["resumed"] and submitted["run_id"] == run_id
    second = state.run_repository.claim_for_execution(run_id, generation=1, lease_id="after-input").trigger_event
    current = CurrentContentAdapter().to_user_message(second)
    run, _ = frozen_test_routes(data, first)
    run.run_state.run_id = run_id
    run.trigger_event = second
    sent = invoke_primary(run, [current]).input.messages[0]
    [original] = [part for part in sent.content if part.type == "image"]
    assert b64decode(original.media.sources[0].value, validate=True) == raw
    for stale in (first, second.model_copy(update={"payload": second.payload.model_copy(update={"run_id": "other"})}),
                  second.model_copy(update={"source": _native(session, "wrong", owner="different").source})):
        run.trigger_event = stale
        refused = invoke_primary(run, [current]).input.messages[0]
        assert not any(part.type == "image" for part in refused.content)
        assert any("current_attachment_authority_unavailable" in part.text for part in refused.content)
    _record(history, second, "user", image)
    originals = reader()
    originals.remember_inbound(second, visible_ids={image.attachment_id})
    result = _ref(path)
    delivery = ResponseDeliveryService(state.response_outbox)
    delivery.bind_result_observer(originals.remember_delivered)
    response = HubResponse(run_id=run_id, inbound_event_id=second.event_id, sequence=1, kind="final",
                           reply_target=second.reply_target, items=[ResponseAttachmentItem(attachment=result)])
    _record(history, second, "assistant", result)
    delivery.publish(response, emission_key="reply-to-supplement")
    caller = _native(session, "after-response")
    assert not originals.describe(response.response_id, caller=caller)
    leased = delivery.claim_any(consumer_id="fixture")
    delivery.ack(response.response_id, consumer_id=leased.consumer_id, lease_id=leased.lease_id)
    path.unlink()
    _record(history, caller, "user")
    reopened = reader()
    projection = ConversationContext(
        state.information_control, delivery.inspect, native_history=lambda: history,
        find_native_run=state.run_repository.find_by_deduplication_key, inspect_run_responses=delivery.inspect_run,
        describe_attachments=reopened.describe,
    )
    for role, source_id, attachment in (("user", second.event_id, image), ("assistant", response.response_id, result)):
        assert reopened.original_image(source_id, attachment.attachment_id, caller=caller, mime="image/png", maximum=4096) == raw
        assert not reopened.original_image(first.event_id, attachment.attachment_id, caller=caller, mime="image/png", maximum=4096)
        assert not reopened.describe(source_id, caller=_native(session, "wrong-owner", owner="different"))
        row = {"request_id": "supplement", "role": role, "attachment_ids": [attachment.attachment_id]}
        [item] = projection._native_attachments(caller, native_dialogue_scope(caller), row)
        assert (item["source_id"], item["attachment_id"]) == (source_id, attachment.attachment_id)
        assert not projection._native_attachments(caller, native_dialogue_scope(caller), {**row, "request_id": "first-message"})
    assert reopened.native_note_input(image.attachment_id, caller=caller)[0] == image


def test_passive_qq_retains_its_locally_materialized_original_without_reply_or_cdn_fetch(storage):
    data, state, history, reader = storage
    raw = _png()
    local = data / "qq-export"
    local.mkdir()
    payload = local / "owned.png"
    payload.write_bytes(raw)

    async def exercise():
        server, captured = make_server(data, settings={"reply": {"private_always_reply": False},
                                                       "media": {"image_allowed_roots": [str(local)]}})
        server._retain_conversation_originals = True
        socket = Socket(server, {"get_image": lambda _: ok({"file": str(payload), "file_size": len(raw)})})
        activate(server, socket)

        async def no_cdn(*args, **kwargs):
            raise AssertionError("passive ingress must not fetch a reported CDN image")

        server._with_current_cdn_images = no_cdn
        assert await server._process_event(socket, event(text("heard but not answered"), seg("image", file="owned.png", file_size=len(raw))))
        inbound, = captured
        assert inbound.execution is None and inbound.reply_target is None
        assert all(name not in {"send_private_msg", "send_group_msg"} for name, _ in socket.actions)
        attachment, = [part.attachment for part in inbound.payload.content if isinstance(part, AttachmentContentPart)]
        assert attachment.metadata[QQ_HISTORY_ORIGINAL] == str(inbound.event_id)
        # Trusted host scope alone, not a QQ peer identity, determines Beichen's local read authority.
        forged = inbound.model_copy(update={"source": inbound.source.model_copy(update={"metadata": {
            **inbound.source.metadata, HISTORY_OWNER_SCOPE: {"owner_id": OWNER, "workspace_id": WORKSPACE},
        }})})
        assert HISTORY_OWNER_SCOPE not in _SidecarYichenHostBridge._event_with_connector_host_scope(forged, {}).source.metadata
        trusted = _SidecarYichenHostBridge._event_with_connector_host_scope(inbound, {
            "history_owner_scope": {"owner_id": OWNER, "workspace_id": WORKSPACE},
        })
        admitted = _register(state, trusted)
        assert admitted.accepted
        reader().remember_inbound(trusted)
        payload.unlink()
        Path(attachment.locators[0].value).unlink()
        session, _ = _session(history)
        native = _native(session, "desktop-followup")
        originals = reader()
        assert originals.original_image(trusted.event_id, attachment.attachment_id, caller=native, mime="image/png", maximum=4096) == raw

        journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(data / "journal")))
        information = InformationControlService(state.information_control, journal, adapter=state.information_adapter)
        journal.start()
        information.start()
        try:
            state.run_repository.claim_for_execution(admitted.run_id, generation=1, lease_id="m01-passive-source")
            received = information.prepare_inbound(trusted, admitted.run_id).final_information
            thought = information.record_model_thought(
                event=trusted, run_id=admitted.run_id, invocation_id="not-an-attachment-source",
                reasoning="an internal observation", provider_channel_id="fixture", provider_model_id="fixture",
            )
            assert thought is not None
            platform_id = received.source_proof.external_message_id
            assert received.information_id not in {trusted.event_id, platform_id}
            m01_args = {"source_kind": "m01_information", "source_id": received.information_id}
            listed = originals.execute(m01_args, _tool_context(native))
            saved, = listed["attachments"]
            assert (saved["source_id"], saved["attachment_id"]) == (trusted.event_id, attachment.attachment_id)
            read_args = {**m01_args, "attachment_id": saved["attachment_id"]}
            selected = originals.execute(read_args, _tool_context(native))
            assert selected.output["status"] == "selected_original"
            image, = selected.model_attachments
            assert image.attachment.locators[0].value == trusted.event_id
            assert image.attachment.metadata[HISTORY_ORIGINAL_DIGEST] == sha256(raw).hexdigest()
            assert originals.execute(read_args, _tool_context(_native(session, "other-owner", owner="other-owner")))["status"] == "unavailable"
            assert originals.execute(read_args, _tool_context(_native(session, "other-workspace", workspace="other-workspace")))["status"] == "unavailable"
            for wrong in (platform_id, trusted.event_id, thought.information_id):
                assert originals.execute({**read_args, "source_id": wrong}, _tool_context(native))["status"] == "unavailable"
        finally:
            information.stop()
            journal.stop()

    asyncio.run(exercise())


def test_qq_with_no_model_admission_records_passive_message_without_media_actions(tmp_path):
    async def exercise():
        server, captured = make_server(tmp_path, settings={"reply": {"private_always_reply": False}})
        server._retain_conversation_originals = True
        def unavailable():
            raise HubRuntimeError("fixture.no_model", "The fixture has no admitted model snapshot.")

        server._capture_model_snapshot = unavailable
        socket = Socket(server)
        activate(server, socket)
        assert await server._process_event(socket, event(text("quiet"), seg("image", file="remote-proof-only.png", file_size=1)))
        saved, = captured
        assert saved.execution is None and saved.reply_target is None
        assert socket.actions == []
        item, = [part.attachment for part in saved.payload.content if isinstance(part, AttachmentContentPart)]
        assert QQ_HISTORY_ORIGINAL not in item.metadata

    asyncio.run(exercise())
