from __future__ import annotations

from copy import deepcopy
from types import SimpleNamespace

import pytest

from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig, SameActorConfirmationPolicy
from core.beichen_hub.connectors import NapCatQQConnector
from core.beichen_hub.contracts import (
    ActorKind,
    HubResponse,
    HubResponseKind,
    HubRunStatus,
    ResponseDeliveryStatus,
    ResponseTextItem,
    SubmissionResult,
    new_response_id,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.information_control import ChannelPath, LegacyInboundEventAdapter
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION as BIND,
    CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION as ISSUE,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION as RELEASE,
    CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION as DISPATCH,
    CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA as HOST_SCOPE,
    _owned_qq_speech_feedback_path,
    _SidecarYichenHostBridge,
)
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.beichen_hub.speech_delivery import submit_speech_failure
from core.beichen_hub.xingshi_graph.context_provider import HostCognitionContextProvider
from core.llm_core import ChatOutput, ReasoningOutputItem, TextOutputItem
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.base import ProviderResult
from tests.beichen_hub.test_application_phase1 import wait_until
from tests.beichen_hub.test_response_outbox import service_for
from tests.conftest import config_dir, test_placeholder_adapter

_COGNITION = "xingshi.cognition.context"
_ERROR = "speech.inference_failed"
_CONTEXT_INVALID = "sidecar.host_gateway_context_invalid"
_EMPTY_CONTEXT = {
    "fast_map_hits": [],
    "relationship_hits": [],
    "output_bytes": len(b'{"fast_map_hits":[],"relationship_hits":[]}'),
    "truncated": False,
}
_SCOPE = {
    "owner_id": "original-owner",
    "principal_id": "original-principal",
    "workspace_id": "original-workspace",
    "desktop_session_id": "original-desktop-session",
    "desktop_worker_generation": 1,
}


class _Gateway:
    """Offline stand-in for the unchanged native QQ channel and actor checks."""

    def __init__(self, host_scope):
        self.host_scope = host_scope
        self.calls = []
        self.authorities = {}
        self.cognition_queries = []

    def request(self, *, parent_request_id, operation, payload):
        assert parent_request_id == "isolated-broker"
        self.calls.append((operation, deepcopy(payload)))
        if operation == ISSUE:
            path = ChannelPath.model_validate(payload["cognition_channel_path"])
            prefix, _, target = payload["session_id"].rpartition(":")
            scope = {"qq:private": "direct", "qq:group": "group"}[prefix]
            receiver = path.stable_endpoint.removeprefix("qq:")
            if (
                path.ingress_domain != "external_channel"
                or not path.stable_endpoint.startswith("qq:")
                or not receiver.isascii()
                or not receiver.isdecimal()
                or not 0 < int(receiver) < 2**64
                or path.activity_scope != f"{scope}:{target}"
            ):
                raise SidecarHostGatewayError("beichen.connector_ingress_authority_scope_mismatch")
            token = f"token-{len(self.calls)}"
            self.authorities[token] = (payload, None)
            return {
                "authority_token": token,
                "expires_in_seconds": 600,
                "host_scope": self.host_scope,
            }
        issue, run_id = self.authorities[payload["authority_token"]]
        if operation == BIND:
            assert run_id is None and issue["event_id"] == payload["event_id"]
            self.authorities[payload["authority_token"]] = (issue, payload["run_id"])
            return {"bound": True}
        assert run_id == payload["run_id"]
        if operation == RELEASE:
            del self.authorities[payload["authority_token"]]
            return {"released": True}
        assert operation == DISPATCH and run_id is not None
        if payload["operation"] == _COGNITION:
            path = issue["cognition_channel_path"]
            expected = {
                "source_adapter": path["ingress_domain"],
                "source_instance_id": path["stable_endpoint"],
                "session_id": path["activity_scope"],
                "actor_external_id": issue["actor_external_id"],
            }
            if any(payload["payload"].get(field) != value for field, value in expected.items()):
                raise SidecarHostGatewayError("xingshi.cognition.context_scope_mismatch")
            self.cognition_queries.append((run_id, deepcopy(payload["payload"])))
            return _EMPTY_CONTEXT
        return {"accepted": True}


@pytest.fixture
def state(tmp_path):
    service = service_for(tmp_path)
    service.start()
    try:
        yield service
    finally:
        service.stop()


