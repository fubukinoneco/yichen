import json
from types import SimpleNamespace

from core.beichen_hub import (
    AssetRef,
    BeichenApplication,
    ConnectorRuntimeBridge,
    EventType,
    InformationType,
    InteractionKind,
    InteractionResponsePayload,
    LLMCoreMaintenanceConfig,
    LocalCameraConnector,
    MessagePayload,
    NativeInteractionConnector,
    PayloadPartType,
    RunDirectiveKind,
    SystemEventPayload,
)
from core.beichen_hub.capabilities import OutboundMessagingCapabilityProvider
from core.beichen_hub.command_router import CommandRoutingProcessor
from core.beichen_hub.information_control import LegacyInboundEventAdapter


def test_native_connector_maps_to_runtime_event_without_exposing_raw_protocol() -> None:
    connector = NativeInteractionConnector()
    information = connector.text_information(
        text="hello through standard information",
        channel_id="local_placeholder",
        model_id="local_all",
        session_id="native-session",
        workspace_id="workspace-1",
    )
    assert information.information_type == InformationType.MESSAGE
    assert information.connector_id == "native.interaction.main"
    assert information.direct_user_interaction is True

    event = ConnectorRuntimeBridge().to_inbound_event(information)

    assert event.event_type == EventType.MESSAGE
    assert isinstance(event.payload, MessagePayload)
    assert event.source.adapter == "native_frontend"
    assert event.source.module_id == "native.interaction.main"
    assert event.direct_user_interaction is True
    assert event.source.metadata["source"]["metadata"]["workspace_id"] == (
        "workspace-1"
    )
    assert event.source.metadata["source"]["metadata"]["standard_source"] == (
        "来自易辰中枢"
    )
    assert event.reply_target is not None
    assert event.reply_target.adapter == "native_frontend"
    assert event.metadata["standard_information"]["information_id"] == (
        information.information_id
    )


def test_native_connector_can_use_the_composed_ingress_submitter() -> None:
    captured = []

    class Runtime:
        def submit_event(self, _event):
            raise AssertionError("direct runtime ingress must not be used")

    def submit_through_ingress(event):
        captured.append(event)
        return SimpleNamespace(
            model_dump=lambda **_kwargs: {
                "run_id": "run_" + "1" * 32,
                "accepted": True,
                "scheduled": True,
            }
        )

    result = NativeInteractionConnector().submit_text(
        SimpleNamespace(runtime=Runtime()),
        text="hello through composed ingress",
        channel_id="unused",
        model_id="unused",
        session_id="native-session",
        external_event_id="native-ingress-1",
        event_submitter=submit_through_ingress,
    )

    assert result["accepted"] is True
    assert len(captured) == 1
    assert captured[0].direct_user_interaction is True


def test_native_connector_keeps_media_preprocess_hint_in_one_standard_event() -> None:
    connector = NativeInteractionConnector()
    information = connector.text_information(
        text="",
        channel_id="local_placeholder",
        model_id="local_all",
        session_id="native-session",
        workspace_id="workspace-1",
        internal_hints=[
            (
                "speech_transcription_failed",
                "内部信息：桌面语音无法转录。",
            )
        ],
    )

    assert [part.part_type for part in information.payload_parts] == [
        PayloadPartType.SYSTEM_HINT
    ]
    assert information.payload_parts[0].metadata == {
        "source": "native_media_preprocessing",
        "code": "speech_transcription_failed",
    }
    assert information.metadata["media_preprocessing"] == [
        {
            "source": "native_media_preprocessing",
            "code": "speech_transcription_failed",
        }
    ]
    event = connector.bridge.to_inbound_event(information)
    assert isinstance(event.payload, MessagePayload)
    assert len(event.payload.content) == 1
    hint = event.payload.content[0]
    assert hint.kind == "structured"
    assert hint.content_type == "system_hint"
    assert hint.data["content"] == "内部信息：桌面语音无法转录。"
    assert hint.data["metadata"] == information.payload_parts[0].metadata


def test_native_submit_binds_the_desktop_host_scope_to_the_runtime_event() -> None:
    captured = []

    class Runtime:
        def submit_event(self, event):
            captured.append(event)
            return SimpleNamespace(model_dump=lambda **_kwargs: {"run_id": "run-1"})

    trusted_scope = {
        "owner_id": "person-1",
        "principal_id": "person-1",
        "workspace_id": "workspace-1",
        "desktop_session_id": "native-session",
        "desktop_worker_generation": 23,
    }
    NativeInteractionConnector().submit_text(
        SimpleNamespace(runtime=Runtime()),
        text="capture the current page",
        channel_id="unused",
        model_id="unused",
        session_id="native-session",
        workspace_id="workspace-1",
        actor_id="person-1",
        trusted_host_scope=trusted_scope,
    )

    assert captured[0].source.metadata["beichen_trusted_host_scope"] == trusted_scope


