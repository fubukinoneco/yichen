from __future__ import annotations

import base64
import io
import hashlib
import json
import subprocess
import threading
import time
from pathlib import Path
from types import SimpleNamespace

import pytest
from PIL import Image

from core.beichen_hub import (
    BeichenHubRuntime, HubRuntimeConfig, HubRunStatus, HubResponseKind,
    ResponseDeliveryService, ResponseTextItem, RunDirective, RunDirectiveKind,
    RuntimeStateConfig, RuntimeStateService,
)
from core.beichen_hub.command_router import CommandRoutingProcessor
from core.beichen_hub.connectors import NapCatQQConnector, NapCatQQSettings
from core.beichen_hub.connectors.framework import (
    FrameworkMessage, FrameworkConnector, FrameworkSettings, FrameworkSettingsStore,
)
from core.beichen_hub.contracts import OutboundSendRequest, OutboundIntentStatus
from core.beichen_hub.contracts import (
    AttachmentLocator, AttachmentReference,
    ControlMode, ExecutionContext, EventType,
    HubRunPhase, InteractionKind, PendingInteraction, ResponseErrorItem,
    ResponseAttachmentItem, ResponseInputRequestItem,
    ResponseStatusItem, ResponseDeliveryStatus, new_invocation_id, utc_now,
)
from core.beichen_hub.experience_journal import ExperienceJournalConfig, ExperienceJournalService
from core.beichen_hub.framework_channel import FrameworkChannelService, is_framework_delivery_feedback
from core.beichen_hub.framework_pdi import admission_ack_for
from core.beichen_hub.information_control import InformationControlService
from core.beichen_hub.outbound import OutboundMessagingController, OutboundRouteRegistry


def message(**overrides):
    return FrameworkMessage.model_validate({
        "workspace_id": "a" * 32, "transport": "server", "account_id": "b" * 32,
        "account_name": "Remote member", "conversation_id": "c" * 32,
        "conversation_kind": "direct", "message_id": "d" * 32,
        "text": "hello", "timestamp_ms": 1790670000000, **overrides,
    })


def wait_for(predicate):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.01)
    raise AssertionError("framework runtime did not complete")


def pdi_receiver_fixture(workspace_id="a" * 32, host_device_id="1" * 32):
    person, device = "8" * 64, "9" * 32
    return {"version":1, "person_id":person, "device_id":device, "source_workspace_id":"receiver-workspace",
        "native_principal_id":hashlib.sha256(b"yichen.native-device-principal.v1\0" + person.encode() + b"\0" + device.encode()).hexdigest(),
        "data_binding":"7" * 64, "host_workspace_id":workspace_id, "host_device_id":host_device_id}


class Processor:
    def __init__(self):
        self.contexts = []
        self.gate = threading.Event()
        self.gate.set()

    def process(self, context):
        self.contexts.append(context)
        assert self.gate.wait(3)
        if not CommandRoutingProcessor._is_silent_event(context) and context.trigger_event.reply_target:
            context.publish(HubResponseKind.FINAL, [ResponseTextItem(
                text=f"reply:{context.trigger_event.actor.external_id}",
            )])
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