def _case(state, *, group=False, scope=None, prepared=True):
    connector = NapCatQQConnector()
    incoming = {
        "post_type": "message",
        "message_type": "group" if group else "private",
        "self_id": 10001,
        "user_id": 10002,
        "message_id": 1,
        "message": (
            [
                {"type": "at", "data": {"qq": "10001"}},
                {"type": "text", "data": {"text": "synthetic private chat body"}},
            ]
            if group else "synthetic private chat body"
        ),
        "sender": {"nickname": "synthetic user name"},
        **({"group_id": 10003} if group else {}),
    }
    origin = connector.bridge.to_inbound_event(connector.information_from_onebot_event(incoming))
    if scope is not None:
        origin = origin.model_copy(update={"source": origin.source.model_copy(
            update={"metadata": {**origin.source.metadata, HOST_SCOPE: scope}},
        )})

    def submit(event):
        return state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )

    admission = submit(origin)
    response = HubResponse(
        run_id=admission.run_id,
        inbound_event_id=origin.event_id,
        sequence=1,
        kind=HubResponseKind.FINAL,
        reply_target=origin.reply_target,
        items=[ResponseTextItem(text="synthetic fallback text")],
    )
    outbox = state.response_outbox
    outbox.enqueue(response, emission_key="synthetic-response")
    delivery, = outbox.claim(consumer_id="test", lease_seconds=30)
    if prepared:
        outbox.save_preparation(
            response.response_id, consumer_id="test", lease_id=delivery.lease_id,
            prepared_delivery={"attachments": [], "speech_error": _ERROR},
        )
    outbox.ack(response.response_id, consumer_id="test", lease_id=delivery.lease_id)
    runtime = SimpleNamespace(
        inspect_response=outbox.inspect,
        get_run_record=state.run_repository.get,
        submit_event=submit,
    )
    feedback = submit_speech_failure(runtime, response, _ERROR)
    return SimpleNamespace(
        application=SimpleNamespace(runtime=runtime, runtime_state=state),
        origin=state.run_repository.get(admission.run_id),
        feedback=state.run_repository.get(feedback.run_id),
        response=response,
    )


def _bridge(case, gateway, *, feedback=None):
    bridge = _SidecarYichenHostBridge(gateway)
    bridge.bind_self_repair(
        lambda run_id: (
            feedback or case.feedback.root_event
            if run_id == case.feedback.state.run_id else case.origin.root_event
        ),
        lambda *_: None,
        speech_feedback_path_provider=lambda event: _owned_qq_speech_feedback_path(case.application, event),
    )
    bridge.install_connector_ingress("isolated-broker")
    return bridge


def _query(event):
    return {
        "source_adapter": event.source.adapter,
        "source_instance_id": event.source.instance_id,
        "actor_external_id": event.actor.external_id,
        "actor_kind": event.actor.kind.value,
        "session_id": event.session.session_id,
        "session_scope": event.session.scope.value,
        "query_text": "synthetic repair context",
    }


@pytest.mark.parametrize("group", [False, True], ids=["private", "group"])
@pytest.mark.parametrize("scope", [None, _SCOPE], ids=["headless", "desktop"])
def test_delivered_qq_feedback_restores_only_the_original_channel(state, group, scope):
    case = _case(state, group=group, scope=scope)
    current_scope = {**scope, "desktop_worker_generation": 2} if scope else None
    gateway = _Gateway(current_scope)
    bridge = _bridge(case, gateway)
    feedback = case.feedback.root_event
    query = _query(feedback)
    assert bridge.request(case.feedback.state.run_id, _COGNITION, query) == _EMPTY_CONTEXT
    assert [operation for operation, _ in gateway.calls] == [ISSUE, BIND, DISPATCH]
    issue = gateway.calls[0][1]
    path = {
        "ingress_domain": "external_channel",
        "stable_endpoint": "qq:10001",
        "activity_scope": "group:10003" if group else "direct:10002",
    }
    assert issue["cognition_channel_path"] == path
    assert issue["actor_external_id"] == feedback.actor.external_id == "beichen-speech-delivery"
    assert feedback.actor.kind == ActorKind.SERVICE
    assert feedback.actor.metadata == {} and feedback.actor.display_name is None
    assert feedback.raw_payload is None and "standard_information" not in feedback.metadata
    assert "synthetic private chat body" not in feedback.model_dump_json()
    assert state.information_control.query(event_id=feedback.event_id) is None
    assert gateway.calls[-1][1]["payload"] == {
        **query, "source_adapter": "external_channel", "source_instance_id": "qq:10001",
        "session_id": path["activity_scope"],
    }
    assert query["source_instance_id"] == "napcat-main"


