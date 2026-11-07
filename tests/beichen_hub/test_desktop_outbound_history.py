from pathlib import Path

from core.beichen_hub.contracts import OutboundIntent, outbound_text_digest
from core.beichen_hub.conversation_history import ConversationHistoryStore
from core.beichen_hub.outbound import stable_outbound_route
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
    SidecarApplicationRuntime,
)
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError


def _intent(
    text: str = "北辰主动发送的正式消息",
    *,
    workspace_id: str = "workspace-1",
    person_id: str = "person-1",
    principal_id: str = "native-channel-1",
    idempotency_key: str = "desktop-history-1",
) -> OutboundIntent:
    target = {"session_id": "session-1", "workspace_id": workspace_id}
    route = stable_outbound_route(
        owner_id=person_id,
        principal_id=principal_id,
        connector_id="native.interaction.main",
        connector_instance="native-default",
        display_label="当前易辰会话",
        channel_kind="desktop_conversation",
        physical_target=target,
        route_revision=1,
    )
    return OutboundIntent(
        owner_id=route.owner_id,
        principal_id=route.principal_id,
        route_id=route.route_id,
        route_revision=route.route_revision,
        route_fingerprint=route.route_fingerprint,
        connector_id=route.connector_id,
        connector_instance=route.connector_instance,
        route_label=route.display_label,
        physical_target=target,
        text=text,
        text_digest=outbound_text_digest(text),
        message_summary=text,
        idempotency_key=idempotency_key,
        reason="test durable desktop conversation delivery",
    )


def test_desktop_outbound_persists_before_emitting_the_live_wake(
    tmp_path: Path,
) -> None:
    runtime = SidecarApplicationRuntime(
        SidecarRoots(
            data_root=tmp_path / "data",
            resource_root=tmp_path / "resources",
        )
    )
    history = ConversationHistoryStore(runtime.roots.data_root)
    runtime.conversation_history = history
    intent = _intent()

    class InspectingBridge:
        def request(self, run_id, operation, payload):
            assert run_id == "run-1"
            messages = history.list_messages(
                workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
                actor_id="person-1",
                session_id="session-1",
            )["messages"]
            assert [message["message_id"] for message in messages] == [
                f"{intent.intent_id}:assistant"
            ]
            assert messages[0]["role"] == "assistant"
            return {"accepted": False}

    result = runtime._publish_desktop_outbound(
        InspectingBridge(),  # type: ignore[arg-type]
        "run-1",
        intent,
    )

    assert result == {
        "accepted": True,
        "delivery_id": f"{intent.intent_id}:assistant",
    }


def test_duplicate_desktop_publication_keeps_one_durable_message(
    tmp_path: Path,
) -> None:
    runtime = SidecarApplicationRuntime(
        SidecarRoots(
            data_root=tmp_path / "data",
            resource_root=tmp_path / "resources",
        )
    )
    history = ConversationHistoryStore(runtime.roots.data_root)
    runtime.conversation_history = history
    intent = _intent()

    class AcceptingBridge:
        def request(self, run_id, operation, payload):
            return {"accepted": True, "delivery_id": "host-wake-1"}

    bridge = AcceptingBridge()
    runtime._publish_desktop_outbound(bridge, "run-1", intent)  # type: ignore[arg-type]
    runtime._publish_desktop_outbound(bridge, "run-1", intent)  # type: ignore[arg-type]

    messages = history.list_messages(
        workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
        actor_id="person-1",
        session_id="session-1",
    )["messages"]
    assert len(messages) == 1
    assert messages[0]["message_id"] == f"{intent.intent_id}:assistant"
    assert history.list_messages(
        workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
        actor_id=intent.principal_id,
        session_id="session-1",
    )["messages"] == []


def test_live_wake_failure_does_not_reclassify_a_durable_message_as_unsent(
    tmp_path: Path,
) -> None:
    runtime = SidecarApplicationRuntime(
        SidecarRoots(
            data_root=tmp_path / "data",
            resource_root=tmp_path / "resources",
        )
    )
    history = ConversationHistoryStore(runtime.roots.data_root)
    runtime.conversation_history = history
    intent = _intent()

    class FailingBridge:
        def request(self, run_id, operation, payload):
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")

    result = runtime._publish_desktop_outbound(
        FailingBridge(),  # type: ignore[arg-type]
        "run-1",
        intent,
    )

    assert result == {
        "accepted": True,
        "delivery_id": f"{intent.intent_id}:assistant",
    }
    assert history.list_messages(
        workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
        actor_id="person-1",
        session_id="session-1",
    )["messages"][0]["text"] == intent.text


def test_desktop_outbound_history_uses_one_slot_across_personal_workspaces(
    tmp_path: Path,
) -> None:
    runtime = SidecarApplicationRuntime(
        SidecarRoots(
            data_root=tmp_path / "data",
            resource_root=tmp_path / "resources",
        )
    )
    history = ConversationHistoryStore(runtime.roots.data_root)
    runtime.conversation_history = history

    class AcceptingBridge:
        def request(self, run_id, operation, payload):
            return {"accepted": True, "delivery_id": f"{run_id}-wake"}

    runtime._publish_desktop_outbound(
        AcceptingBridge(),  # type: ignore[arg-type]
        "run-workspace-1",
        _intent(
            "来自工作区一",
            workspace_id="workspace-1",
            idempotency_key="desktop-history-workspace-1",
        ),
    )
    runtime._publish_desktop_outbound(
        AcceptingBridge(),  # type: ignore[arg-type]
        "run-person-2",
        _intent(
            "来自另一位使用者",
            workspace_id="workspace-2",
            person_id="person-2",
            idempotency_key="desktop-history-person-2",
        ),
    )
    runtime._publish_desktop_outbound(
        AcceptingBridge(),  # type: ignore[arg-type]
        "run-workspace-2",
        _intent(
            "来自工作区二",
            workspace_id="workspace-2",
            idempotency_key="desktop-history-workspace-2",
        ),
    )

    messages = history.list_messages(
        workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
        actor_id="person-1",
        session_id="session-1",
    )["messages"]
    assert [message["text"] for message in messages] == [
        "来自工作区一",
        "来自工作区二",
    ]
    assert [
        message["text"]
        for message in history.list_messages(
            workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
            actor_id="person-2",
            session_id="session-1",
        )["messages"]
    ] == ["来自另一位使用者"]
    assert history.list_messages(
        workspace_id="workspace-1",
        actor_id="person-1",
        session_id="session-1",
    )["messages"] == []