def test_native_submit_keeps_formal_owner_separate_from_exact_device_principal() -> None:
    captured = []

    class Runtime:
        def submit_event(self, event):
            captured.append(event)
            return SimpleNamespace(model_dump=lambda **_kwargs: {"run_id": "run-1"})

    principal_id = "a" * 64
    trusted_scope = {
        "owner_id": "formal-person-1",
        "principal_id": principal_id,
        "workspace_id": "workspace-1",
        "desktop_session_id": "native-session",
        "desktop_worker_generation": 23,
    }
    NativeInteractionConnector().submit_text(
        SimpleNamespace(runtime=Runtime()),
        text="resolve this exact native device",
        channel_id="unused",
        model_id="unused",
        session_id="native-session",
        workspace_id="workspace-1",
        actor_id="formal-person-1",
        trusted_host_scope=trusted_scope,
    )

    event = captured[0]
    assert event.actor.external_id == principal_id
    assert "authorization" not in event.actor.metadata
    assert "authorization" not in event.source.metadata
    assert event.source.metadata["beichen_trusted_host_scope"] == trusted_scope


def test_native_connector_submits_a_typed_interaction_without_execution_context() -> None:
    captured = []

    class Runtime:
        def submit_event(self, event):
            captured.append(event)
            return SimpleNamespace(
                model_dump=lambda **_kwargs: {"run_id": event.payload.run_id}
            )

    connector = NativeInteractionConnector()
    result = connector.submit_interaction(
        SimpleNamespace(runtime=Runtime()),
        run_id="run_" + "a" * 32,
        interaction_id="wait_" + "b" * 32,
        interaction_kind=InteractionKind.INPUT,
        text="继续处理这个文件",
        channel_id="volcengine",
        model_id="ark-code-latest",
        session_id="native-session",
        workspace_id="workspace-1",
        actor_id="person-1",
        external_event_id="interaction-request-1",
    )

    assert result["run_id"] == "run_" + "a" * 32
    assert len(captured) == 1
    event = captured[0]
    assert isinstance(event.payload, InteractionResponsePayload)
    assert event.payload.interaction_kind == InteractionKind.INPUT
    assert event.payload.content[0].text == "继续处理这个文件"
    assert event.execution is None
    assert event.source.adapter == "native_frontend"
    assert event.actor.external_id == "person-1"


def test_native_interaction_preserves_the_exact_desktop_principal_scope() -> None:
    captured = []

    class Runtime:
        def submit_event(self, event):
            captured.append(event)
            return SimpleNamespace(
                model_dump=lambda **_kwargs: {"run_id": event.payload.run_id}
            )

    principal_id = "a" * 64
    trusted_scope = {
        "owner_id": "formal-person-1",
        "principal_id": principal_id,
        "workspace_id": "workspace-1",
        "desktop_session_id": "native-session",
        "desktop_worker_generation": 23,
    }
    NativeInteractionConnector().submit_interaction(
        SimpleNamespace(runtime=Runtime()),
        run_id="run_" + "a" * 32,
        interaction_id="wait_" + "b" * 32,
        interaction_kind=InteractionKind.INPUT,
        text="1",
        channel_id="unused",
        model_id="unused",
        session_id="native-session",
        workspace_id="workspace-1",
        actor_id="formal-person-1",
        trusted_host_scope=trusted_scope,
        external_event_id="interaction-request-1",
    )

    event = captured[0]
    assert event.actor.external_id == principal_id
    assert event.source.metadata["beichen_trusted_host_scope"] == trusted_scope
    assert event.session.session_id == "native-session"


def test_native_outbound_route_receives_the_ingress_workspace() -> None:
    information = NativeInteractionConnector().text_information(
        text="send this conversation a proactive message",
        channel_id="local_placeholder",
        model_id="local_all",
        session_id="native-session",
        workspace_id="workspace-1",
        actor_id="person-1",
    )
    event = ConnectorRuntimeBridge().to_inbound_event(information)

    class RecordingOutbound:
        def __init__(self) -> None:
            self.calls = []

        def project_routes(self, **values):
            self.calls.append(values)
            return ()

    outbound = RecordingOutbound()
    registration = OutboundMessagingCapabilityProvider(outbound).load()[0]
    registration.handler.execute(
        {},
        SimpleNamespace(
            root_event=event,
            source=event.source,
            actor=event.actor,
            session=event.session,
        ),
    )

    assert outbound.calls == [
        {
            "owner_id": "person-1",
            "principal_id": "person-1",
            "session_id": "native-session",
                "workspace_id": "workspace-1",
                "qq_targets": (),
                "qq_available": True,
                "query": None,
                "additional_routes": (),
            }
        ]