@pytest.mark.parametrize("proof", [
    "forged_standard", "other_run", "unknown_response", "target", "session", "actor",
    "no_admission", "different_path", "no_speech_preparation", "nondelivered",
])
def test_invalid_qq_feedback_cannot_issue_authority(state, monkeypatch, proof):
    case = _case(state, prepared=proof != "no_speech_preparation")
    feedback = case.feedback.root_event
    if proof == "forged_standard":
        feedback = feedback.model_copy(update={
            "metadata": {**feedback.metadata, "standard_information": {
                "actor": {"kind": "user", "external_id": "10002", "metadata": {"self_id": "99999"}},
            }},
        })
    elif proof == "other_run":
        feedback = feedback.model_copy(update={"payload": feedback.payload.model_copy(
            update={"data": {**feedback.payload.data, "run_id": case.feedback.state.run_id}},
        )})
    elif proof == "unknown_response":
        response_id = new_response_id()
        feedback = feedback.model_copy(update={
            "deduplication_key": f"speech-feedback:{response_id}",
            "payload": feedback.payload.model_copy(
                update={"data": {**feedback.payload.data, "response_id": response_id}},
            ),
        })
    elif proof == "target":
        feedback = feedback.model_copy(update={"reply_target": feedback.reply_target.model_copy(
            update={"address": {"scope": "direct", "user_id": "99999"}},
        )})
    elif proof == "session":
        feedback = feedback.model_copy(update={"session": feedback.session.model_copy(
            update={"session_id": "qq:private:99999"},
        )})
    elif proof == "actor":
        feedback = feedback.model_copy(update={"actor": feedback.actor.model_copy(
            update={"display_name": "impersonated user"},
        )})
    elif proof == "no_admission":
        monkeypatch.setattr(state.information_control, "query", lambda **_: None)
    elif proof == "different_path":
        row = state.information_control.query(event_id=case.origin.root_event.event_id)
        information = row.channel_information.model_copy(update={"path": row.channel_information.path.model_copy(
            update={"stable_endpoint": "qq:99999"},
        )})
        monkeypatch.setattr(state.information_control, "query",
                            lambda **_: row.model_copy(update={"channel_information": information}))
    elif proof == "nondelivered":
        delivery = state.response_outbox.inspect(case.response.response_id)
        monkeypatch.setattr(case.application.runtime, "inspect_response", lambda _: delivery.model_copy(
            update={"status": ResponseDeliveryStatus.PENDING},
        ))

    gateway = _Gateway(None)
    bridge = _bridge(case, gateway, feedback=feedback)
    with pytest.raises(SidecarHostGatewayError, match=_CONTEXT_INVALID):
        bridge.request(case.feedback.state.run_id, _COGNITION, _query(feedback))
    assert gateway.calls == []


@pytest.mark.parametrize(("original", "current"), [
    (_SCOPE, {**_SCOPE, "owner_id": "other-owner"}),
    (_SCOPE, {**_SCOPE, "principal_id": "other-principal"}),
    (_SCOPE, {**_SCOPE, "workspace_id": "other-workspace"}),
    (_SCOPE, None),
    (None, _SCOPE),
])
def test_qq_feedback_does_not_adopt_a_different_or_new_desktop_scope(state, original, current):
    case = _case(state, scope=original)
    gateway = _Gateway(current)
    bridge = _bridge(case, gateway)
    with pytest.raises(SidecarHostGatewayError, match=_CONTEXT_INVALID):
        bridge.request(case.feedback.state.run_id, _COGNITION, _query(case.feedback.root_event))
    assert [operation for operation, _ in gateway.calls] == [ISSUE, RELEASE]
    assert gateway.authorities == {}
    assert state.response_outbox.inspect(case.response.response_id).status == ResponseDeliveryStatus.DELIVERED


def test_qq_feedback_projects_neither_mismatched_queries_nor_other_operations(state):
    case = _case(state)
    gateway = _Gateway(None)
    bridge = _bridge(case, gateway)
    query = _query(case.feedback.root_event)
    run_id = case.feedback.state.run_id
    for forged in (
        {**query, "source_instance_id": "qq:99999"},
        {**query, "session_id": "qq:private:99999"},
        {**query, "actor_external_id": case.origin.root_event.actor.external_id},
        {**query, "actor_kind": "user"},
    ):
        with pytest.raises(SidecarHostGatewayError, match="xingshi.cognition.context_scope_mismatch"):
            bridge.request(run_id, _COGNITION, forged)
        assert gateway.calls[-1][1]["payload"] == forged
    assert bridge.request(run_id, "xingshi.business.query", query) == {"accepted": True}
    assert gateway.calls[-1][1]["payload"] == query