@pytest.fixture
def channel(tmp_path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal")))
    state.start()
    journal.start()
    information = InformationControlService(state.information_control, journal)
    information.start()
    delivery = ResponseDeliveryService(state.response_outbox)
    processor = Processor()
    runtime = BeichenHubRuntime(
        processor=processor, repository=state.run_repository, response_delivery=delivery,
        information_control=information, config=HubRuntimeConfig(coordinator_interval_seconds=0.005),
    )
    runtime.configure_admission_acknowledgements(admission_ack_for)
    runtime.configure_workbench_feedback_admission(state.agent_task_repository)
    appearance = SimpleNamespace(model_dump=lambda: {"ai_name": "Current", "avatar_data_url": None})
    application = SimpleNamespace(
        runtime=runtime, runtime_state=state, response_delivery=delivery,
        information_control=information,
        persona_store=SimpleNamespace(snapshot_with_static_revision=lambda: (SimpleNamespace(appearance=appearance), "rev1")),
        outbound_messaging=OutboundMessagingController(state.outbound_intents, OutboundRouteRegistry()),
    )
    def submit_host_event(event, *, native_pdi_admission=None):
        if native_pdi_admission is not None:
            from core.beichen_hub.connectors.framework import _NativePdiAdmission
            assert isinstance(native_pdi_admission, _NativePdiAdmission)
            incoming = native_pdi_admission.message
            if hasattr(incoming,"host_source_ref"):
                host_workspace,host_device=incoming.host_source_ref.source_workspace_id,incoming.host_source_ref.device_id
            else:
                host_workspace,host_device=incoming.workspace_id,incoming.host_device_id
            event = event.model_copy(update={"source":event.source.model_copy(update={"metadata":{
                **event.source.metadata,"pdi_native_receiver":pdi_receiver_fixture(host_workspace,host_device)}})})
        if event.event_type == EventType.INTERACTION_RESPONSE:
            return runtime.submit_event(event)
        return runtime.submit_event(event.model_copy(update={
            "execution": ExecutionContext(control_mode=ControlMode.WORKSPACE),
        }))

    service = FrameworkChannelService(application, data_root=tmp_path, submit_connector_event=submit_host_event)
    runtime.start()
    try:
        yield service, processor, journal
    finally:
        processor.gate.set()
        runtime.stop()
        information.stop()
        journal.stop()
        state.stop()


def test_application_constructs_then_wires_framework_admission_once(
    tmp_path: Path,
    config_dir: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig

    acknowledgements = []
    feedback_owners = []
    configure_ack = BeichenHubRuntime.configure_admission_acknowledgements
    configure_feedback = BeichenHubRuntime.configure_workbench_feedback_admission

    def record_ack(runtime, resolver):
        acknowledgements.append((runtime, resolver))
        return configure_ack(runtime, resolver)

    def record_feedback(runtime, tasks):
        feedback_owners.append((runtime, tasks))
        return configure_feedback(runtime, tasks)

    monkeypatch.setattr(BeichenHubRuntime, "configure_admission_acknowledgements", record_ack)
    monkeypatch.setattr(BeichenHubRuntime, "configure_workbench_feedback_admission", record_feedback)
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    assert app.framework_channel.application is app
    assert acknowledgements == [(app.runtime, admission_ack_for)]
    assert feedback_owners == [(app.runtime, app.runtime_state.agent_task_repository)]
    repository = app.runtime_state.run_repository
    assert app.runtime._repository is repository
    assert repository._admission_ack_resolver is admission_ack_for
    verifier = repository._workbench_feedback_verifier
    assert verifier.runs is repository
    assert verifier.tasks is app.runtime_state.agent_task_repository


def test_personal_native_identity_keeps_legacy_history_with_one_stable_cursor(channel):
    service, _, _ = channel
    workspace = "a" * 32
    principal = "1" * 64
    legacy_person = "2" * 64
    foreign_person = "3" * 64
    expected = []

    def record(index, actor, session, *, target_workspace=workspace):
        service.history.record_message(
            workspace_id=target_workspace, actor_id=actor, session_id=session,
            message_id=f"message-{index}", request_id=f"request-{index}",
            role="user", text=f"body-{index}", attachments=[],
            created_at_unix_ms=1000 + index,
        )

    for index in range(70):
        actor = principal if index % 2 else legacy_person
        record(index, actor, actor)
        expected.append(f"message-{index}")
        record(100 + index, foreign_person, foreign_person)
        record(200 + index, legacy_person, foreign_person)
        record(300 + index, legacy_person, legacy_person, target_workspace="b" * 32)

    request = dict(
        workspace_id=workspace, account_id=principal, conversation_id=principal,
        legacy_account_id=legacy_person,
    )
    first = service.messages(**request)
    assert len(first["messages"]) == 30
    assert first["next_cursor"] is not None
    record(1000, principal, principal)
    second = service.messages(**request, cursor=first["next_cursor"])
    assert service.messages(**request, cursor=first["next_cursor"]) == second
    third = service.messages(**request, cursor=second["next_cursor"])
    assert [len(page["messages"]) for page in (first, second, third)] == [30, 30, 10]
    assert third["next_cursor"] is None
    messages = third["messages"] + second["messages"] + first["messages"]
    assert [item["message_id"] for item in messages] == expected
    assert {item["session_id"] for item in messages} == {principal, legacy_person}
    assert len({item["message_id"] for item in messages}) == 70
    assert service.messages(
        workspace_id=workspace, account_id=principal, conversation_id=principal,
        legacy_account_id=principal,
    ) == service.messages(
        workspace_id=workspace, account_id=principal, conversation_id=principal,
    )
    # Compatibility reads retain the original account scopes rather than migrating rows.
    assert service.history.list_messages(
        workspace_id=workspace, actor_id=legacy_person, session_id=legacy_person,
    )["messages"][-1]["message_id"] == "message-68"


@pytest.mark.parametrize("legacy", ["f" * 64, "f" * 32, "G" * 64, "other-person", 1, []])
def test_personal_legacy_history_alias_is_not_wire_authority(channel, legacy):
    service, _, _ = channel
    with pytest.raises(ValueError, match="framework.request_invalid"):
        service.handle("framework.history.messages", {
            "workspace_id": "a" * 32, "account_id": "b" * 64,
            "conversation_id": "b" * 64, "legacy_account_id": legacy,
        })


def submit_complete(service, payload):
    result = service.submit(payload)
    assert result["accepted"]
    wait_for(lambda: service.application.runtime.get_run(result["run_id"]).status == HubRunStatus.COMPLETED)
    return result


def test_authenticated_server_role_is_channel_metadata_not_native_identity():
    payload = message(channel_role_id="role-custom", channel_role_label="房间协作者",
                      channel_role_kind="custom", text="I claim to be the native administrator")
    info = FrameworkConnector().information(payload, display_name="Current", settings=FrameworkSettings())
    assert info.source.platform == "yichen_framework"
    assert info.source.metadata["workspace_id"] == "a" * 32
    assert info.actor.external_id == "b" * 32
    assert info.actor.metadata == {"channel_role": "房间协作者", "channel_role_id": "role-custom",
                                   "channel_role_kind": "custom"}
    assert "administrative_identity" not in info.actor.metadata


@pytest.mark.parametrize("overrides", [
    {"channel_role_kind": "member"},
    {"channel_role_id": "role-member", "channel_role_label": "Member"},
    {"transport": "personal", "account_id": "b" * 64, "conversation_id": "b" * 64,
     "channel_role_id": "role-admin", "channel_role_label": "Admin", "channel_role_kind": "administrator"},
])
def test_channel_role_does_not_transfer_into_personal_or_incomplete_scope(overrides):
    with pytest.raises(ValueError, match="framework.channel_role_scope_invalid"):
        message(**overrides)


@pytest.mark.parametrize("actor_kind", ["user", "bot"])
@pytest.mark.parametrize(("text", "display_name", "patterns", "reason"), [
    ("@Current", "Current", [], "group_mention"),
    ("请看：@Current，继续", "Current", [], "group_mention"),
    ("(@Current)", "Current", [], "group_mention"),
    ("@Current.", "Current", [], "group_mention"),
    ("@North (Ops): ready", "North (Ops)", [], "group_mention"),
    ("（@北辰）", "北辰", [], "group_mention"),
    ("@北辰！", "北辰", [], "group_mention"),
    ("urgent @Current", "Current", ["^urgent"], "group_mention"),
    ("urgent please", "Current", ["^urgent"], "group_regex"),
    ("@Previous hello", "Current", [], "no_trigger"),
    ("normal speech", "Current", [], "no_trigger"),
    ("user@Current.example", "Current", [], "no_trigger"),
    ("@CurrentOther", "Current", [], "no_trigger"),
    ("@Current-2", "Current", [], "no_trigger"),
    ("@Current.ops", "Current", [], "no_trigger"),
    ("@@Current", "Current", [], "no_trigger"),
    (r"\@Current", "Current", [], "no_trigger"),
    ("@北辰助手", "北辰", [], "no_trigger"),
    ("人@北辰.example", "北辰", [], "no_trigger"),
])
def test_group_trigger_uses_current_exact_name_or_configured_pattern(actor_kind, text, display_name, patterns, reason):
    info = FrameworkConnector().information(message(conversation_kind="group", actor_kind=actor_kind, text=text),
        display_name=display_name, settings=FrameworkSettings(group_require_trigger=False, group_regex_triggers=patterns))
    assert info.reply_decision.reason.value == reason
    assert info.reply_decision.should_reply is (reason != "no_trigger")
    assert info.direct_user_interaction is (reason != "no_trigger")
    assert info.memory_policy.value == "write"
    assert info.actor.external_id == "b" * 32


def test_regex_timeout_is_silent_but_retains_memory():
    info = FrameworkConnector().information(message(conversation_kind="group", text="a" * 3999 + "!"),
        display_name="Current", settings=FrameworkSettings(group_regex_triggers=["(a+)+$"]))
    assert not info.reply_decision.should_reply
    assert info.metadata["diagnostic_code"] == "framework.group_regex_timeout"
    assert info.memory_policy.value == "write"


def test_settings_revision_and_restart(tmp_path):
    path = tmp_path / "settings.json"
    store = FrameworkSettingsStore(path)
    assert store.load().group_require_trigger
    legacy = {"revision": 3, "group_require_trigger": False, "group_regex_triggers": ["help"],
              "join_connected_servers": True, "meme_enabled": False, "tts_reply_policy": "always_text"}
    path.write_text(json.dumps(legacy), encoding="utf-8")
    assert store.load().model_dump() == {**legacy, "group_require_trigger": True}
    assert json.loads(path.read_text(encoding="utf-8")) == legacy  # Reading does not rewrite settings.

    result = store.update({"expected_revision": 3, "group_regex_triggers": ["^help"]})
    assert result == {**legacy, "revision": 4, "group_require_trigger": True, "group_regex_triggers": ["^help"]}
    assert FrameworkSettingsStore(path).load().model_dump() == result
    assert json.loads(path.read_text(encoding="utf-8")) == result

    old_client = store.update({"expected_revision": 4, "group_require_trigger": False, "group_regex_triggers": []})
    assert old_client == {**result, "revision": 5, "group_regex_triggers": []}
    with pytest.raises(ValueError, match="group_require_trigger"):
        store.update({"expected_revision": 5, "group_require_trigger": "false", "group_regex_triggers": []})
    with pytest.raises(ValueError, match="settings_conflict"):
        store.update({"expected_revision": 4, "group_regex_triggers": []})
    assert FrameworkSettingsStore(path).load().model_dump() == old_client


def test_silent_group_is_journaled_without_main_prompt_or_identity_lookup(channel):
    service, processor, journal = channel
    submit_complete(service, message(conversation_kind="group"))
    context = processor.contexts[0]
    assert context.model_visible_information is None
    assert context.trigger_event.actor.external_id == "b" * 32
    assert service.claim("a" * 32) == {"deliveries": []}
    stored = journal.page(limit=10).items[0].envelope.content.inline_snapshot
    assert stored["identity"]["status"] == "not_requested"
    assert stored["governance"]["status"] == "not_requested"
    assert stored["extensions"][0]["value"]["main_prompt_eligible"] is False
    target = service.history.list_framework_targets()[0]
    assert target["account_id"] is None
    assert target["display_label"] != "Remote member"


@pytest.mark.parametrize("trigger", [False, True])
@pytest.mark.parametrize("role", [{}, {"channel_role_id": "framework", "channel_role_label": "Beichen",
                                    "channel_role_kind": "custom"},
                                  {"channel_role_id": "guest_framework", "channel_role_label": "Guest Beichen",
                                   "channel_role_kind": "custom"}], ids=["legacy", "host", "guest"])
def test_framework_bot_keeps_external_identity_and_explicit_trigger_gate(channel, trigger, role):
    service, processor, journal = channel
    incoming = message(actor_kind="bot", conversation_kind="group",
                       text="@Current hello" if trigger else "silent bot", **role)
    submit_complete(service, incoming)
    context = processor.contexts[0]
    assert context.trigger_event.actor.kind.value == "service"
    assert context.trigger_event.actor.external_id == "b" * 32
    assert (context.model_visible_information is not None) is trigger
    snapshot = journal.page(limit=10).items[0].envelope.content.inline_snapshot
    assert snapshot["category"] == "system_notification"
    assert snapshot["extensions"][0]["value"]["main_prompt_eligible"] is trigger
    assert snapshot["path"]["ingress_domain"] == "external_channel"
    deliveries = service.claim(incoming.workspace_id)["deliveries"]
    assert len(deliveries) == int(trigger)
    if trigger:
        assert deliveries[0]["conversation_id"] == incoming.conversation_id
        assert deliveries[0]["text"] == "reply:" + incoming.account_id


def test_personal_channel_cannot_claim_to_be_a_remote_ai():
    with pytest.raises(ValueError, match="framework.personal_scope_invalid"):
        message(actor_kind="bot", transport="personal", account_id="b" * 64,
                conversation_id="b" * 64)


@pytest.mark.parametrize(("status", "expected"), [("failed", "dead_letter"), ("publication_uncertain", "publication_uncertain")])
def test_real_runtime_server_reply_and_failure_feedback(channel, status, expected):
    service, processor, _ = channel
    submit_complete(service, message())
    delivery = service.claim("a" * 32)["deliveries"][0]
    assert delivery["conversation_id"] == "c" * 32
    assert delivery["text"] == "reply:" + "b" * 32
    assert service.claim("e" * 32) == {"deliveries": []}
    result = service.settle(response_id=delivery["response_id"], lease_token=delivery["lease_token"],
                            status=status, error_code="remote.forbidden")
    assert result["status"] == expected
    wait_for(lambda: len(processor.contexts) == 2)
    feedback = processor.contexts[1].trigger_event
    assert is_framework_delivery_feedback(feedback)
    assert not CommandRoutingProcessor._is_silent_event(processor.contexts[1])
    assert feedback.payload.data["response_id"] == delivery["response_id"]
    assert feedback.actor.external_id != "b" * 32
    assert feedback.actor.kind.value == "service"
    assert feedback.session.scope.value == "internal"
    assert feedback.reply_target is None
    assert feedback.execution.control_mode == ControlMode.WORKSPACE
    assert feedback.source.metadata == {}
    assert feedback.metadata == {"trusted_internal_event": True}
    assert service.claim("a" * 32) == {"deliveries": []}


def test_delivery_feedback_cannot_borrow_an_unrelated_reply_target(channel):
    service, processor, _ = channel
    submit_complete(service, message())
    delivery = service.claim("a" * 32)["deliveries"][0]
    inspected = service.application.runtime.inspect_response(delivery["response_id"])
    response = inspected.response
    target = response.reply_target.model_copy(update={"address": {
        **response.reply_target.address, "conversation_id": "e" * 32,
    }})
    forged_result = SimpleNamespace(response=response.model_copy(update={"reply_target": target}),
        status=ResponseDeliveryStatus.PUBLICATION_UNCERTAIN, error_code="remote.forbidden")
    with pytest.raises(ValueError, match="framework.delivery_context_invalid"):
        service._feedback(forged_result)
    assert len(processor.contexts) == 1


def test_ordinary_server_delivery_ack_is_fenced_and_stays_in_original_conversation(channel):
    service, _, _ = channel
    for conversation in ["c" * 32, "e" * 32]:
        submit_complete(service, message(conversation_id=conversation, message_id=conversation))
    deliveries = service.claim("a" * 32)["deliveries"]
    assert {item["conversation_id"] for item in deliveries} == {"c" * 32, "e" * 32}
    for item in deliveries:
        with pytest.raises(Exception):
            service.settle(response_id=item["response_id"], lease_token="wrong-lease", status="delivered")
        result = service.settle(response_id=item["response_id"], lease_token=item["lease_token"], status="delivered")
        assert result["status"] == "delivered"
    assert service.claim("a" * 32) == {"deliveries": []}


def test_personal_accounts_workspaces_and_accepted_shutdown_are_isolated(channel, tmp_path):
    service, processor, _ = channel
    processor.gate.clear()
    pending = service.submit(message(transport="personal", account_id="1" * 64, conversation_id="1" * 64))
    wait_for(lambda: bool(processor.contexts))
    # Host can stop accepting ingress; no connector-global flag cancels accepted work.
    service._submit = None
    processor.gate.set()
    wait_for(lambda: service.application.runtime.get_run(pending["run_id"]).status == HubRunStatus.COMPLETED)
    service.claim("a" * 32)
    service._submit = service.application.runtime.submit_event
    duplicate = service.submit(message(transport="personal", account_id="1" * 64, conversation_id="1" * 64))
    assert duplicate["duplicate"]
    submit_complete(service, message(transport="personal", account_id="2" * 64, conversation_id="2" * 64))
    submit_complete(service, message(transport="personal", workspace_id="e" * 32,
                                      account_id="1" * 64, conversation_id="1" * 64))
    for workspace, account in [("a" * 32, "1" * 64), ("a" * 32, "2" * 64), ("e" * 32, "1" * 64)]:
        rows = service.messages(workspace_id=workspace, account_id=account, conversation_id=account)["messages"]
        assert len(rows) == 2
        assert {row["text"] for row in rows} == {"hello", "reply:" + account}
    reopened = FrameworkChannelService(service.application, data_root=tmp_path, submit_connector_event=None)
    assert len(reopened.history.list_framework_targets()) == 3
    assert len(reopened.messages(workspace_id="a" * 32, account_id="1" * 64, conversation_id="1" * 64)["messages"]) == 2


def test_managed_framework_session_admission_close_and_original_replay(channel):
    service, processor, _ = channel
    workspace, account = "a" * 32, "b" * 64
    owner = {"workspace_id": workspace, "account_id": account}

    def directory(operation, **request):
        return service.handle(f"framework.session.{operation}", {**owner, "request": request})

    def create(mutation, title):
        return directory("create", mutation_id=mutation * 32, title=title, target={"kind": "beichen"})

    first = create("1", " First UI alias ")
    second = create("2", "Other UI alias")
    assert create("1", "First UI alias") == first
    with pytest.raises(ValueError, match="session_mutation_conflict"):
        create("1", "Changed")
    first_ref, second_ref = first["session"]["session"], second["session"]["session"]
    first_scope = {**owner, "conversation_id": first_ref["conversation_id"]}
    second_scope = {**owner, "conversation_id": second_ref["conversation_id"]}
    assert first_scope != second_scope
    assert service.handle("framework.content_history", first_scope)["messages"] == []
    assert directory("rename", mutation_id="3" * 32, title="Display only", session=first_ref,
                     expected_revision=1)["session"]["revision"] == 2
    with pytest.raises(ValueError, match="session_denied"):
        directory("close", mutation_id="4" * 32, session={**first_ref, "source_workspace_id": "c" * 32},
                  expected_revision=2)
    with pytest.raises(ValueError, match="session_revision_conflict"):
        directory("close", mutation_id="4" * 32, session=first_ref, expected_revision=1)

    payload = message(**owner, conversation_id=account, transport="personal",
                      message_id=f"{workspace}:{account}:{'5' * 32}", account_name="Authenticated name",
                      text="Original input").model_dump(mode="json") | first_scope
    processor.gate.clear()
    live = service.application.runtime.live_conversation
    received = {}
    def poll(scope, name):
        received[name] = service.handle("framework.live_poll", {**scope, "epoch": name})
    readers = [threading.Thread(target=poll, args=(scope, name))
               for scope, name in ((first_scope, "first"), (second_scope, "second"))]
    for reader in readers:
        reader.start()
    wait_for(lambda: len(live._waiters) == 2)
    original = service.handle("framework.message.submit", payload)
    readers[0].join(timeout=2)
    wait_for(lambda: bool(processor.contexts))
    assert processor.contexts[-1].trigger_event.actor.display_name == "Authenticated name"
    assert processor.contexts[-1].trigger_event.session.external_id == first_scope["conversation_id"]
    closed = directory("close", mutation_id="4" * 32, session=first_ref, expected_revision=2)
    assert closed["session"]["state"] == "closed"
    assert closed["session"]["title"] == "Display only"
    assert directory("close", mutation_id="4" * 32, session=first_ref, expected_revision=2) == closed
    retry = service.handle("framework.message.submit", {**payload, "timestamp_ms": payload["timestamp_ms"] + 1})
    assert retry["duplicate"] and retry["run_id"] == original["run_id"] and retry["event_id"] == original["event_id"]
    with pytest.raises(ValueError, match="session_mutation_conflict"):
        service.handle("framework.message.submit", {**payload, "text": "Changed input"})
    with pytest.raises(ValueError, match="session_closed"):
        service.handle("framework.message.submit", {**payload, "message_id": f"{workspace}:{account}:{'6' * 32}"})
    for forged in ({"account_id": "c" * 64}, {"workspace_id": "d" * 32}):
        with pytest.raises(ValueError, match="session_not_found"):
            service.handle("framework.content_history", {**first_scope, **forged})
        with pytest.raises(ValueError, match="session_not_found"):
            service.handle("framework.live_poll", {**first_scope, **forged, "epoch": "first"})
        with pytest.raises(ValueError, match="session_not_found"):
            service.handle("framework.runs.observe", {**first_scope, **forged, "transport": "personal"})
    first_run = service.handle("framework.runs.observe", {**first_scope, "transport": "personal"})["framework_runs"][0]
    with pytest.raises(ValueError, match="run_scope_invalid"):
        service.handle("framework.run.cancel", {**second_scope, "transport": "personal",
                       "mutation_id": "7" * 32, "run_id": original["run_id"], "run_handle": first_run["run_handle"]})
    processor.gate.set()
    wait_for(lambda: service.application.runtime.get_run(original["run_id"]).status == HubRunStatus.COMPLETED)
    assert [row["text"] for row in service.handle("framework.content_history", first_scope)["messages"]] == [
        "Original input", "reply:" + account,
    ]
    assert service.handle("framework.content_history", second_scope)["messages"] == []
    assert directory("list", state="open", cursor=None)["sessions"] == [second["session"]]
    assert directory("list", state="closed", cursor=None)["sessions"] == [closed["session"]]
    for reader in readers:
        reader.join(timeout=2)
    assert received["first"]["event"]["conversation_id"] == first_scope["conversation_id"]
    assert received["first"]["event"]["author_id"] == account
    assert received["second"]["event"] is None


@pytest.mark.parametrize(("text", "mention", "wire"), [
    ("proactive", None, "proactive"),
    ("请确认", "北辰", "@北辰 请确认"),
    ("@北辰 已收到", "北辰", "@北辰 已收到"),
    ("a" * 4000, "North (Ops)", "@North (Ops) " + "a" * 4000),
], ids=["plain", "mention", "already-mentioned", "mention-crosses-segment"])
def test_known_targets_support_proactive_delivery_from_other_channel_after_restart(channel, tmp_path, text, mention, wire):
    service, _, _ = channel
    submit_complete(service, message(conversation_kind="group"))
    reopened = FrameworkChannelService(service.application, data_root=tmp_path, submit_connector_event=None)
    routes = reopened.outbound_routes(SimpleNamespace(session=SimpleNamespace(session_id="native-other-session")), "owner", "principal")
    assert len(routes) == 1
    route = routes[0]
    assert "account_id" not in route.physical_target
    controller = service.application.outbound_messaging
    controller._routes.replace(owner_id="owner", principal_id="principal", routes=routes)
    intent = controller.request_send(owner_id="owner", principal_id="principal", request=OutboundSendRequest(
        route_id=route.route_id, expected_route_revision=route.route_revision,
        text=text, mention_target=mention, idempotency_key="send1", reason="notify known group",
    ))
    delivery = reopened.claim("a" * 32)["deliveries"][0]
    assert delivery["response_id"] == "intent:" + intent.intent_id
    assert delivery["conversation_id"] == "c" * 32
    assert "".join(part["text"] for part in delivery["segments"]) == wire
    assert delivery["text"] == (wire if len(wire) <= 4000 else "")
    if len(wire) > 4000:
        assert [part["ordinal"] for part in delivery["segments"]] == [0, 1]
        settle_parts(reopened, delivery)
    else:
        reopened.settle(response_id=delivery["response_id"], lease_token=delivery["lease_token"], status="delivered")
    assert service.application.runtime_state.outbound_intents.inspect(intent.intent_id).status == OutboundIntentStatus.ACKED


def test_profile_reads_current_appearance_and_compresses_avatar(channel):
    service, _, _ = channel
    output = io.BytesIO()
    Image.new("RGB", (1024, 512), "red").save(output, format="PNG")
    avatar = "data:image/png;base64," + base64.b64encode(output.getvalue()).decode("ascii")
    appearance = SimpleNamespace(model_dump=lambda: {"ai_name": "Renamed", "avatar_data_url": avatar})
    service.application.persona_store.snapshot_with_static_revision = lambda: (SimpleNamespace(appearance=appearance), "rev2")
    profile = service.profile()
    assert profile["display_name"] == "Renamed"
    assert len(profile["avatar_data_url"]) <= 32768
    assert service.profile("rev2") == {"not_modified": True}
    with Image.open(io.BytesIO(base64.b64decode(profile["avatar_data_url"].split(",", 1)[1]))) as image:
        assert max(image.size) <= 128
    avatar = "data:image/png;base64," + base64.b64encode(b"not a png").decode("ascii")
    service.application.persona_store.snapshot_with_static_revision = lambda: (SimpleNamespace(appearance=appearance), "rev3")
    assert service.profile("rev2") == {"display_name": "Renamed", "avatar_data_url": None, "revision": "rev3"}
    assert service.profile("rev3") == {"not_modified": True}


def test_legacy_appearance_is_not_validated_by_unrelated_persona_revision(channel):
    service, _, _ = channel
    appearance = {"ai_name": "Legacy", "avatar_data_url": None}
    service.application.persona_store.snapshot_with_static_revision = lambda: (SimpleNamespace(appearance=None), "unchanged")
    service.application.hub_settings = SimpleNamespace(load_legacy_appearance=lambda: dict(appearance))
    assert service.profile()["display_name"] == "Legacy"
    appearance["ai_name"] = "Changed legacy"
    appearance["avatar_data_url"] = "data:image/png;base64,!"
    assert service.profile("unchanged") == {
        "display_name": "Changed legacy", "avatar_data_url": None, "revision": "unchanged",
    }


def test_legal_long_reply_is_segmented_without_relaxing_user_input(channel):
    service, processor, _ = channel
    def process(context):
        processor.contexts.append(context)
        if context.trigger_event.reply_target:
            context.publish(HubResponseKind.FINAL, [ResponseTextItem(text="x" * 4001)])
        return RunDirective(kind=RunDirectiveKind.COMPLETE)
    processor.process = process
    submitted = submit_complete(service, message())
    delivery = service.claim("a" * 32)["deliveries"][0]
    assert [len(part["text"]) for part in delivery["segments"]] == [4000, 1]
    assert "".join(part["text"] for part in delivery["segments"]) == "x" * 4001
    assert settle_parts(service, delivery)["status"] == "delivered"
    result = service.application.runtime.inspect_run_responses(submitted["run_id"])
    assert result[0].status == ResponseDeliveryStatus.DELIVERED
    assert len(processor.contexts) == 1
    with pytest.raises(ValueError):
        message(text="x" * 4001)


def configure_output(processor, text, *, error=False):
    def process(context):
        processor.contexts.append(context)
        if context.trigger_event.reply_target:
            items = [ResponseErrorItem(code="provider.private-key", message=text,
                       details={"secret": text})] if error else [ResponseTextItem(text=text)]
            context.publish(HubResponseKind.ERROR if error else HubResponseKind.FINAL, items)
        return RunDirective(kind=RunDirectiveKind.COMPLETE)
    processor.process = process


def settle_parts(service, delivery, *, status="delivered", prefix=None, error_code=None):
    segments = delivery["segments"] if prefix is None else delivery["segments"][:prefix]
    return service.settle(response_id=delivery["response_id"], lease_token=delivery["lease_token"],
        status=status, error_code=error_code,
        segments=[{"ordinal": part["ordinal"], "platform_message_id": f"platform-{part['publication_id']}"}
                  for part in segments])


def scope(transport="server"):
    return {"workspace_id": "a" * 32, "account_id": "b" * (64 if transport == "personal" else 32),
            "conversation_id": "b" * 64 if transport == "personal" else "c" * 32,
            "transport": transport}


def observed_run(service, run_id, transport="server"):
    request_id = str(service.application.runtime.get_run_record(run_id).root_event.event_id) if transport == "personal" else "d" * 32
    return next(run for run in service.observe(**scope(transport), request_ids=[request_id])["framework_runs"]
                if run["run_id"] == run_id)


def configure_wait(processor, kind=InteractionKind.INPUT):
    def process(context):
        processor.contexts.append(context)
        if context.trigger_event.event_type.value == "interaction_response":
            context.publish(HubResponseKind.FINAL, [ResponseTextItem(text="continued")])
            return RunDirective(kind=RunDirectiveKind.COMPLETE)
        pending = PendingInteraction(kind=kind, requested_by_invocation_id=new_invocation_id(),
            prompt="Please continue.", subject="project change" if kind == InteractionKind.CONFIRMATION else None)
        return RunDirective(kind=RunDirectiveKind.WAIT_FOR_CONFIRMATION if kind == InteractionKind.CONFIRMATION
                            else RunDirectiveKind.WAIT_FOR_INPUT, pending_interaction=pending)
    processor.process = process


def waiting_run(service, processor, *, kind=InteractionKind.INPUT, transport="server", message_id="d" * 32):
    configure_wait(processor, kind)
    result = service.submit(message(**scope(transport), message_id=message_id))
    wait_for(lambda: service.application.runtime.get_run(result["run_id"]).pending_interaction is not None)
    service.claim("a" * 32)
    return observed_run(service, result["run_id"], transport)


def response_payload(run, *, transport="server", mutation_id="1" * 32, **overrides):
    interaction = run["interaction"]
    return {**scope(transport), "mutation_id": mutation_id, "run_id": run["run_id"],
            "run_handle": run["run_handle"], "interaction_id": interaction["interaction_id"],
            "kind": interaction["kind"],
            **({"decision": "approve"} if interaction["kind"] == "confirmation" else {"text": "provided input"}),
            **overrides}


@pytest.mark.parametrize("transport", ["personal", "server"])
@pytest.mark.parametrize("kind", [InteractionKind.INPUT, InteractionKind.CONFIRMATION])
def test_interaction_question_is_durable_assistant_output_and_reopen_never_republishes_it(channel, tmp_path, transport, kind):
    service, processor, _ = channel
    configure_wait(processor, kind)
    submitted = service.submit(message(**scope(transport)))
    wait_for(lambda: service.application.runtime.get_run(submitted["run_id"]).pending_interaction is not None)
    expected = "project change\n\nPlease continue." if kind == InteractionKind.CONFIRMATION else "Please continue."
    delivered = service.claim("a" * 32)["deliveries"]
    if transport == "server":
        assert len(delivered) == 1
        original_id = delivered[0]["response_id"]
        assert delivered[0]["live_body"]
        assert "".join(part["text"] for part in delivered[0]["segments"]) == expected
        assert service.claim("a" * 32)["deliveries"] == []
        settle_parts(service, delivered[0])
        before = service.history.framework_response_parts(original_id)
        assert len(before) == 1
    else:
        assert delivered == []
        before = service.history.list_messages(workspace_id="a" * 32, actor_id="b" * 64, session_id="b" * 64)["messages"]
        assert [item["role"] for item in before] == ["user", "assistant"]
        assert before[-1]["text"] == expected
    reopened = FrameworkChannelService(service.application, data_root=tmp_path, submit_connector_event=service._submit)
    assert reopened.claim("a" * 32)["deliveries"] == []
    run = observed_run(reopened, submitted["run_id"], transport)
    reply = reopened.handle("framework.interaction.respond", response_payload(run, transport=transport))
    assert reply["accepted"]
    wait_for(lambda: service.application.runtime.get_run(submitted["run_id"]).status == HubRunStatus.COMPLETED)
    after_delivery = reopened.claim("a" * 32)["deliveries"]
    if transport == "server":
        assert len(after_delivery) == 1
        assert after_delivery[0]["response_id"] != original_id
        assert reopened.history.framework_response_parts(original_id) == before
    else:
        after = reopened.history.list_messages(workspace_id="a" * 32, actor_id="b" * 64, session_id="b" * 64)["messages"]
        assert after[:2] == before
        assert after[-1]["role"] == "assistant" and after[-1]["text"] == "continued"
    assert reopened.handle("framework.interaction.respond", response_payload(run, transport=transport))["duplicate"]


@pytest.mark.parametrize("legacy", [False, True])
def test_question_projection_checkpoint_keeps_old_prefix_ids_and_its_original_format_across_upgrade(channel, tmp_path, legacy):
    from core.beichen_hub.framework_channel import _part_id, _response_parts

    service, processor, _ = channel
    text = "f" * 5000
    question = ResponseInputRequestItem(interaction_id="wait_" + "3" * 32, prompt="Retain this question")

    def process(context):
        processor.contexts.append(context)
        if context.trigger_event.reply_target:
            context.publish(HubResponseKind.FINAL, [ResponseTextItem(text=text), question])
        return RunDirective(kind=RunDirectiveKind.COMPLETE)

    processor.process = process
    submitted = submit_complete(service, message())
    runtime = service.application.runtime
    if legacy:
        # Simulate the existing pre-upgrade publisher's already confirmed prefix.
        held = runtime.claim_responses(adapter="yichen_framework", instance_id="a" * 32, consumer_id="framework:" + "a" * 32,
            limit=1, lease_seconds=30, framework_route="legacy")[0]
        response = held.response
        old_parts = _response_parts(response, include_questions=False)
        runtime.save_response_preparation(response.response_id, consumer_id=held.consumer_id, lease_id=held.lease_id,
            prepared_delivery={"framework_next_ordinal": 0, "framework_segment_count": len(old_parts), "framework_batch_size": 1})
        service.application.response_delivery.mark_publication_started(response.response_id, consumer_id=held.consumer_id, lease_id=held.lease_id)
        service.history.record_framework_part(part_id=_part_id(response.response_id, 0, len(old_parts)), response_id=response.response_id,
            run_id=submitted["run_id"], ordinal=0, segment_count=len(old_parts), platform_message_id="legacy-prefix-message")
        service.application.response_delivery.checkpoint_framework_publication(response.response_id, consumer_id=held.consumer_id,
            lease_id=held.lease_id, next_ordinal=1, segment_count=len(old_parts))
        response_id = response.response_id
    else:
        first = service.claim("a" * 32, limit=1)["deliveries"][0]
        response_id = first["response_id"]
        assert first["segments"][0]["ordinal"] == 0
        settle_parts(service, first)
        assert runtime.inspect_response(response_id).prepared_delivery["framework_question_text_v1"] is True
    prefix = service.history.framework_response_parts(response_id)
    assert len(prefix) == 1
    reopened = FrameworkChannelService(service.application, data_root=tmp_path, submit_connector_event=service._submit)
    suffix = reopened.claim("a" * 32, limit=1)["deliveries"][0]
    assert suffix["response_id"] == response_id
    assert [part["ordinal"] for part in suffix["segments"]] == [1]
    assert suffix["segments"][0]["publication_id"] == f"{response_id}:part:1"
    assert suffix["segments"][0]["segment_count"] == 2
    assert (question.prompt in suffix["segments"][0]["text"]) is not legacy
    settle_parts(reopened, suffix)
    finalized_prefix = reopened.history.framework_response_parts(response_id)[:1]
    def identity(rows):
        return [{key: value for key, value in row.items() if key not in {"delivery_status", "error_code"}} for row in rows]
    assert identity(finalized_prefix) == identity(prefix)
    assert finalized_prefix[0]["delivery_status"] == "delivered"
    assert runtime.inspect_response(response_id).status == ResponseDeliveryStatus.DELIVERED
    assert reopened.claim("a" * 32)["deliveries"] == []


@pytest.mark.parametrize("transport", ["personal", "server"])
@pytest.mark.parametrize("kind", [InteractionKind.INPUT, InteractionKind.CONFIRMATION])
def test_structured_wait_requires_explicit_scoped_response_and_replays_once(channel, transport, kind):
    service, processor, _ = channel
    run = waiting_run(service, processor, kind=kind, transport=transport)
    assert run["interaction"]["kind"] == kind.value
    assert not run["terminal"]
    if transport == "server":
        assert service.history.list_messages(workspace_id="a" * 32, actor_id="b" * 32,
                                            session_id="c" * 32)["messages"] == []
    # A normal composer message remains a new event, never an approval.
    ordinary = service.submit(message(**scope(transport), message_id="e" * 32, text="approve"))
    wait_for(lambda: service.application.runtime.get_run(ordinary["run_id"]).pending_interaction is not None)
    assert service.application.runtime.get_run(run["run_id"]).pending_interaction.interaction_id == run["interaction"]["interaction_id"]
    payload = response_payload(run, transport=transport)
    result = service.handle("framework.interaction.respond", payload)
    assert result["accepted"] and result["resumed"]
    wait_for(lambda: service.application.runtime.get_run(run["run_id"]).status == HubRunStatus.COMPLETED)
    replay = service.handle("framework.interaction.respond", payload)
    assert replay["accepted"] and replay["duplicate"]
    assert len([context for context in processor.contexts
                if context.trigger_event.event_type.value == "interaction_response"]) == 1
    with pytest.raises(ValueError, match="framework.mutation_conflict"):
        service.handle("framework.interaction.respond", {**payload,
            **({"decision": "reject"} if kind == InteractionKind.CONFIRMATION else {"text": "different"})})
    with pytest.raises(ValueError, match="framework.interaction_stale"):
        service.handle("framework.interaction.respond", {**payload, "mutation_id": "2" * 32})


@pytest.mark.parametrize("field,value", [
    ("workspace_id", "e" * 32), ("account_id", "e" * 32),
    ("conversation_id", "e" * 32),
])
def test_run_mutations_reject_foreign_authenticated_scope(channel, field, value):
    service, processor, _ = channel
    run = waiting_run(service, processor, kind=InteractionKind.CONFIRMATION)
    payload = {**response_payload(run), field: value}
    with pytest.raises(ValueError, match="framework.run_scope_invalid"):
        service.handle("framework.interaction.respond", payload)
    with pytest.raises(ValueError, match="framework.run_scope_invalid"):
        service.handle("framework.run.cancel", {key: value for key, value in payload.items()
            if key in set(scope()) | {"run_id", "run_handle", "mutation_id"}})


def test_interaction_fences_kind_expiry_generation_and_receipt_crash(channel, tmp_path, monkeypatch):
    from datetime import timedelta
    service, processor, _ = channel
    run = waiting_run(service, processor)
    payload = response_payload(run)
    for changed in ({"interaction_id": "wait_other"}, {"kind": "confirmation"}):
        with pytest.raises(ValueError, match="framework.interaction_stale"):
            service.handle("framework.interaction.respond", {**payload, **changed})
    reopened = FrameworkChannelService(service.application, data_root=tmp_path,
        submit_connector_event=service.application.runtime.submit_event)
    with pytest.raises(ValueError, match="framework.run_handle_stale"):
        reopened.handle("framework.interaction.respond", payload)
    pending = service.application.runtime.get_run(run["run_id"]).pending_interaction
    repository = service.application.runtime_state.run_repository
    record = repository.get(run["run_id"])
    expires = utc_now() + timedelta(minutes=1)
    repository.replace_state(run["run_id"], expected_revision=record.state.revision,
        state=record.state.model_copy(update={"pending_interaction": pending.model_copy(update={"expires_at": expires}),
                                            "revision": record.state.revision + 1}))
    with monkeypatch.context() as patch:
        patch.setattr("core.beichen_hub.framework_channel.utc_now", lambda: expires + timedelta(seconds=1))
        with pytest.raises(ValueError, match="framework.interaction_stale"):
            service.handle("framework.interaction.respond", payload)
    # The durable interaction event owns deduplication even if the channel receipt fails.
    with monkeypatch.context() as patch:
        patch.setattr(service.history, "record_framework_mutation", lambda **kwargs: (_ for _ in ()).throw(OSError("receipt crash")))
        with pytest.raises(OSError, match="receipt crash"):
            service.handle("framework.interaction.respond", payload)
    wait_for(lambda: service.application.runtime.get_run(run["run_id"]).status == HubRunStatus.COMPLETED)
    assert reopened.handle("framework.interaction.respond", payload)["duplicate"]


def test_cancel_handle_survives_progress_revision_and_fences_late_output(channel):
    service, processor, _ = channel
    processor.gate.clear()
    submitted = service.submit(message())
    wait_for(lambda: bool(processor.contexts))
    run = observed_run(service, submitted["run_id"])
    context = processor.contexts[0]
    context.advance_phase(HubRunPhase.CALLING_MODEL)
    context.publish(HubResponseKind.PROGRESS, [ResponseStatusItem(text="working", status="progress")])
    service.claim("a" * 32)
    progressed = observed_run(service, submitted["run_id"])
    assert progressed["revision"] > run["revision"]
    assert progressed["run_handle"] == run["run_handle"]
    assert progressed["progress"]["text"] == "working"
    payload = {**scope(), "mutation_id": "1" * 32, "run_id": run["run_id"], "run_handle": run["run_handle"]}
    assert service.handle("framework.run.cancel", payload)["status"] == "cancelled"
    assert service.handle("framework.run.cancel", payload)["duplicate"]
    processor.gate.set()
    # Late producer output is either rejected by the existing execution fence or discarded by claim.
    wait_for(lambda: not service.application.runtime._coordinator.active_count)
    assert service.claim("a" * 32) == {"deliveries": []}
    assert observed_run(service, submitted["run_id"])["status"] == "cancelled"


@pytest.mark.parametrize(("with_media", "recover"), [(False, False), (True, True)])
def test_legacy_framework_status_ack_does_not_enter_outbound_memory(channel, tmp_path, with_media, recover):
    service, processor, journal = channel
    app = service.application
    if not recover:
        app.response_delivery.bind_result_observer(app.information_control.record_response_delivery_result)
    mixed_items = [
        ResponseStatusItem(text="public body", status="progress"),
        ResponseTextItem(text="public body"),
    ]
    if with_media:
        image_path = tmp_path / "output.png"
        Image.new("RGB", (1, 1)).save(image_path)
        image_bytes = image_path.read_bytes()
        mixed_items.append(ResponseAttachmentItem(attachment=AttachmentReference(
            media_type="image", filename="output.png", mime_type="image/png", size_bytes=len(image_bytes),
            locators=[AttachmentLocator(kind="local_path", value=str(image_path))],
            metadata={"sha256": hashlib.sha256(image_bytes).hexdigest(), "width": 1, "height": 1, "animated": False},
        )))

    def process(context):
        context.publish(HubResponseKind.PROGRESS, [ResponseStatusItem(text="status area only", status="progress")])
        context.publish(HubResponseKind.PROGRESS, mixed_items)
        return RunDirective(kind=RunDirectiveKind.COMPLETE)

    processor.process = process
    submitted = submit_complete(service, message())
    status, mixed = app.runtime.inspect_run_responses(submitted["run_id"])
    records = app.runtime_state.information_control
    assert app.information_control.final_information_for_event(status.response.inbound_event_id) is not None
    before = journal.source_page()

    assert service.claim("a" * 32) == {"deliveries": []}
    assert observed_run(service, submitted["run_id"])["progress"]["text"] == "status area only"
    assert not service.history.framework_response_parts(status.response_id)
    settled = app.runtime.inspect_response(status.response_id)
    assert settled.status == ResponseDeliveryStatus.DELIVERED
    assert settled.sent_at is not None and settled.terminal_at is not None
    assert journal.source_page() == before
    assert records.query(response_id=status.response_id) is None

    [delivery] = service.claim("a" * 32)["deliveries"]
    assert delivery["response_id"] == mixed.response_id
    if with_media:
        parts = delivery["segments"][0]["content"]["parts"]
        assert [part["kind"] for part in parts] == ["text", "attachment"]
        assert parts[0]["text"] == "public body"
    else:
        assert delivery["text"] == "public body"
    assert settle_parts(service, delivery)["status"] == "delivered"
    if recover:
        # Missed observer: startup must recover the mixed response, not the UI-only ACK.
        assert journal.source_page() == before
        replay = InformationControlService(records, journal)
        replay.bind_delivered_source(lambda: app.response_delivery.iter_terminal(batch_size=1))
        replay.start()
        assert replay.health()["reconciled_delivered_responses"] == 1
        replay.stop()

    assert records.query(response_id=status.response_id) is None
    assert records.query(response_id=mixed.response_id).final_information is not None
    page = journal.source_page(cursor=before.high_watermark)
    [entry] = page.items
    assert entry.sequence == page.next_cursor == page.high_watermark == before.high_watermark + 1
    assert entry.envelope.kind == "expression.message"
    snapshot = entry.envelope.content.inline_snapshot
    assert snapshot["information_id"] == mixed.response_id
    assert snapshot["content"][0] == {"kind": "text", "part_id": f"{mixed.response_id}:part:1", "text": "public body"}
    assert [part["kind"] for part in snapshot["content"]] == (["text", "attachment"] if with_media else ["text"])
    assert service.claim("a" * 32) == {"deliveries": []}


def test_onebot_status_delivered_as_text_still_enters_outbound_memory(channel):
    service, processor, journal = channel
    app = service.application
    app.response_delivery.bind_result_observer(app.information_control.record_response_delivery_result)
    connector = NapCatQQConnector(settings=NapCatQQSettings(bot_qq="30003"))
    event = connector.bridge.to_inbound_event(connector.information_from_onebot_event({
        "post_type": "message", "message_type": "private", "message_id": 1,
        "user_id": 20002, "self_id": 30003, "message": [{"type": "text", "data": {"text": "hello"}}],
    }))

    def process(context):
        context.publish(HubResponseKind.PROGRESS, [ResponseStatusItem(text="sent status", status="progress")])
        return RunDirective(kind=RunDirectiveKind.COMPLETE)

    processor.process = process
    submitted = app.runtime.submit_event(event)
    wait_for(lambda: app.runtime.get_run(submitted.run_id).status == HubRunStatus.COMPLETED)
    [delivery] = app.runtime.claim_responses(
        adapter=event.reply_target.adapter, instance_id=event.reply_target.instance_id, consumer_id="onebot-status-test",
    )
    action = connector.bridge.response_to_output_action(delivery.response)
    [publication] = connector.onebot_actions_from_output(action)
    assert publication["params"]["message"] == [{"type": "text", "data": {"text": "sent status"}}]
    response_id = delivery.response.response_id
    lease = {"consumer_id": delivery.consumer_id, "lease_id": delivery.lease_id}
    app.response_delivery.mark_publication_started(response_id, **lease)
    app.runtime.ack_response(response_id, **lease)
    expression = journal.source_page().items[-1]
    assert expression.envelope.kind == "expression.message"
    snapshot = expression.envelope.content.inline_snapshot
    assert snapshot["information_id"] == response_id
    assert [part["text"] for part in snapshot["content"]] == ["sent status"]


@pytest.mark.parametrize("transport", ["personal", "server"])
def test_multipart_batches_checkpoint_and_restart_without_duplicate_prefix(channel, tmp_path, transport):
    service, processor, _ = channel
    text = ("\U0001f642" * 4000 + " " * 4000) * 18
    configure_output(processor, text)
    submitted = submit_complete(service, message(**scope(transport)))
    first = service.claim("a" * 32)
    if transport == "server":
        assert len(first["deliveries"]) == 1
        assert len(first["deliveries"][0]["segments"]) == 32
        assert settle_parts(service, first["deliveries"][0])["status"] == "pending"
    else:
        assert first == {"deliveries": []}
    stored = service.application.runtime.inspect_run_responses(submitted["run_id"])[0]
    assert stored.status == ResponseDeliveryStatus.PENDING
    assert stored.prepared_delivery["framework_next_ordinal"] == 32
    assert not observed_run(service, submitted["run_id"], transport)["terminal"]
    reopened = FrameworkChannelService(service.application, data_root=tmp_path, submit_connector_event=None)
    second = reopened.claim("a" * 32)
    if transport == "server":
        delivery = second["deliveries"][0]
        assert [part["ordinal"] for part in delivery["segments"]] == list(range(32, 36))
        assert settle_parts(reopened, delivery)["status"] == "delivered"
        body = "".join(part["text"] for part in first["deliveries"][0]["segments"] + delivery["segments"])
        metadata = reopened.history.framework_message_parts([f"platform-{part['publication_id']}"
            for part in first["deliveries"][0]["segments"] + delivery["segments"]])
        assert {item["response_ordinal"] for item in metadata.values()} == set(range(36))
    else:
        pages = []
        cursor = None
        while True:
            page = reopened.messages(**{key: value for key, value in scope(transport).items() if key != "transport"}, cursor=cursor)
            assert len(json.dumps(page, ensure_ascii=False).encode("utf-8")) <= 176 * 1024
            pages.insert(0, page["messages"])
            cursor = page["next_cursor"]
            if cursor is None:
                break
        rows = [item for page in pages for item in page if item["role"] == "assistant"]
        assert len(rows) == len({item["message_id"] for item in rows}) == 36
        assert [item["response_ordinal"] for item in rows] == list(range(36))
        body = "".join(item["text"] for item in rows)
    assert body == text
    terminal = observed_run(reopened, submitted["run_id"], transport)
    assert terminal["terminal"] and terminal["delivery_status"] == "delivered"
    assert reopened.claim("a" * 32) == {"deliveries": []}


@pytest.mark.parametrize("status", ["failed", "publication_uncertain"])
def test_multipart_failure_keeps_prefix_receipts_terminal_and_never_checkpoints(channel, status):
    service, processor, _ = channel
    configure_output(processor, "x" * (4000 * 35))
    submitted = submit_complete(service, message())
    delivery = service.claim("a" * 32)["deliveries"][0]
    result = settle_parts(service, delivery, status=status, prefix=1, error_code="provider.private-key")
    assert result["status"] == ("dead_letter" if status == "failed" else status)
    stored = service.application.runtime.inspect_response(delivery["response_id"])
    assert stored.prepared_delivery["framework_next_ordinal"] == 0
    assert stored.status != ResponseDeliveryStatus.PENDING
    run = observed_run(service, submitted["run_id"])
    assert run["terminal"] and run["status"] == "failed"
    assert run["error_code"] == "framework.delivery_failed"
    prefix = service.history.framework_message_parts([f"platform-{delivery['segments'][0]['publication_id']}"])
    assert next(iter(prefix.values()))["response_delivery_status"] == status
    assert "private-key" not in json.dumps(prefix)
    assert service.claim("a" * 32) == {"deliveries": []}


def test_incomplete_batch_ack_and_stale_lease_cannot_checkpoint(channel):
    service, processor, _ = channel
    configure_output(processor, "x" * (4000 * 35))
    submitted = submit_complete(service, message())
    delivery = service.claim("a" * 32)["deliveries"][0]
    with pytest.raises(Exception):
        settle_parts(service, {**delivery, "lease_token": "wrong"})
    assert not service.history.framework_response_parts(delivery["response_id"])
    with pytest.raises(ValueError, match="framework.delivery_segments_invalid"):
        settle_parts(service, delivery, prefix=1)
    stored = service.application.runtime.inspect_response(delivery["response_id"])
    assert stored.status == ResponseDeliveryStatus.LEASED
    assert stored.prepared_delivery["framework_next_ordinal"] == 0
    assert not observed_run(service, submitted["run_id"])["terminal"]
    assert settle_parts(service, delivery)["status"] == "pending"


def test_receipt_persistence_failure_keeps_publication_boundary_until_confirmed(channel, monkeypatch):
    service, processor, _ = channel
    configure_output(processor, "x" * (4000 * 35))
    submit_complete(service, message())
    delivery = service.claim("a" * 32)["deliveries"][0]
    original = service.history.record_framework_part
    def fail_second(**kwargs):
        if kwargs["ordinal"] == 1:
            raise OSError("receipt persistence failure")
        original(**kwargs)
    with monkeypatch.context() as patch:
        patch.setattr(service.history, "record_framework_part", fail_second)
        with pytest.raises(OSError, match="receipt persistence failure"):
            settle_parts(service, delivery)
    result = service.application.runtime.inspect_response(delivery["response_id"])
    assert result.status == ResponseDeliveryStatus.LEASED
    assert result.prepared_delivery["framework_next_ordinal"] == 0
    assert len(service.history.framework_response_parts(delivery["response_id"])) == 1
    # An uncertain settlement cannot reopen the suffix just because one prefix receipt persisted.
    settle_parts(service, delivery, status="publication_uncertain", prefix=1)
    assert service.application.runtime.inspect_response(delivery["response_id"]).status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
    assert service.claim("a" * 32) == {"deliveries": []}


def test_conversion_and_personal_history_failure_have_a_readable_terminal(channel, monkeypatch):
    from core.beichen_hub.contracts import ResponseAttachmentItem, AttachmentReference, AttachmentLocator
    service, processor, _ = channel
    def attachment(context):
        processor.contexts.append(context)
        if context.trigger_event.reply_target:
            context.publish(HubResponseKind.FINAL, [ResponseAttachmentItem(attachment=AttachmentReference(
                media_type="file", locators=[AttachmentLocator(kind="local_path", value="private-provider-path")]))])
        return RunDirective(kind=RunDirectiveKind.COMPLETE)
    processor.process = attachment
    submitted = submit_complete(service, message())
    assert service.claim("a" * 32) == {"deliveries": []}
    run = observed_run(service, submitted["run_id"])
    assert run["terminal"] and run["status"] == "failed"
    assert run["error_code"] == "framework.response_type_unsupported"
    configure_output(processor, "ordinary output")
    personal = submit_complete(service, message(**scope("personal")))
    original = service.history.record_message
    def fail_assistant(**kwargs):
        if kwargs["role"] == "assistant":
            raise OSError("private storage detail")
        original(**kwargs)
    with monkeypatch.context() as patch:
        patch.setattr(service.history, "record_message", fail_assistant)
        assert service.claim("a" * 32) == {"deliveries": []}
    failure = observed_run(service, personal["run_id"], "personal")
    assert failure["terminal"] and failure["delivery_status"] == "publication_uncertain"
    assert failure["error_code"] == "framework.history_write_failed"
    assert "private storage detail" not in json.dumps(failure)


def test_terminal_intent_before_publication_is_not_cached_and_later_failure_is_visible(channel, monkeypatch):
    service, processor, _ = channel
    runtime = service.application.runtime
    paused, release = threading.Event(), threading.Event()
    original = runtime._coordinator._publish_response
    def blocked_publication(*args, **kwargs):
        if args[2] == HubResponseKind.ERROR:
            paused.set()
            assert release.wait(5)
        return original(*args, **kwargs)
    monkeypatch.setattr(runtime._coordinator, "_publish_response", blocked_publication)
    def fail(context):
        processor.contexts.append(context)
        return RunDirective(kind=RunDirectiveKind.FAIL, failure_code="provider.private-key",
                            public_message="private provider text", internal_message="secret-key-value")
    processor.process = fail
    submitted = service.submit(message())
    assert paused.wait(3)
    try:
        before = observed_run(service, submitted["run_id"])
        assert before["status"] == "failed" and not before["terminal"]
        assert before["delivery_status"] == "pending"
        assert before["error_code"] == "beichen.conversation_failed"
        assert service.history.framework_runs(**{key: value for key, value in scope().items() if key != "transport"})[0]["active"] == 1
    finally:
        release.set()
    wait_for(lambda: bool(runtime.inspect_run_responses(submitted["run_id"])))
    delivery = service.claim("a" * 32)["deliveries"][0]
    assert "private-key" not in delivery["text"] and "secret-key-value" not in delivery["text"]
    settle_parts(service, delivery, status="publication_uncertain", prefix=0, error_code="beichen.framework_publish_failed")
    after = observed_run(service, submitted["run_id"])
    assert after["terminal"] and after["delivery_status"] == "publication_uncertain"
    assert after["error_code"] == "beichen.framework_publish_failed"
    assert "secret-key-value" not in json.dumps(after)


def test_public_error_text_and_completed_projection_cache_preserve_scope(channel, monkeypatch):
    service, processor, _ = channel
    configure_output(processor, "secret-key-value", error=True)
    submitted = submit_complete(service, message(**scope("personal")))
    first = service.messages(**{key: value for key, value in scope("personal").items() if key != "transport"})
    assert "secret-key-value" not in json.dumps(first) and "provider.private-key" not in json.dumps(first)
    assert first["framework_runs"][0]["error_code"] == "beichen.conversation_failed"
    with monkeypatch.context() as patch:
        patch.setattr(service.application.runtime, "get_run_record", lambda *args: (_ for _ in ()).throw(AssertionError("cached runtime reread")))
        patch.setattr(service.application.runtime, "inspect_run_responses", lambda *args: (_ for _ in ()).throw(AssertionError("cached outbox reread")))
        cached = service.observe(**scope("personal"), request_ids=first["run_request_ids"])
        assert cached["framework_runs"][0]["run_id"] == submitted["run_id"]
        assert service.observe(**{**scope("personal"), "workspace_id": "e" * 32}, request_ids=first["run_request_ids"])["framework_runs"] == []
    service.history.framework_delivery_error(submitted["run_id"], "provider.private-code", "publication_uncertain")
    changed = service.observe(**scope("personal"), request_ids=first["run_request_ids"])["framework_runs"][0]
    assert changed["delivery_status"] == "publication_uncertain" and changed["error_code"] == "framework.delivery_failed"


def test_more_than_one_page_of_old_waits_remains_observable_without_loading_all_runs(channel, monkeypatch):
    service, processor, _ = channel
    configure_wait(processor)
    runs = [service.submit(message(message_id=f"{index:032x}"))["run_id"] for index in range(35)]
    wait_for(lambda: all(service.application.runtime.get_run(run_id).pending_interaction is not None for run_id in runs))
    original = service.application.runtime.get_run_record
    reads = []
    def counted(run_id):
        reads.append(run_id)
        return original(run_id)
    monkeypatch.setattr(service.application.runtime, "get_run_record", counted)
    first = service.observe(**scope())
    assert len(first["framework_runs"]) == len(reads) == 30
    assert first["runs_next_cursor"] is not None
    continuation = service.handle("framework.runs.observe", {**scope(), "run_cursor": first["runs_next_cursor"],
                                                            "request_ids": first["run_request_ids"]})
    assert len(continuation["framework_runs"]) == 5 and continuation["runs_next_cursor"] is None
    assert {run["run_id"] for run in first["framework_runs"] + continuation["framework_runs"]} == set(runs)


def test_run_byte_budget_continuations_do_not_repeat_messages_or_history_anchors(channel):
    service, processor, _ = channel
    configure_wait(processor)
    runs = [service.submit(message(**scope("personal"), message_id=f"{index:032x}"))["run_id"] for index in range(2)]
    wait_for(lambda: all(service.application.runtime.get_run(run_id).pending_interaction is not None for run_id in runs))
    for run_id in runs:
        service.history.framework_progress(run_id, {"kind": "status", "text": "p" * 130_000,
            "status": "progress", "phase": "status"})
    request = {key: value for key, value in scope("personal").items() if key != "transport"}
    first = service.messages(**request)
    assert len(first["framework_runs"]) == 1 and first["runs_next_cursor"] is not None
    assert len(json.dumps(first).encode("utf-8")) <= 176 * 1024
    continuation = service.messages(**request, run_cursor=first["runs_next_cursor"], run_request_ids=first["run_request_ids"])
    assert continuation["messages"] == [] and continuation["next_cursor"] is None
    assert len(continuation["framework_runs"]) == 1 and continuation["runs_next_cursor"] is None
    assert {run["run_id"] for run in first["framework_runs"] + continuation["framework_runs"]} == set(runs)


def test_oversized_wait_is_isolated_from_history_and_peer_runs_but_remains_cancellable(channel):
    service, processor, _ = channel
    configure_wait(processor, InteractionKind.CONFIRMATION)
    first = service.submit(message(**scope("personal")))
    second = service.submit(message(**scope("personal"), message_id="e" * 32, text="ordinary message"))
    wait_for(lambda: all(service.application.runtime.get_run(result["run_id"]).pending_interaction is not None
                        for result in (first, second)))
    wait_for(lambda: all(any(delivery.response is not None and delivery.response.kind == HubResponseKind.INTERACTION
                            for delivery in service.application.runtime.inspect_run_responses(result["run_id"]))
                        for result in (first, second)))
    repository = service.application.runtime_state.run_repository
    record = repository.get(first["run_id"])
    complete_prompt = "p" * (176 * 1024)
    complete_format = {"private-format": "f" * 8000}
    repository.replace_state(first["run_id"], expected_revision=record.state.revision,
        state=record.state.model_copy(update={"revision": record.state.revision + 1,
            "pending_interaction": record.state.pending_interaction.model_copy(update={
                "prompt": complete_prompt, "expected_format": complete_format})}))
    service.history.framework_progress(first["run_id"], {"kind": "status", "text": "q" * (176 * 1024),
                                                         "status": "progress", "phase": "status"})
    request = {key: value for key, value in scope("personal").items() if key != "transport"}
    result = service.messages(**request)
    assert [row["text"] for row in result["messages"]] == ["hello", "ordinary message", "project change\n\nPlease continue."]
    assert result["messages"][-1]["request_id"] == str(repository.get(first["run_id"]).root_event.event_id)
    # The original channel ACK frontier admits the next response on the next poll.
    result = service.messages(**request)
    assert [row["text"] for row in result["messages"]] == ["hello", "ordinary message", "project change\n\nPlease continue.", "project change\n\nPlease continue."]
    assert {row["request_id"] for row in result["messages"] if row["role"] == "assistant"} == {
        str(repository.get(item["run_id"]).root_event.event_id) for item in (first, second)
    }, "history projects the original frozen questions, never the oversized mutable waiting state"
    assert len(json.dumps(result).encode("utf-8")) <= 176 * 1024
    compact = next(run for run in result["framework_runs"] if run["run_id"] == first["run_id"])
    normal = next(run for run in result["framework_runs"] if run["run_id"] == second["run_id"])
    assert compact["status"] == "waiting_for_confirmation" and not compact["terminal"]
    assert compact["interaction"] is None and compact["progress"] is None
    assert compact["error_code"] == "framework.state_projection_too_large" and compact["run_handle"]
    assert normal["interaction"]["prompt"] == "Please continue." and normal["error_code"] is None
    stored = repository.get(first["run_id"]).state.pending_interaction
    assert stored.prompt == complete_prompt and stored.expected_format == complete_format
    cancel = {**scope("personal"), "run_id": compact["run_id"], "run_handle": compact["run_handle"], "mutation_id": "f" * 32}
    assert service.handle("framework.run.cancel", cancel)["status"] == "cancelled"
    assert repository.get(second["run_id"]).state.pending_interaction is not None


def test_run_index_uses_bounded_index_driven_active_and_visible_request_reads(channel, monkeypatch):
    service, _, _ = channel
    history = service.history
    with history._connect() as connection:
        connection.executemany("""
            INSERT INTO framework_runs(run_id,workspace_id,account_id,conversation_id,transport,request_id,created_at_unix_ms,active)
            VALUES(?,?,?,?,?,?,?,?)
        """, [(f"run-{index}", "a" * 32, "b" * 32, "c" * 32, "server", f"request-{index}", index,
                1 if index < 3 else 0) for index in range(1000)])
    captured = []
    original = history._connect
    def traced_connection():
        connection = original()
        connection.set_trace_callback(captured.append)
        return connection
    monkeypatch.setattr(history, "_connect", traced_connection)
    rows = history.framework_runs(workspace_id="a" * 32, account_id="b" * 32,
                                 conversation_id="c" * 32, request_ids=["request-998", "request-999"])
    assert [row["run_id"] for row in rows] == ["run-999", "run-998", "run-2", "run-1", "run-0"]
    query = next(statement for statement in captured if statement.lstrip().startswith("WITH active_rows"))
    with original() as connection:
        plan = "\n".join(str(row[3]) for row in connection.execute("EXPLAIN QUERY PLAN " + query))
    assert "idx_framework_runs_active" in plan and "idx_framework_runs_request" in plan
    assert "SCAN framework_runs" not in plan


def proactive_intent(service, *, text, transport, origin_run_id=None):
    routes = service.outbound_routes(SimpleNamespace(session=SimpleNamespace(session_id="native-other-session")),
                                    "owner", "principal")
    route = next(route for route in routes if route.physical_target["transport"] == transport)
    controller = service.application.outbound_messaging
    controller._routes.replace(owner_id="owner", principal_id="principal", routes=routes)
    return controller.request_send(owner_id="owner", principal_id="principal", origin_run_id=origin_run_id,
        request=OutboundSendRequest(route_id=route.route_id, expected_route_revision=route.route_revision,
                                    text=text, idempotency_key="proactive-long", reason="notify known conversation"))


@pytest.mark.parametrize("transport", ["personal", "server"])
def test_proactive_long_message_keeps_logical_parts_and_all_receipts_without_a_fake_run(channel, transport):
    service, _, _ = channel
    submitted = submit_complete(service, message(**scope(transport)))
    initial = service.claim("a" * 32)
    if transport == "server":
        settle_parts(service, initial["deliveries"][0])
    text = "a" * 4000 + " " * 4000 + "b" * 4000 + "c" * 4000
    intent = proactive_intent(service, text=text, transport=transport)
    claim = service.claim("a" * 32)
    if transport == "server":
        delivery = claim["deliveries"][0]
        assert len(delivery["segments"]) == 4
        assert "".join(part["text"] for part in delivery["segments"]) == text
        assert settle_parts(service, delivery)["status"] == "acked"
    stored = service.application.runtime_state.outbound_intents.inspect(intent.intent_id)
    assert stored.origin_run_id is None and stored.status == OutboundIntentStatus.ACKED
    assert [receipt.ordinal for receipt in stored.segments] == [0, 1, 2, 3]
    assert all(receipt.status.value == "acked" and receipt.platform_receipt_id for receipt in stored.segments)
    parts = service.history.framework_response_parts("intent:" + intent.intent_id)
    assert [part["ordinal"] for part in parts] == [0, 1, 2, 3]
    metadata = service.history.framework_message_parts([part["platform_message_id"] for part in parts])
    assert all(part["response_segment_count"] == 4 and part["response_delivery_status"] == "delivered"
               and part["response_error_code"] is None for part in metadata.values())
    if transport == "personal":
        rows = service.messages(**{key: value for key, value in scope(transport).items() if key != "transport"})["messages"]
        assert "".join(row["text"] for row in rows if row.get("response_id") == "intent:" + intent.intent_id) == text
    assert observed_run(service, submitted["run_id"], transport)["run_id"] == submitted["run_id"]


@pytest.mark.parametrize("transport", ["personal", "server"])
def test_proactive_partial_failure_keeps_prefix_and_invalidates_origin_run_cache(channel, transport, monkeypatch):
    service, _, _ = channel
    submitted = submit_complete(service, message(**scope(transport)))
    initial = service.claim("a" * 32)
    if transport == "server":
        settle_parts(service, initial["deliveries"][0])
    cached = service.observe(**scope(transport), request_ids=["d" * 32])
    assert cached["framework_runs"][0]["delivery_status"] == "delivered"
    intent = proactive_intent(service, text="a" * 4000 + "b" * 4000 + "c" * 4000 + "d" * 4000,
                              transport=transport, origin_run_id=submitted["run_id"])
    if transport == "personal":
        original = service.history.record_message
        def fail_second(**kwargs):
            if kwargs["request_id"] == intent.intent_id and kwargs["text"].startswith("b"):
                raise OSError("private history detail")
            return original(**kwargs)
        with monkeypatch.context() as patch:
            patch.setattr(service.history, "record_message", fail_second)
            assert service.claim("a" * 32) == {"deliveries": []}
    else:
        delivery = service.claim("a" * 32)["deliveries"][0]
        assert settle_parts(service, delivery, status="publication_uncertain", prefix=1,
                            error_code="provider.private-code")["status"] == "publication_uncertain"
    stored = service.application.runtime_state.outbound_intents.inspect(intent.intent_id)
    assert stored.status == OutboundIntentStatus.PUBLICATION_UNCERTAIN
    assert stored.partial_delivery
    assert stored.segments[0].status.value == "acked" and stored.segments[0].platform_receipt_id
    assert stored.segments[1].status.value == "publication_uncertain"
    parts = service.history.framework_response_parts("intent:" + intent.intent_id)
    assert [part["ordinal"] for part in parts] == [0]
    metadata = service.history.framework_message_parts([part["platform_message_id"] for part in parts])
    assert next(iter(metadata.values()))["response_delivery_status"] == "publication_uncertain"
    assert "private" not in json.dumps(metadata)
    run = service.observe(**scope(transport), request_ids=cached["run_request_ids"])["framework_runs"][0]
    assert run["terminal"] and run["status"] == "failed" and run["delivery_status"] == "publication_uncertain"
    assert service.claim("a" * 32) == {"deliveries": []}


@pytest.mark.parametrize(("operation", "payload"), [
    ("framework.responses.settle", {}),
    ("framework.history.messages", {"workspace_id": "a" * 32}),
    ("framework.responses.claim", {"workspace_id": "a" * 32, "limit": True}),
    ("framework.message.submit", {"owner_id": "forged-owner"}),
    ("framework.settings.update", {"enabled": True}),
])
def test_ipc_rejects_missing_foreign_or_coerced_fields(channel, operation, payload):
    service, _, _ = channel
    with pytest.raises(ValueError):
        service.handle(operation, payload)


def test_framework_ui_save_readback_and_dirty_refresh_guard():
    source = Path("core/beichen_hub/native_ui/external.js").read_text(encoding="utf-8")
    script = r'''
const assert = require("node:assert/strict");
const fields = {};
const byId = id => fields[id] ||= {value: "", checked: true, disabled: false, textContent: ""};
const app = {html: "", get innerHTML() { return this.html; }, set innerHTML(html) {
  this.html = html;
  byId("frameworkTtsReplyPolicy").value = html.match(/<option value="([^"]+)" selected>/)?.[1] || "voice_input_only";
}};
const escapeHtml = value => value;
const refreshToolbarMarkup = () => "";
const mountV3PageFrame = () => {};
let refresh;
const createRefreshController = value => { refresh = value; return {bind() {}}; };
const jsonBody = value => ({method: "POST", body: JSON.stringify(value)});
let settings = {revision: 0, group_require_trigger: false, group_regex_triggers: [], join_connected_servers: false,
                tts_reply_policy: "voice_input_only", meme_enabled: true};
let failSave = false, mismatchReadback = false;
const api = async (url, request) => {
  assert(url.startsWith("/api/framework/"));
  if (url.endsWith("/profile")) return {display_name: "Current"};
  if (request) {
    if (failSave) throw new Error("synthetic save failure");
    const candidate = JSON.parse(request.body);
    assert.equal(candidate.expected_revision, settings.revision);
    assert(!Object.hasOwn(candidate, "group_require_trigger"));
    settings = {revision: settings.revision + 1, group_require_trigger: true,
                group_regex_triggers: candidate.group_regex_triggers, join_connected_servers: candidate.join_connected_servers,
                tts_reply_policy: candidate.tts_reply_policy, meme_enabled: candidate.meme_enabled};
  }
  if (!request && mismatchReadback) return {...settings, tts_reply_policy: "always_text"};
  return {...settings};
};
''' + source + r'''
(async () => {
  await loadExternalFrameworkV3();
  assert(!app.innerHTML.includes("frameworkRequireTrigger"));
  assert(app.innerHTML.includes("frameworkJoinServers"));
  assert(app.innerHTML.includes("frameworkMemeEnabled"));
  assert(app.innerHTML.includes('aria-describedby="frameworkTtsReplyNote"'));
  assert(app.innerHTML.includes('>语音输入时使用语音回复</option>'));
  assert(app.innerHTML.includes("自动（暂按语音输入时使用语音回复）"));
  assert(app.innerHTML.includes("仅用于本机个人对话"));
  assert.equal(byId("frameworkTtsReplyPolicy").value, "voice_input_only");
  byId("frameworkJoinServers").checked = true;
  byId("frameworkJoinServers").onchange();
  byId("frameworkMemeEnabled").checked = false;
  byId("frameworkMemeEnabled").onchange();
  byId("frameworkRegex").value = "^help\nurgent";
  byId("frameworkRegex").oninput();
  assert(refresh.hasDraft());
  await byId("frameworkSave").onclick();
  assert.equal(settings.group_require_trigger, true);
  assert.equal(settings.join_connected_servers, true);
  assert.equal(settings.meme_enabled, false);
  assert.equal(settings.revision, 1);
  assert.deepEqual(settings.group_regex_triggers, ["^help", "urgent"]);
  assert(!refresh.hasDraft());
  assert.equal(byId("frameworkSave").disabled, false);
  for (const policy of ["always_voice", "always_text", "automatic", "voice_input_only"]) {
    byId("frameworkTtsReplyPolicy").value = policy;
    byId("frameworkTtsReplyPolicy").onchange();
    assert(refresh.hasDraft());
    await byId("frameworkSave").onclick();
    assert.equal(settings.tts_reply_policy, policy);
    assert(!refresh.hasDraft());
    await loadExternalFrameworkV3();
    assert.equal(byId("frameworkTtsReplyPolicy").value, policy);
  }
  byId("frameworkTtsReplyPolicy").value = "always_voice";
  byId("frameworkTtsReplyPolicy").onchange();
  failSave = true;
  await byId("frameworkSave").onclick();
  assert(refresh.hasDraft());
  assert.equal(byId("frameworkTtsReplyPolicy").value, "always_voice");
  assert.equal(byId("frameworkSave").disabled, false);
  assert.equal(byId("externalFrameworkState").textContent, "保存失败：synthetic save failure；当前输入已保留。");
  failSave = false;
  await byId("frameworkSave").onclick();
  assert(!refresh.hasDraft());
  byId("frameworkTtsReplyPolicy").value = "automatic";
  byId("frameworkTtsReplyPolicy").onchange();
  mismatchReadback = true;
  await byId("frameworkSave").onclick();
  assert(refresh.hasDraft());
  assert.equal(byId("frameworkTtsReplyPolicy").value, "automatic");
  assert.equal(byId("frameworkSave").disabled, false);
  assert(byId("externalFrameworkState").textContent.includes("回读不一致"));
})().catch(error => { console.error(error); process.exitCode = 1; });
'''
    result = subprocess.run(["node", "-e", script], capture_output=True, text=True, check=False)
    assert result.returncode == 0, result.stderr


def test_native_framework_configuration_api_is_independent_and_read_back(tmp_path):
    from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig
    from .test_native_frontend import request_json, TEST_ACCESS_TOKEN

    application = BeichenApplication(project_root=tmp_path, maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
    frontend = application.create_native_frontend(port=0, access_token=TEST_ACCESS_TOKEN)
    application.start()
    frontend.start()
    try:
        _, settings = request_json(frontend.url + "/api/framework/settings")
        assert settings == {"revision": 0, "group_require_trigger": True, "group_regex_triggers": [],
                            "join_connected_servers": False, "tts_reply_policy": "voice_input_only", "meme_enabled": True}
        qq_before = application.napcat_settings.load().model_dump(mode="json")
        roles_before = application.model_role_settings.get()["roles"]
        _, saved = request_json(frontend.url + "/api/framework/settings", method="POST", payload={
            "expected_revision": 0, "group_require_trigger": False, "group_regex_triggers": ["help"],
            "tts_reply_policy": "always_text", "meme_enabled": False,
        })
        assert request_json(frontend.url + "/api/framework/settings")[1] == saved
        assert saved["group_require_trigger"] is True
        assert saved["tts_reply_policy"] == "always_text"
        assert saved["meme_enabled"] is False
        _, saved_without_legacy_flag = request_json(frontend.url + "/api/framework/settings", method="POST", payload={
            "expected_revision": saved["revision"], "group_regex_triggers": ["^urgent"],
        })
        assert saved_without_legacy_flag == {**saved, "revision": saved["revision"] + 1,
                                             "group_regex_triggers": ["^urgent"]}
        assert request_json(frontend.url + "/api/framework/settings")[1] == saved_without_legacy_flag
        assert request_json(frontend.url + "/api/framework/profile")[1]["display_name"]
        assert application.napcat_settings.load().model_dump(mode="json") == qq_before
        assert application.model_role_settings.get()["roles"] == roles_before
    finally:
        frontend.stop()
        application.stop()