def test_native_connector_keeps_page_context_separate_from_user_text() -> None:
    connector = NativeInteractionConnector()
    information = connector.text_information(
        text="你能知道现在你在什么界面吗",
        channel_id="local_placeholder",
        model_id="local_all",
        session_id="native-session",
        page_context={
            "page_info_enabled": True,
            "page_name": "序轨协议",
            "page_path": "/sequence",
            "capability_registry": {
                "person_id": "person-1",
                "workspace_id": "workspace-1",
                "generation": 9,
                "catalog_hash": "9" * 64,
                "availability": "available",
                "content": "runtime-only capability prompt",
            },
        },
    )

    assert information.payload_parts[0].content == "你能知道现在你在什么界面吗"
    inbound = connector.bridge.to_inbound_event(information)
    normalized = LegacyInboundEventAdapter().adapt(inbound)
    assert inbound.source.metadata["page_context"] == {
        "capability_registry": {
            "person_id": "person-1",
            "workspace_id": "workspace-1",
            "generation": 9,
            "catalog_hash": "9" * 64,
            "availability": "available",
            "content": "runtime-only capability prompt",
        },
    }
    assert not any(
        item.namespace == "beichen.native" and item.type_name == "page_context"
        for item in normalized.extensions
    )
    assert "runtime-only capability prompt" not in json.dumps(
        normalized.model_dump(mode="json"),
        ensure_ascii=False,
    )
    assert information.payload_parts[1].part_type == PayloadPartType.UI_EVENT
    assert json.loads(information.payload_parts[1].content)["page"] == {
        "page_name": "序轨协议", "page_path": "/sequence",
    }
    assert "序轨协议" in json.dumps(normalized.model_dump(mode="json"), ensure_ascii=False)


def test_native_connector_keeps_only_safe_activity_context_fields() -> None:
    connector = NativeInteractionConnector()
    information = connector.text_information(
        text="hello",
        channel_id="local_placeholder",
        model_id="local_all",
        session_id="native-session",
        page_context={
            "page_info_enabled": True,
            "page_name": "Resource browser",
            "page_path": "window:resources-01",
            "activity_summary": "scope=resource; selection=resource.record:resource-12",
            "body": "private body must never reach the model",
            "raw_text": "another secret",
        },
    )

    content = information.payload_parts[0].content
    assert content == "hello"
    assert json.loads(information.payload_parts[1].content)["page"] == {
        "page_name": "Resource browser",
        "page_path": "window:resources-01",
        "activity_summary": "scope=resource; selection=resource.record:resource-12",
    }
    assert "page_context" not in information.source.metadata
    assert "private body" not in information.model_dump_json()
    assert "another secret" not in information.model_dump_json()


def test_native_connector_does_not_send_page_snapshot_without_strict_opt_in() -> None:
    for enabled in (None, False, "true", 1):
        information = NativeInteractionConnector().text_information(
            text="hello", channel_id="unused", model_id="unused", session_id="native-session",
            page_context={"page_info_enabled": enabled, "page_name": "PAGE_SECRET", "activity_summary": "WINDOW_SECRET"},
        )
        assert len(information.payload_parts) == 1
        assert "PAGE_SECRET" not in information.model_dump_json()
        assert "WINDOW_SECRET" not in information.model_dump_json()


def test_camera_connector_maps_observation_to_system_event() -> None:
    connector = LocalCameraConnector()
    information = connector.frame_observation(
        asset=AssetRef(
            asset_id="frame-001",
            media_type="image",
            uri="file://camera/frame-001.png",
            mime_type="image/png",
        )
    )
    event = connector.bridge.to_inbound_event(information)

    assert event.event_type == EventType.SYSTEM_EVENT
    assert isinstance(event.payload, SystemEventPayload)
    assert event.execution is None
    assert event.reply_target is None
    assert event.direct_user_interaction is False
    assert event.payload.event_name == "observation"
    assert event.payload.content[0].kind == "attachment"


def test_application_registers_builtin_connector_packages(tmp_path) -> None:
    app = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    app.start()
    try:
        snapshot = app.connector_packages.snapshot()
        packages = {item.connector_id: item for item in snapshot.packages}
        assert packages["native.interaction.main"].supported_platform == "native"
        assert packages["camera.local.main"].connector_type.value == "visual_sensor"
        assert PayloadPartType.TEXT in app.native_connector.manifest().supported_modalities
    finally:
        app.stop()


def test_silent_connector_event_completes_without_delegate() -> None:
    connector = LocalCameraConnector()
    event = connector.bridge.to_inbound_event(
        connector.frame_observation(
            asset=AssetRef(asset_id="frame-002", media_type="image")
        )
    )

    class RaisingDelegate:
        def process(self, context):
            raise AssertionError("silent event reached delegate")

    class Context:
        trigger_event = event
        model_visible_information = None

    processor = CommandRoutingProcessor(
        delegate=RaisingDelegate(),
        prompt_manager=object(),
        prompt_inspection=object(),
    )

    directive = processor.process(Context())

    assert directive.kind == RunDirectiveKind.COMPLETE