def test_ordinary_qq_ingress_does_not_get_feedback_query_projection(state):
    case = _case(state)
    gateway = _Gateway(None)
    bridge = _bridge(case, gateway)
    origin = case.origin.root_event
    run_id = case.origin.state.run_id

    def bind_origin(event, bind):
        accepted = SubmissionResult(
            event_id=event.event_id, run_id=run_id, accepted=True, scheduled=True,
            current_status=HubRunStatus.RUNNING,
        )
        bind(accepted)
        return accepted

    bridge.submit_connector_event(origin, bind_origin, record_activity=False)
    query = _query(origin)
    with pytest.raises(SidecarHostGatewayError, match="xingshi.cognition.context_scope_mismatch"):
        bridge.request(run_id, _COGNITION, query)
    assert gateway.calls[-1][1]["payload"] == query
    original_path = LegacyInboundEventAdapter().channel_path(origin)
    canonical = {
        **query,
        "source_adapter": original_path.ingress_domain.value,
        "source_instance_id": original_path.stable_endpoint,
        "session_id": original_path.activity_scope,
    }
    assert bridge.request(run_id, _COGNITION, canonical) == _EMPTY_CONTEXT


def test_live_prompt_pipeline_restores_qq_feedback_without_inbound_experience(
    tmp_path, config_dir, monkeypatch, test_placeholder_adapter,
):
    answers = iter(("Original fallback text", "Speech repair note"))
    create_adapter = LLMManager._create_adapter

    def execute(request, progress=None, resume_state=None):
        return ProviderResult(data=ChatOutput(items=[
            ReasoningOutputItem(text="Synthetic provider reasoning"),
            TextOutputItem(text=next(answers)),
        ], finish_reason="stop").to_event_data())

    def test_adapter(manager, channel):
        adapter = create_adapter(manager, channel)
        if channel.adapter == "test_placeholder":
            adapter.execute = execute
        return adapter

    monkeypatch.setattr(LLMManager, "_create_adapter", test_adapter)
    gateway = _Gateway(None)
    bridge = _SidecarYichenHostBridge(gateway)
    cognition = HostCognitionContextProvider(bridge)
    app = BeichenApplication(
        project_root=tmp_path, core_config_dir=config_dir,
        additional_context_providers=(cognition,),
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    bridge.bind_self_repair(
        lambda run_id: app.runtime_state.run_repository.get(run_id).root_event,
        lambda *_: None,
        speech_feedback_path_provider=lambda event: _owned_qq_speech_feedback_path(app, event),
    )
    bridge.install_connector_ingress("isolated-broker")
    app.start()
    try:
        app.model_role_settings.update({"roles": {
            "primary_chat": {"enabled": True, "channel_id": "local_a", "model_id": "local_all"},
        }})
        connector = app.napcat_connector
        event = connector.bridge.to_inbound_event(connector.information_from_onebot_event({
            "post_type": "message", "message_type": "private", "self_id": 10001,
            "user_id": 10002, "message_id": 2, "message": "synthetic prompt pipeline",
        }))
        original = bridge.submit_connector_event(
            event, app.runtime.submit_event_with_acceptance, record_activity=False,
        )

        def wait_for_completion(run_id):
            wait_until(lambda: app.runtime.get_run(run_id).status in {
                HubRunStatus.COMPLETED, HubRunStatus.FAILED,
            })
            run = app.runtime.get_run(run_id)
            assert run.status == HubRunStatus.COMPLETED, run.failure_code

        wait_for_completion(original.run_id)
        target = event.reply_target
        delivery, = app.runtime.claim_responses(
            adapter=target.adapter, instance_id=target.instance_id,
            consumer_id="fake-onebot", run_id=original.run_id, lease_seconds=30,
        )
        lease = {"consumer_id": delivery.consumer_id, "lease_id": delivery.lease_id}
        app.runtime.save_response_preparation(
            delivery.response.response_id, **lease,
            prepared_delivery={"attachments": [], "speech_error": _ERROR},
        )
        app.runtime.ack_response(delivery.response.response_id, **lease)
        feedback = app.onebot_server._speech_failure_feedback(delivery.response, _ERROR)
        wait_for_completion(feedback.run_id)
        assert app.runtime_state.information_control.query(event_id=feedback.event_id) is None
        matching = [payload for run_id, payload in gateway.cognition_queries if run_id == feedback.run_id]
        assert matching and all(
            (payload["source_instance_id"], payload["session_id"], payload["actor_external_id"], payload["actor_kind"])
            == ("qq:10001", "direct:10002", "beichen-speech-delivery", "service")
            for payload in matching
        )
        delivered, = app.runtime.inspect_run_responses(feedback.run_id)
        assert delivered.response.metadata["automatic_speech_disabled"] is True
        assert delivered.response.items[0].text == "Speech repair note"
        assert app.runtime.inspect_response(delivery.response.response_id).status == ResponseDeliveryStatus.DELIVERED
    finally:
        app.stop()
