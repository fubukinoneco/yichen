from __future__ import annotations

import base64
import json
import shutil
import threading
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.llm_core.artifacts import ArtifactManager
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import (
    DebugConfig,
    MediaAsset,
    MediaSettings,
    MediaSource,
    MediaSourceType,
    Operation,
)
from core.llm_core.debug import DebugEvent, DebugLogger
from core.beichen_hub.contracts import (
    AssistantMessageItem,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    ConfirmationRequestItem,
    HubResponse,
    HubResponseKind,
    HubRunState,
    HubRunStatus,
    InteractionDecision,
    InteractionKind,
    LogicalWorkThreadRef,
    LogicalWorkThreadStatus,
    InputRequestItem,
    ModelNextAction,
    ModelOutput,
    ReplyTarget,
    ResponseDelivery,
    ResponseDeliveryResult,
    ResponseDeliveryStatus,
    ResponseErrorItem,
    ResponseTextItem,
    RunDirective,
    RunDirectiveKind,
    SubmissionResult,
)
from core.beichen_hub.agent import runner as runner_module
from core.beichen_hub.errors import (
    HUB_AGENT_MODEL_FAILED,
    HUB_AGENT_PROTOCOL_INVALID,
    HUB_LLM_INVOCATION_TIMEOUT,
)
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.speech import SpeechServiceError
from core.beichen_hub.sidecar_application import (
    BEICHEN_LLM_HTTP_TIMEOUT_SECONDS,
    BEICHEN_LLM_TOTAL_TIMEOUT_SECONDS,
    BEICHEN_LLM_MAX_RECONNECTS,
    BEICHEN_LLM_MAX_RETRIES,
    BEICHEN_LLM_RETRY_INTERVAL_SECONDS,
    DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
    MAX_CONVERSATION_ATTACHMENTS,
    MAX_CONVERSATION_ATTACHMENT_BYTES,
    MAX_CONVERSATION_TOTAL_ATTACHMENT_BYTES,
    SidecarApplicationRuntime,
    XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION,
    _HostAuthorityTerminalResponder,
    _SidecarYichenHostBridge,
    _attachment_from_media_asset,
    _append_progress_block,
    _clear_retired_builtin_route_references,
    _contains_unicode_surrogate,
    _emit_tool_progress,
    _emit_response_item,
    _page_context,
    _prepare_llm_config,
    _public_conversation_response_failure,
    _public_conversation_run_failure,
    _reconcile_llm_channel_catalog,
    _select_chat_route,
    _validate_conversation_payload,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import (
    XingshiFormalTaskCapabilityProvider,
)
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from tests.beichen_hub.runtime_factories import message_event
from tests.beichen_hub.test_xingshi_formal_reflection_capability import (
    _fixture as _formal_reflection_fixture,
)


PROJECT_ROOT = Path(__file__).resolve().parents[2]


def test_llm_media_asset_is_reidentified_at_beichen_attachment_boundary(
    tmp_path: Path,
) -> None:
    output = tmp_path / "reply.wav"
    output.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")
    attachment = _attachment_from_media_asset(
        MediaAsset(
            media_type="audio",
            filename=output.name,
            sources=[
                MediaSource(
                    kind=MediaSourceType.LOCAL_PATH,
                    value=str(output),
                    mime_type="audio/wav",
                )
            ],
        )
    )

    assert attachment.attachment_id.startswith("att_")
    assert attachment.locators[0].value == str(output)


def test_runtime_exposes_its_configured_agent_budget_to_bootstrap_health() -> None:
    sidecar = object.__new__(SidecarApplicationRuntime)
    sidecar.application = SimpleNamespace(
        agent_runner=SimpleNamespace(
            config=SimpleNamespace(max_active_seconds=86_400.0)
        ),
    )

    assert sidecar.agent_max_active_seconds() == 86_400.0


class CaptureResponder:
    def __init__(self) -> None:
        self.events: list[tuple[str, dict[str, object]]] = []
        self.result: dict[str, object] | None = None
        self.failure: tuple[str, bool] | None = None

    def event(self, event: str, payload: dict[str, object]) -> bool:
        self.events.append((event, payload))
        return True

    def complete(self, payload: dict[str, object]) -> bool:
        self.result = payload
        return True

    def fail(self, code: str, *, retryable: bool = False) -> bool:
        self.failure = (code, retryable)
        return True


def test_workbench_thread_release_diagnostics_is_one_read_and_never_releases() -> None:
    thread_ref = LogicalWorkThreadRef()
    owner_run_id = "run_" + "a" * 32
    reads: list[str] = []
    task_service = SimpleNamespace(
        get_task=lambda task_id: SimpleNamespace(
            task_id=task_id,
            owner_run_id=owner_run_id,
            logical_work_thread_ref=thread_ref,
        )
    )

    def read_thread(run_id: str) -> SimpleNamespace:
        reads.append(run_id)
        return SimpleNamespace(
            ref=thread_ref,
            status=LogicalWorkThreadStatus.RELEASED,
            release_requested=True,
        )

    sidecar = object.__new__(SidecarApplicationRuntime)
    sidecar.application = SimpleNamespace(
        runtime_state=SimpleNamespace(
            agent_tasks=task_service,
            logical_work_threads=SimpleNamespace(thread_for_run=read_thread),
        )
    )
    responder = CaptureResponder()
    request = SidecarRequest(
        request_id="thread-release-read",
        operation="beichen.workbench.thread_release.diagnostics",
        trace={
            "trace_id": "0123456789abcdef0123456789abcdef",
            "span_id": "0123456789abcdef",
        },
        payload={
            "schema_version": 1,
            "local_task_id": "batk_" + "b" * 32,
            "owner_run_id": owner_run_id,
            "logical_work_thread_ref": thread_ref.model_dump(mode="json"),
        },
        max_output_bytes=4096,
    )

    sidecar._handle_workbench_thread_release_diagnostics(request, responder)

    assert reads == [owner_run_id]
    assert responder.failure is None
    assert responder.result is not None
    assert responder.result["status"] == "released"
    assert responder.result["thread_status"] == "RELEASED"
    assert set(responder.result) == {
        "schema_version",
        "status",
        "thread_status",
        "release_requested",
        "error_code",
        "observed_at_unix_ms",
        "source",
    }


def test_workbench_thread_release_diagnostics_preserves_not_found() -> None:
    sidecar = object.__new__(SidecarApplicationRuntime)
    sidecar.application = SimpleNamespace(
        runtime_state=SimpleNamespace(
            agent_tasks=SimpleNamespace(get_task=lambda _task_id: None),
            logical_work_threads=SimpleNamespace(),
        )
    )
    responder = CaptureResponder()
    request = SidecarRequest(
        request_id="thread-release-missing",
        operation="beichen.workbench.thread_release.diagnostics",
        trace={
            "trace_id": "0123456789abcdef0123456789abcdef",
            "span_id": "0123456789abcdef",
        },
        payload={
            "schema_version": 1,
            "local_task_id": "batk_" + "c" * 32,
            "owner_run_id": "run_" + "d" * 32,
            "logical_work_thread_ref": LogicalWorkThreadRef().model_dump(mode="json"),
        },
        max_output_bytes=4096,
    )

    sidecar._handle_workbench_thread_release_diagnostics(request, responder)

    assert responder.result is not None
    assert responder.result["status"] == "not_found"
    assert responder.result["error_code"] == "beichen.agent_task_not_found"


class _TrustedActivityHostGateway:
    """Minimal host contract used by conversation integration tests.

    Conversation handling must not silently bypass the production organizer
    activity host.  This fake implements the exact empty-result contracts for
    the host services that a normal placeholder-model conversation reads.
    """

    def __init__(self) -> None:
        self.calls: list[tuple[str, str, dict[str, object]]] = []

    def request(
        self,
        *,
        parent_request_id: str,
        operation: str,
        payload: dict[str, object],
        timeout_seconds: float = 30.0,
    ) -> dict[str, object]:
        del timeout_seconds
        self.calls.append((parent_request_id, operation, dict(payload)))
        if operation == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION:
            assert payload.get("schema_version") == 1
            occurred_at = payload.get("occurred_at_unix_ms")
            assert isinstance(occurred_at, int) and not isinstance(occurred_at, bool)
            return {"recorded": True, "occurred_at_unix_ms": occurred_at}
        if operation == "xingshi.business.query":
            return {
                "dataset": "formal_memory_context",
                "records": [],
                "limit": payload["limit"],
                "offset": payload["offset"],
                "next_offset": None,
                "output_bytes": 0,
                "truncated": False,
            }
        if operation == "xingshi.cognition.context":
            return {
                "fast_map_hits": [],
                "relationship_hits": [],
                "output_bytes": 0,
                "truncated": False,
            }
        if operation == "xingshi.identity.resolve":
            return {"status": "unresolved"}
        if operation == "yichen.workbench.callback_active":
            return {"callbacks": [], "revision": 1}
        if operation == "beichen.governance.proposal.view":
            assert payload == {"limit": 32}
            return {"proposals": []}
        if operation == "yichen.capability_registry.prompt":
            return {"content": ""}
        if operation == "yichen.outbound.desktop_publish":
            return {"accepted": True}
        raise AssertionError(f"unexpected test host operation: {operation}")


def _start_with_trusted_activity_host(
    runtime: SidecarApplicationRuntime,
) -> _TrustedActivityHostGateway:
    gateway = _TrustedActivityHostGateway()
    runtime.start(host_gateway=gateway)  # type: ignore[arg-type]
    return gateway


def test_terminal_publication_waits_for_handler_return_and_keeps_run_authority() -> (
    None
):
    class Gateway:
        def __init__(self) -> None:
            self.calls: list[dict[str, object]] = []

        def request(self, **values):
            self.calls.append(values)
            return {"accepted": True}

    gateway = Gateway()
    bridge = _SidecarYichenHostBridge(gateway)  # type: ignore[arg-type]
    run_id = "run_" + "1" * 32
    bridge.begin("parent-1")
    bridge.bind_run(run_id, "parent-1")
    handler_finished = False

    class PublishingResponder(CaptureResponder):
        def complete(self, payload: dict[str, object]) -> bool:
            assert handler_finished
            bridge.begin("parent-2")
            assert bridge.request(run_id, "yichen.callback.probe", {}) == {
                "accepted": True
            }
            return super().complete(payload)

    published = PublishingResponder()
    guarded = _HostAuthorityTerminalResponder(
        published,  # type: ignore[arg-type]
        bridge,
        "parent-1",
    )

    assert guarded.complete({"status": "completed"}) is True
    assert published.result is None
    with pytest.raises(
        SidecarHostGatewayError,
        match="sidecar.host_gateway_busy",
    ):
        bridge.begin("parent-2")
    handler_finished = True
    assert guarded.publish() is True
    assert guarded.publish() is False
    assert published.result == {"status": "completed"}
    assert gateway.calls == [
        {
            "parent_request_id": "parent-1",
            "operation": "yichen.callback.probe",
            "payload": {},
        }
    ]

    # The old handler's finally is idempotent and cannot release the new parent.
    bridge.end("parent-1")
    with pytest.raises(
        SidecarHostGatewayError,
        match="sidecar.host_gateway_busy",
    ):
        bridge.begin("parent-3")
    bridge.end("parent-2")
    with pytest.raises(
        SidecarHostGatewayError,
        match="sidecar.host_gateway_context_unavailable",
    ):
        bridge.request(run_id, "yichen.callback.probe", {})


def test_connector_terminal_duplicate_is_consumed_and_releases_authority() -> None:
    class Gateway:
        def __init__(self) -> None:
            self.released = 0

        def request(self, **values):
            operation = values["operation"]
            if operation.endswith("authority_issue"):
                return {
                    "authority_token": "authority-token-01",
                    "expires_in_seconds": 30,
                }
            if operation.endswith("authority_release"):
                self.released += 1
                return {"released": True}
            raise AssertionError(operation)

    gateway = Gateway()
    bridge = _SidecarYichenHostBridge(gateway)  # type: ignore[arg-type]
    bridge.install_connector_ingress("connector-parent")
    event = message_event("terminal-duplicate")
    result = SubmissionResult(
        event_id=event.event_id,
        run_id="run_" + "d" * 32,
        accepted=True,
        duplicate=True,
        current_status=HubRunStatus.CANCELLED,
    )

    def submit(_event, callback):
        callback(result)
        return result

    submission = bridge.submit_connector_event(event, submit)
    assert submission == result
    assert gateway.released == 1


def test_native_server_private_admission_binds_the_actual_event_and_run_without_metadata() -> None:
    from core.beichen_hub.connectors.framework import (
        FrameworkConnector, FrameworkNativeServerMessageV2, FrameworkSettings, _NativeServerAdmission,
    )
    from .test_framework_native_server_creator import creator_payload_v2

    message = FrameworkNativeServerMessageV2.model_validate(creator_payload_v2())
    connector = FrameworkConnector()
    event = connector.bridge.to_inbound_event(connector.information(
        message, display_name="Current", settings=FrameworkSettings()))
    event = event.model_copy(update={"direct_user_interaction": False})
    reference, calls = "6" * 32, []

    class Gateway:
        def request(self, **values):
            calls.append(values)
            operation, payload = values["operation"], values["payload"]
            if operation.endswith("authority_issue"):
                return {"authority_token": reference, "expires_in_seconds": 30, "host_scope": None}
            if operation.endswith("authority_bind"):
                return {"bound": True}
            if operation.endswith("authority_release"):
                return {"released": True}
            raise AssertionError(operation)

    bridge = _SidecarYichenHostBridge(Gateway())  # type: ignore[arg-type]
    bridge.install_connector_ingress("connector-parent")
    accepted = SubmissionResult(event_id=event.event_id, run_id="run_" + "7" * 32,
        accepted=True, scheduled=True, current_status=HubRunStatus.RUNNING)
    submitted_events = []

    def submit(trusted, bind):
        submitted_events.append(trusted)
        bind(accepted)
        return accepted

    assert bridge.submit_connector_event(event, submit,
        native_server_admission=_NativeServerAdmission(reference, message)) == accepted
    issued, bound = calls
    assert issued["payload"]["native_server_admission"] == {
        "proof_ref": reference, "message": message.model_dump(mode="json"), "event": event.model_dump(mode="json"),
    }
    assert bound["payload"] == {"authority_token": reference, "event_id": event.event_id,
        "run_id": str(accepted.run_id), "native_server_event": submitted_events[0].model_dump(mode="json")}
    assert reference not in json.dumps(submitted_events[0].model_dump(mode="json"))
    assert submitted_events[0].source.adapter == "yichen_framework"
    assert "beichen_trusted_host_scope" not in submitted_events[0].source.metadata
    with pytest.raises(SidecarHostGatewayError, match="context_invalid"):
        bridge.submit_connector_event(event, submit, native_server_admission={"proof_ref": reference})
    assert len(calls) == 2


def test_terminal_failure_and_exception_never_release_another_parent() -> None:
    bridge = _SidecarYichenHostBridge(SimpleNamespace())  # type: ignore[arg-type]
    bridge.begin("other-parent")

    class OtherParentResponder(CaptureResponder):
        def fail(self, code: str, *, retryable: bool = False) -> bool:
            with pytest.raises(
                SidecarHostGatewayError,
                match="sidecar.host_gateway_busy",
            ):
                bridge.begin("next-parent")
            return super().fail(code, retryable=retryable)

    guarded = _HostAuthorityTerminalResponder(
        OtherParentResponder(),  # type: ignore[arg-type]
        bridge,
        "unrelated-parent",
    )
    assert guarded.fail("sidecar.request_cancelled") is True
    assert guarded.publish() is True
    bridge.end("other-parent")

    bridge.begin("failing-parent")

    class RaisingResponder(CaptureResponder):
        def complete(self, payload: dict[str, object]) -> bool:
            raise RuntimeError("publication failed")

    guarded_failure = _HostAuthorityTerminalResponder(
        RaisingResponder(),  # type: ignore[arg-type]
        bridge,
        "failing-parent",
    )
    assert guarded_failure.complete({"status": "completed"}) is True
    with pytest.raises(
        SidecarHostGatewayError,
        match="sidecar.host_gateway_busy",
    ):
        bridge.begin("replacement-parent")
    with pytest.raises(RuntimeError, match="publication failed"):
        guarded_failure.publish()
    bridge.begin("replacement-parent")
    bridge.end("failing-parent")
    with pytest.raises(
        SidecarHostGatewayError,
        match="sidecar.host_gateway_busy",
    ):
        bridge.begin("third-parent")
    bridge.end("replacement-parent")


def test_handler_exception_discards_buffered_terminal_and_releases_parent(
    tmp_path: Path,
    monkeypatch,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    bridge = _SidecarYichenHostBridge(SimpleNamespace())  # type: ignore[arg-type]
    runtime.yichen_bridge = bridge
    request = conversation_request("failing-handler")
    bridge.begin(request.request_id)

    def fail_after_terminal(request_value, responder, cancelled) -> None:
        del request_value, cancelled
        assert responder.complete({"status": "completed"}) is True
        raise RuntimeError("handler cleanup failed")

    monkeypatch.setattr(runtime, "_dispatch_request", fail_after_terminal)
    captured = CaptureResponder()

    with pytest.raises(RuntimeError, match="handler cleanup failed"):
        runtime.handle(
            request,
            captured,  # type: ignore[arg-type]
            threading.Event(),
        )

    assert captured.result is None
    assert captured.failure is None
    bridge.begin("next-parent")
    bridge.end("next-parent")


def test_generic_yichen_invoke_projects_workbench_v2_task_in_status_event() -> None:
    record = SimpleNamespace(
        trace_record_id="trace-direct-workbench",
        category=SimpleNamespace(value="tool_call"),
        name="capability.execution.request",
        tool_call_id="call-direct-workbench",
        payload={
            "llm_name": "yichen_invoke_tool",
            "arguments": {
                "call": {
                    "tool_id": "yichen.workbench.task_submit",
                    "arguments": {"goal": "  完成快捷委派任务  "},
                },
            },
        },
    )
    application = SimpleNamespace(
        xingshi_graph=SimpleNamespace(
            trace_for_run=lambda run_id, limit: [record],
        )
    )
    responder = CaptureResponder()

    emitted = _emit_tool_progress(
        application,
        "run_" + "1" * 32,
        responder,
        set(),
    )

    assert emitted == [
        {
            "kind": "status",
            "phase": "tool_call",
            "status": "progress",
            "text": "正在调用工具：yichen_invoke_tool",
            "tool_name": "yichen_invoke_tool",
            "tool_call_id": "call-direct-workbench",
            "subagent_task": "完成快捷委派任务",
        }
    ]
    assert responder.events == [("status", emitted[0])]


@pytest.mark.parametrize("result_status", ["success", "warning"])
def test_workbench_task_metadata_survives_result_and_history_reopen(
    tmp_path: Path, result_status: str,
) -> None:
    from core.beichen_hub.conversation_history import ConversationHistoryStore, history_progress

    call = history_progress({
        "phase": "tool_call", "status": "progress", "text": "Submitting task",
        "tool_name": "yichen_invoke_tool", "tool_call_id": "call-task",
        "subagent_task": "Calculate 1+2 using a child agent",
    }, fallback_item_id="unused")
    result = history_progress({
        "phase": "tool_result", "status": result_status, "text": "Submission result",
        "tool_name": "yichen_invoke_tool", "tool_call_id": "call-task",
    }, fallback_item_id="unused")
    assert call is not None and result is not None
    blocks: list[dict] = []
    _append_progress_block(blocks, call)
    persisted_result = _append_progress_block(blocks, result)
    assert len(blocks) == 1
    assert persisted_result["subagent_task"] == call["subagent_task"]
    assert persisted_result["kind"] == "tool_result"
    assert persisted_result["state"] == ("completed" if result_status == "success" else "failed")
    store = ConversationHistoryStore(tmp_path)
    scope = dict(workspace_id="workspace-a", actor_id="person-a", session_id="session-a")
    store.record_message(**scope, message_id="request-a:assistant", request_id="request-a",
                         role="assistant", text="", attachments=[], progress=[persisted_result],
                         blocks=blocks, created_at_unix_ms=1000)
    message = ConversationHistoryStore(tmp_path).list_messages(**scope)["messages"][0]
    assert message["progress"] == [persisted_result]
    assert message["blocks"] == blocks


@pytest.mark.parametrize("different_field", ["item_id", "detail"])
def test_unrelated_tool_result_does_not_inherit_task_metadata(different_field: str) -> None:
    call = {"item_id": "call-a", "kind": "tool_call", "state": "running",
            "detail": "yichen_invoke_tool", "subagent_task": "Child task"}
    result = {**call, "kind": "tool_result", "state": "completed", "subagent_task": None,
              different_field: "unrelated"}
    blocks: list[dict] = []
    _append_progress_block(blocks, call)
    assert _append_progress_block(blocks, result)["subagent_task"] is None


def test_conversation_error_response_preserves_only_trusted_public_code() -> None:
    def response(code: str, *, retryable: bool) -> HubResponse:
        return HubResponse(
            run_id="run_" + "1" * 32,
            inbound_event_id="evt_" + "2" * 32,
            sequence=1,
            kind=HubResponseKind.ERROR,
            reply_target=ReplyTarget(
                adapter="native_frontend",
                instance_id="native-default",
                address={"session_id": "session-01"},
            ),
            items=[
                ResponseErrorItem(
                    code=code,
                    message="must never cross the sidecar boundary",
                    retryable=retryable,
                    details={"secret": "must-not-leak"},
                )
            ],
        )

    assert _public_conversation_response_failure(
        response(HUB_LLM_INVOCATION_TIMEOUT, retryable=True)
    ) == ("beichen.model_invocation_timed_out", True)
    assert _public_conversation_response_failure(
        response(HUB_AGENT_MODEL_FAILED, retryable=False)
    ) == ("beichen.agent_model_failed", False)
    assert _public_conversation_response_failure(
        response("private.api_key_abc123", retryable=True)
    ) == ("beichen.conversation_failed", False)


def test_conversation_terminal_run_failure_uses_trusted_mapping() -> None:
    running = HubRunState.create(
        inbound_event_id="evt_" + "3" * 32,
        run_id="run_" + "4" * 32,
    ).transition(HubRunStatus.RUNNING)

    failed = running.transition(
        HubRunStatus.FAILED,
        failure_code=HUB_AGENT_PROTOCOL_INVALID,
        failure_message="private parser detail",
    )
    assert _public_conversation_run_failure(failed) == (
        "beichen.agent_protocol_invalid",
        False,
    )

    unknown = running.transition(
        HubRunStatus.FAILED,
        failure_code="private.api_key_abc123",
        failure_message="private provider detail",
    )
    assert _public_conversation_run_failure(unknown) == (
        "beichen.conversation_failed",
        False,
    )

    timed_out = running.transition(HubRunStatus.TIMED_OUT)
    assert _public_conversation_run_failure(timed_out) == (
        "beichen.conversation_timed_out",
        True,
    )


def resource_fixture(target: Path) -> Path:
    for relative in (
        Path("core/beichen_hub/config"),
        Path("core/beichen_hub/state_store/config"),
        Path("core/beichen_hub/xingshi_graph/config"),
        Path("core/llm_core/config"),
    ):
        shutil.copytree(PROJECT_ROOT / relative, target / relative)
    channels_path = target / "core/llm_core/config/channels.json"
    channels = json.loads(channels_path.read_text(encoding="utf-8"))
    channels["channels"].append(
        {
            "channel_id": "local_test",
            "provider_id": "local",
            "adapter": "test_placeholder",
            "enabled": True,
            "base_url": "",
            "credential_ref": "",
            "max_concurrent": 1,
            "headers": {},
            "models": [
                {
                    "model_id": "local_all",
                    "provider_model": "test-placeholder",
                    "operations": ["chat"],
                    "capabilities": [
                        "streaming",
                        "reasoning",
                        "tool_calling",
                    ],
                    "default_parameters": {},
                },
                {
                    "model_id": "sensevoice_zh_int8",
                    "provider_model": "SenseVoiceSmall-int8-2024-07-17",
                    "operations": ["speech_to_text"],
                    "capabilities": ["audio_input", "offline", "zh-CN"],
                    "default_parameters": {},
                },
                {
                    "model_id": "vits_aishell3_zh_int8",
                    "provider_model": "vits-icefall-zh-aishell3-int8",
                    "operations": ["text_to_speech"],
                    "capabilities": ["audio_output", "offline", "zh-CN"],
                    "default_parameters": {"voice": "speaker-66"},
                },
            ],
            "options": {"num_threads": 1, "idle_unload_seconds": 300},
        }
    )
    channels_path.write_text(
        json.dumps(channels, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    return target


def _pin_test_primary_chat(roots: SidecarRoots) -> None:
    """Pin the Beichen primary chat role to the local test placeholder channel."""
    path = roots.data_root / "runtime_state" / "beichen_hub" / "native_frontend.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "roles": {
                    "primary_chat": {
                        "enabled": True,
                        "channel_id": "local_test",
                        "model_id": "local_all",
                    }
                },
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )


def test_production_channel_catalog_restores_local_speech_profile(
    tmp_path: Path,
) -> None:
    production = PROJECT_ROOT / "core/llm_core/config/channels.json"
    source = tmp_path / "source"
    target = tmp_path / "target"
    source.mkdir()
    target.mkdir()
    shutil.copy2(production, source / "channels.json")
    shutil.copy2(production, target / "channels.json")

    before = (target / "channels.json").read_text(encoding="utf-8")
    retired = _reconcile_llm_channel_catalog(source, target)

    assert (target / "channels.json").read_text(encoding="utf-8") == before
    assert retired == {
        "local_qwen",
        "local_speech",
        "deepseek_default",
        "glm_default",
        "openai_default",
    }
    payload = json.loads(before)
    local_stt = next(
        channel
        for channel in payload["channels"]
        if channel["channel_id"] == "local_stt"
    )
    local_tts = next(
        channel
        for channel in payload["channels"]
        if channel["channel_id"] == "local_tts"
    )
    assert local_stt["adapter"] == "local_placeholder"
    assert local_tts["adapter"] == "local_placeholder"
    assert {
        operation for model in local_stt["models"] for operation in model["operations"]
    } == {"speech_to_text"}
    assert {
        operation for model in local_tts["models"] for operation in model["operations"]
    } == {"text_to_speech"}


def test_channel_catalog_upgrade_preserves_configured_and_custom_channels(
    tmp_path: Path,
) -> None:
    production = PROJECT_ROOT / "core/llm_core/config/channels.json"
    source = tmp_path / "source"
    target = tmp_path / "target"
    source.mkdir()
    target.mkdir()
    shutil.copy2(production, source / "channels.json")
    source_payload = json.loads(production.read_text(encoding="utf-8"))
    configured_openai = next(
        dict(channel)
        for channel in source_payload["channels"]
        if channel["channel_id"] == "openai"
    )
    configured_openai.update(
        {
            "base_url": "https://gateway.example.test/v1",
            "models": [
                {
                    "model_id": "user-chat",
                    "provider_model": "user-chat",
                    "operations": ["chat"],
                    "capabilities": [],
                    "default_parameters": {},
                }
            ],
            "options": {"owner": "user"},
        }
    )
    custom = {
        "channel_id": "private_gateway",
        "provider_id": "openai",
        "adapter": "openai",
        "enabled": False,
        "base_url": "https://private.example.test/v1",
        "auth_kind": "bearer",
        "api_key": "",
        "credential_ref": "env:YICHEN_LLM_OPENAI_PRIVATE_GATEWAY_KEY",
        "max_concurrent": 2,
        "headers": {},
        "models": [],
        "options": {"keep": True},
    }
    legacy = [
        {
            "channel_id": "local_placeholder",
            "provider_id": "local",
            "adapter": "local_placeholder",
            "enabled": True,
            "api_key": "",
            "options": {"num_threads": 3, "idle_unload_seconds": 90},
        },
        {
            "channel_id": "local_speech",
            "provider_id": "local",
            "adapter": "local_speech",
        },
        {
            "channel_id": "local_qwen",
            "provider_id": "local_qwen",
            "adapter": "local_qwen",
            "enabled": False,
            "models": [],
        },
        {
            "channel_id": "deepseek_default",
            "provider_id": "deepseek",
            "adapter": "deepseek",
            "api_key": "legacy-deepseek-secret",
        },
        {
            "channel_id": "glm_default",
            "provider_id": "glm",
            "adapter": "glm",
        },
        {
            "channel_id": "openai_default",
            "provider_id": "openai",
            "adapter": "openai",
            "api_key": "legacy-openai-secret",
        },
    ]
    (target / "channels.json").write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "channels": [*legacy, configured_openai, custom],
            },
            ensure_ascii=False,
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )

    retired = _reconcile_llm_channel_catalog(source, target)
    first = (target / "channels.json").read_bytes()
    result = json.loads(first)
    channel_ids = [channel["channel_id"] for channel in result["channels"]]
    channels = {channel["channel_id"]: channel for channel in result["channels"]}

    assert retired == {
        "local_qwen",
        "local_speech",
        "deepseek_default",
        "glm_default",
        "openai_default",
    }
    assert set(channels) == {
        "local_stt",
        "local_tts",
        "ollama",
        "openai",
        "deepseek",
        "qwen",
        "glm",
        "volcengine",
        "volcengine_vision",
        "volcengine_tts",
        "volcengine_stt",
        "volcengine_embedding",
        "qwen_tts",
        "qwen_stt",
        "qwen_embedding",
        "glm_embedding",
        "glm_rerank",
        "private_gateway",
    }
    assert channel_ids == [
        "local_stt",
        "local_tts",
        "ollama",
        "openai",
        "deepseek",
        "qwen",
        "glm",
        "volcengine",
        "volcengine_vision",
        "volcengine_tts",
        "volcengine_stt",
        "volcengine_embedding",
        "qwen_tts",
        "qwen_stt",
        "qwen_embedding",
        "glm_embedding",
        "glm_rerank",
        "private_gateway",
    ]
    assert channels["openai"] == {
        **configured_openai,
        "options": {
            **configured_openai["options"],
            "api_variant": "openai_chat_completions",
        },
    }
    assert channels["private_gateway"] == {
        **custom,
        "channel_role": "chat",
        "options": {
            **custom["options"],
            "api_variant": "openai_chat_completions",
        },
    }
    assert channels["local_stt"]["enabled"] is True
    assert channels["local_tts"]["enabled"] is True
    assert channels["local_stt"]["options"] == {
        "num_threads": 3,
        "idle_unload_seconds": 90,
    }
    assert channels["local_tts"]["options"] == {
        "num_threads": 3,
        "idle_unload_seconds": 90,
    }
    assert [model["model_id"] for model in channels["local_stt"]["models"]] == [
        "sensevoice_zh_int8",
    ]
    assert [model["model_id"] for model in channels["local_tts"]["models"]] == [
        "vits_aishell3_zh_int8",
    ]
    assert b"legacy-" not in first

    assert _reconcile_llm_channel_catalog(source, target) == retired
    assert (target / "channels.json").read_bytes() == first


def test_channel_catalog_preserves_direct_api_key_and_drops_unknown_secret_fields(
    tmp_path: Path,
) -> None:
    production = PROJECT_ROOT / "core/llm_core/config/channels.json"
    source = tmp_path / "source"
    target = tmp_path / "target"
    source.mkdir()
    target.mkdir()
    shutil.copy2(production, source / "channels.json")
    target_payload = json.loads(production.read_text(encoding="utf-8"))
    configured_openai = next(
        channel
        for channel in target_payload["channels"]
        if channel["channel_id"] == "openai"
    )
    configured_openai["enabled"] = True
    configured_openai["api_key"] = "stale-plaintext-builtin-secret"
    configured_openai["models"] = [
        {
            "model_id": "openai-direct-chat",
            "provider_model": "openai-direct-chat",
            "operations": ["chat"],
            "capabilities": [],
            "default_parameters": {},
        }
    ]
    target_payload["channels"].append(
        {
            "channel_id": "legacy_private_gateway",
            "provider_id": "openai",
            "adapter": "openai",
            "enabled": True,
            "base_url": "https://gateway.example.test/v1",
            "api_key": "legacy-plaintext-secret",
            "apiKey": "legacy-camel-secret",
            "token": "legacy-extra-token",
            "max_concurrent": 1,
            "headers": {},
            "models": [
                {
                    "model_id": "legacy-chat",
                    "provider_model": "legacy-chat",
                    "operations": ["chat"],
                    "capabilities": [],
                    "default_parameters": {},
                }
            ],
            "options": {},
        }
    )
    (target / "channels.json").write_text(
        json.dumps(target_payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )

    _reconcile_llm_channel_catalog(source, target)
    first = (target / "channels.json").read_bytes()
    result = json.loads(first)
    legacy = next(
        channel
        for channel in result["channels"]
        if channel["channel_id"] == "legacy_private_gateway"
    )

    assert b"stale-plaintext-builtin-secret" in first
    assert b"legacy-plaintext-secret" in first
    assert b"legacy-camel-secret" not in first
    assert b"legacy-extra-token" not in first
    migrated_openai = next(
        channel for channel in result["channels"] if channel["channel_id"] == "openai"
    )
    assert migrated_openai["enabled"] is True
    assert migrated_openai["api_key"] == "stale-plaintext-builtin-secret"
    assert legacy["enabled"] is True
    assert legacy["auth_kind"] == "bearer"
    assert legacy["api_key"] == "legacy-plaintext-secret"
    assert "credential_ref" not in legacy
    loaded = ConfigStore(target).load_channels()
    loaded_legacy = next(
        channel
        for channel in loaded.channels
        if channel.channel_id == "legacy_private_gateway"
    )
    assert loaded_legacy.api_key == "legacy-plaintext-secret"
    assert loaded_legacy.enabled is True

    _reconcile_llm_channel_catalog(source, target)
    assert (target / "channels.json").read_bytes() == first


def test_channel_catalog_repairs_managed_speech_profile_and_keeps_custom_collision(
    tmp_path: Path,
) -> None:
    production = PROJECT_ROOT / "core/llm_core/config/channels.json"
    source = tmp_path / "source"
    target = tmp_path / "target"
    source.mkdir()
    target.mkdir()
    payload = json.loads(production.read_text(encoding="utf-8"))
    (source / "channels.json").write_text(
        json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    custom_collision = {
        "channel_id": "glm_default",
        "provider_id": "private_provider",
        "adapter": "private_adapter",
        "channel_role": "chat",
        "enabled": False,
        "base_url": "",
        "auth_kind": "none",
        "api_key": "",
        "max_concurrent": 1,
        "headers": {},
        "models": [],
        "options": {"custom": True},
    }
    placeholders = [
        channel
        for channel in payload["channels"]
        if channel["channel_id"] in {"local_stt", "local_tts"}
    ]
    assert len(placeholders) == 2
    for placeholder in placeholders:
        placeholder["enabled"] = False
        placeholder["models"] = [
            {
                "model_id": "local_all",
                "provider_model": "removed-placeholder",
                "operations": ["chat"],
                "capabilities": [],
                "default_parameters": {},
            }
        ]
        placeholder["options"] = {
            "num_threads": 4,
            "idle_unload_seconds": 120,
            "fixture": "discarded",
        }
    payload["channels"].append(custom_collision)
    (target / "channels.json").write_text(
        json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )

    retired = _reconcile_llm_channel_catalog(source, target)
    result = json.loads((target / "channels.json").read_text(encoding="utf-8"))
    channels = {channel["channel_id"]: channel for channel in result["channels"]}

    assert channels["local_stt"]["enabled"] is False
    assert channels["local_tts"]["enabled"] is False
    assert channels["local_stt"]["options"] == {
        "num_threads": 4,
        "idle_unload_seconds": 120,
    }
    assert channels["local_tts"]["options"] == {
        "num_threads": 4,
        "idle_unload_seconds": 120,
    }
    assert [model["model_id"] for model in channels["local_stt"]["models"]] == [
        "sensevoice_zh_int8",
    ]
    assert [model["model_id"] for model in channels["local_tts"]["models"]] == [
        "vits_aishell3_zh_int8",
    ]
    assert channels["glm_default"] == custom_collision
    assert "local_stt" not in retired
    assert "local_tts" not in retired
    assert "glm_default" not in retired


def test_channel_catalog_upgrade_clears_only_retired_persisted_routes(
    tmp_path: Path,
) -> None:
    resource_root = tmp_path / "resources"
    source = resource_root / "core" / "llm_core" / "config"
    target = tmp_path / "data" / "config" / "llm_core"
    shutil.copytree(PROJECT_ROOT / "core/llm_core/config", source)
    shutil.copytree(source, target)
    target_payload = json.loads((target / "channels.json").read_text(encoding="utf-8"))
    target_payload["channels"].extend(
        [
            {
                "channel_id": "local_speech",
                "provider_id": "local",
                "adapter": "local_speech",
            },
            {
                "channel_id": "deepseek_default",
                "provider_id": "deepseek",
                "adapter": "deepseek",
            },
            {
                "channel_id": "glm_default",
                "provider_id": "glm",
                "adapter": "glm",
            },
            {
                "channel_id": "openai_default",
                "provider_id": "openai",
                "adapter": "openai",
            },
        ]
    )
    (target / "channels.json").write_text(
        json.dumps(target_payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    state_root = tmp_path / "data" / "runtime_state" / "beichen_hub"
    state_root.mkdir(parents=True)
    native_payload = {
        "schema_version": "1.0",
        "channel_id": "local_speech",
        "model_id": "sensevoice_zh_int8",
        "selected": {
            "channel_id": "openai_default",
            "model_id": "gpt_default",
        },
        "roles": {
            "primary_chat": {
                "enabled": True,
                "channel_id": "deepseek_default",
                "model_id": "deepseek_flash",
            },
            "fallback_chat": {
                "enabled": True,
                "channel_id": "private_gateway",
                "model_id": "private-chat",
            },
            "embedding": {
                "enabled": True,
                "channel_id": "unknown_channel",
                "model_id": "unknown-embedding",
            },
            "tts": {
                "enabled": True,
                "channel_id": "local_speech",
                "model_id": "vits_aishell3_zh_int8",
            },
        },
        "opaque": {"keep": [1, 2, 3]},
    }
    napcat_payload = {
        "channel_id": "glm_default",
        "model_id": "glm_chat",
        "speech": {
            "stt_enabled": True,
            "stt_channel_id": "local_speech",
            "stt_model_id": "sensevoice_zh_int8",
            "tts_enabled": True,
            "tts_channel_id": "private_speech",
            "tts_model_id": "private-tts",
            "opaque": "keep",
        },
        "opaque": {"keep": True},
    }
    xingshi_payload = {
        "schema_version": "1.0",
        "workspace": {
            "drafts": [
                {
                    "node_id": "retired-node",
                    "llm_route": {
                        "channel_id": "openai_default",
                        "model_id": "gpt_default",
                    },
                    "metadata": {"keep": True},
                },
                {
                    "node_id": "custom-node",
                    "llm_route": {
                        "channel_id": "private_gateway",
                        "model_id": "private-chat",
                    },
                },
            ],
            "route_metadata": {
                "channel_id": "deepseek_default",
                "model_id": "deepseek_flash",
            },
        },
    }
    native_path = state_root / "native_frontend.json"
    napcat_path = state_root / "napcat_qq_settings.json"
    xingshi_path = state_root / "xingshi_design_workspace.json"
    native_path.write_text(json.dumps(native_payload), encoding="utf-8")
    napcat_path.write_text(json.dumps(napcat_payload), encoding="utf-8")
    xingshi_path.write_text(json.dumps(xingshi_payload), encoding="utf-8")
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_root))

    assert _prepare_llm_config(roots) == target
    native = json.loads(native_path.read_text(encoding="utf-8"))
    napcat = json.loads(napcat_path.read_text(encoding="utf-8"))
    xingshi = json.loads(xingshi_path.read_text(encoding="utf-8"))

    assert native["channel_id"] == "local_stt"
    assert native["model_id"] == "sensevoice_zh_int8"
    assert native["selected"] is None
    assert native["roles"]["primary_chat"] is None
    assert "fallback_chat" not in native["roles"]
    assert native["roles"]["embedding"] == native_payload["roles"]["embedding"]
    assert native["roles"]["tts"]["channel_id"] == "local_tts"
    assert native["roles"]["tts"]["model_id"] == "vits_aishell3_zh_int8"
    assert native["opaque"] == {"keep": [1, 2, 3]}
    assert napcat["channel_id"] is None
    assert napcat["model_id"] is None
    assert napcat["speech"]["stt_enabled"] is True
    assert napcat["speech"]["stt_channel_id"] == "local_stt"
    assert napcat["speech"]["stt_model_id"] == "sensevoice_zh_int8"
    assert napcat["speech"]["tts_channel_id"] == "private_speech"
    assert napcat["speech"]["tts_model_id"] == "private-tts"
    assert napcat["speech"]["opaque"] == "keep"
    assert napcat["opaque"] == {"keep": True}
    assert xingshi["workspace"]["drafts"][0]["llm_route"] is None
    assert xingshi["workspace"]["drafts"][0]["metadata"] == {"keep": True}
    assert xingshi["workspace"]["drafts"][1]["llm_route"] == {
        "channel_id": "private_gateway",
        "model_id": "private-chat",
    }
    assert xingshi["workspace"]["route_metadata"] == {
        "channel_id": "deepseek_default",
        "model_id": "deepseek_flash",
    }

    before_native = native_path.read_bytes()
    before_napcat = napcat_path.read_bytes()
    before_xingshi = xingshi_path.read_bytes()
    _clear_retired_builtin_route_references(
        roots.data_root,
        frozenset(
            {
                "local_speech",
                "deepseek_default",
                "glm_default",
                "openai_default",
            }
        ),
    )
    assert native_path.read_bytes() == before_native
    assert napcat_path.read_bytes() == before_napcat
    assert xingshi_path.read_bytes() == before_xingshi


def test_prepare_llm_config_migrates_non_ascii_channel_id_and_routes(
    tmp_path: Path,
) -> None:
    resource_root = tmp_path / "resources"
    source = resource_root / "core" / "llm_core" / "config"
    data_root = tmp_path / "data"
    target = data_root / "config" / "llm_core"
    shutil.copytree(PROJECT_ROOT / "core/llm_core/config", source)
    shutil.copytree(source, target)
    payload = json.loads((target / "channels.json").read_text(encoding="utf-8"))
    payload["channels"].append(
        {
            "channel_id": "火山",
            "provider_id": "openai",
            "adapter": "openai",
            "enabled": False,
            "base_url": "https://ark.example.test/v1",
            "auth_kind": "bearer",
            "credential_ref": "",
            "max_concurrent": 1,
            "headers": {},
            "models": [
                {
                    "model_id": "ark-code-latest",
                    "provider_model": "ark-code-latest",
                    "operations": ["chat"],
                    "capabilities": [],
                    "default_parameters": {},
                }
            ],
            "options": {},
        }
    )
    (target / "channels.json").write_text(
        json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    state_root = data_root / "runtime_state" / "beichen_hub"
    state_root.mkdir(parents=True)
    native_path = state_root / "native_frontend.json"
    napcat_path = state_root / "napcat_qq_settings.json"
    xingshi_path = state_root / "xingshi_design_workspace.json"
    native_path.write_text(
        json.dumps(
            {
                "channel_id": "火山",
                "model_id": "ark-code-latest",
                "selected": {
                    "channel_id": "火山",
                    "model_id": "ark-code-latest",
                },
                "roles": {
                    "primary_chat": {
                        "channel_id": "火山",
                        "model_id": "ark-code-latest",
                    }
                },
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )
    napcat_path.write_text(
        json.dumps(
            {
                "channel_id": "火山",
                "model_id": "ark-code-latest",
                "speech": {},
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )
    xingshi_path.write_text(
        json.dumps(
            {
                "nodes": [
                    {
                        "llm_route": {
                            "channel_id": "火山",
                            "model_id": "ark-code-latest",
                        }
                    }
                ]
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )
    roots = SidecarRoots.resolve(str(data_root), str(resource_root))

    interrupted_replacements: dict[str, str] = {}
    _reconcile_llm_channel_catalog(
        source,
        target,
        channel_id_replacements=interrupted_replacements,
    )
    assert interrupted_replacements["火山"].startswith("migrated-openai-")
    assert json.loads(native_path.read_text(encoding="utf-8"))["channel_id"] == "火山"
    assert (target / "channel_id_migrations.json").is_file()

    assert _prepare_llm_config(roots) == target
    channels = ConfigStore(target).load_channels().channels
    migrated = next(
        channel
        for channel in channels
        if channel.base_url == "https://ark.example.test/v1"
    )
    migrated_id = migrated.channel_id
    assert migrated_id.startswith("migrated-openai-")
    assert migrated_id.isascii()

    native = json.loads(native_path.read_text(encoding="utf-8"))
    napcat = json.loads(napcat_path.read_text(encoding="utf-8"))
    xingshi = json.loads(xingshi_path.read_text(encoding="utf-8"))
    assert native["channel_id"] == migrated_id
    assert native["selected"]["channel_id"] == migrated_id
    assert native["roles"]["primary_chat"]["channel_id"] == migrated_id
    assert napcat["channel_id"] == migrated_id
    assert xingshi["nodes"][0]["llm_route"]["channel_id"] == migrated_id

    before = {
        path: path.read_bytes()
        for path in (target / "channels.json", native_path, napcat_path, xingshi_path)
    }
    _prepare_llm_config(roots)
    assert all(path.read_bytes() == content for path, content in before.items())


def test_prepare_llm_config_clamps_persisted_provider_retry_budget(
    tmp_path: Path,
) -> None:
    resource_root = tmp_path / "resources"
    source = resource_root / "core" / "llm_core" / "config"
    data_root = tmp_path / "data"
    target = data_root / "config" / "llm_core"
    shutil.copytree(PROJECT_ROOT / "core/llm_core/config", source)
    shutil.copytree(source, target)
    runtime_path = target / "runtime.json"
    payload = json.loads(runtime_path.read_text(encoding="utf-8"))
    payload["retry"] = {
        "timeout_seconds": 600,
        "total_timeout_seconds": 600,
        "max_retries": 20,
        "retry_interval_seconds": 30,
        "max_reconnects": 10,
    }
    runtime_path.write_text(json.dumps(payload), encoding="utf-8")

    _prepare_llm_config(SidecarRoots.resolve(str(data_root), str(resource_root)))

    retry = json.loads(runtime_path.read_text(encoding="utf-8"))["retry"]
    assert retry == {
        "timeout_is_hard_ceiling": True,
        "timeout_is_fixed_budget": True,
        "timeout_seconds": BEICHEN_LLM_HTTP_TIMEOUT_SECONDS,
        "total_timeout_seconds": BEICHEN_LLM_TOTAL_TIMEOUT_SECONDS,
        "max_retries": BEICHEN_LLM_MAX_RETRIES,
        "retry_interval_seconds": BEICHEN_LLM_RETRY_INTERVAL_SECONDS,
        "max_reconnects": BEICHEN_LLM_MAX_RECONNECTS,
    }


@pytest.mark.parametrize("existing_data_config", [False, True])
def test_prepare_llm_config_writes_core_debug_log_only_under_data(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    existing_data_config: bool,
) -> None:
    resource_root = tmp_path / "resources"
    source = resource_root / "core/llm_core/config"
    data_root = tmp_path / "data"
    target = data_root / "config/llm_core"
    shutil.copytree(PROJECT_ROOT / "core/llm_core/config", source)
    original = json.loads((source / "debug.json").read_text(encoding="utf-8"))
    original["console"] = False
    (source / "debug.json").write_text(json.dumps(original), encoding="utf-8")
    if existing_data_config:
        shutil.copytree(source, target)
    program_root = tmp_path / "sealed-program"
    program_root.mkdir()
    monkeypatch.chdir(program_root)

    _prepare_llm_config(SidecarRoots.resolve(str(data_root), str(resource_root)))

    effective = json.loads((target / "debug.json").read_text(encoding="utf-8"))
    destination = (data_root / "logs/llm_core.jsonl").resolve()
    assert effective == {**original, "jsonl_path": str(destination)}
    DebugLogger(DebugConfig.model_validate(effective)).emit(DebugEvent(
        module="beichen.log_path_test", code="CONFIG-001", level="INFO",
        description="Synthetic managed sidecar log-path regression",
    ))
    assert json.loads(destination.read_text(encoding="utf-8"))["code"] == "CONFIG-001"
    assert list(program_root.iterdir()) == []
    assert json.loads((source / "debug.json").read_text(encoding="utf-8")) == original


@pytest.mark.parametrize("configured_path", [None, "absolute"])
def test_prepare_llm_config_preserves_disabled_and_absolute_core_debug_paths(
    tmp_path: Path,
    configured_path: str | None,
) -> None:
    resource_root = tmp_path / "resources"
    source = resource_root / "core/llm_core/config"
    data_root = tmp_path / "data"
    shutil.copytree(PROJECT_ROOT / "core/llm_core/config", source)
    debug = json.loads((source / "debug.json").read_text(encoding="utf-8"))
    debug["jsonl_path"] = str(tmp_path / "custom-log.jsonl") if configured_path else None
    (source / "debug.json").write_text(json.dumps(debug), encoding="utf-8")

    _prepare_llm_config(SidecarRoots.resolve(str(data_root), str(resource_root)))

    assert json.loads((data_root / "config/llm_core/debug.json").read_text(encoding="utf-8")) == debug


def test_prepare_llm_config_refuses_relative_core_debug_path_outside_data(tmp_path: Path) -> None:
    resource_root = tmp_path / "resources"
    source = resource_root / "core/llm_core/config"
    data_root = tmp_path / "data"
    shutil.copytree(PROJECT_ROOT / "core/llm_core/config", source)
    debug = json.loads((source / "debug.json").read_text(encoding="utf-8"))
    debug["jsonl_path"] = "../program/logs/llm_core.jsonl"
    (source / "debug.json").write_text(json.dumps(debug), encoding="utf-8")

    with pytest.raises(ValueError, match="beichen.llm_debug_path_outside_data"):
        _prepare_llm_config(SidecarRoots.resolve(str(data_root), str(resource_root)))
    assert not (tmp_path / "program").exists()


def test_prepare_llm_config_isolates_invalid_custom_channel(
    tmp_path: Path,
) -> None:
    resource_root = tmp_path / "resources"
    source = resource_root / "core" / "llm_core" / "config"
    data_root = tmp_path / "data"
    target = data_root / "config" / "llm_core"
    shutil.copytree(PROJECT_ROOT / "core/llm_core/config", source)
    shutil.copytree(source, target)
    payload = json.loads((target / "channels.json").read_text(encoding="utf-8"))
    payload["channels"].append(
        {
            "channel_id": "broken_custom",
            "provider_id": "custom",
            "adapter": "Invalid Adapter",
            "enabled": True,
            "base_url": "https://user:password@invalid.example.test/v1?token=secret",
            "api_key": "must-not-survive",
            "apiKey": "camel-secret-must-not-survive",
            "headers": {"Authorization": "Bearer header-secret"},
            "options": {"access_token": "nested-secret"},
            "models": [],
        }
    )
    (target / "channels.json").write_text(
        json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    state_root = data_root / "runtime_state" / "beichen_hub"
    state_root.mkdir(parents=True)
    native_path = state_root / "native_frontend.json"
    native_path.write_text(
        json.dumps({"channel_id": "broken_custom", "model_id": "broken-model"}),
        encoding="utf-8",
    )
    roots = SidecarRoots.resolve(str(data_root), str(resource_root))

    interrupted_removed: set[str] = set()
    _reconcile_llm_channel_catalog(
        source,
        target,
        removed_channel_ids=interrupted_removed,
    )
    assert interrupted_removed == {"broken_custom"}
    assert json.loads(native_path.read_text(encoding="utf-8"))["channel_id"] == (
        "broken_custom"
    )
    repaired_payload = json.loads(
        (target / "channels.json").read_text(encoding="utf-8")
    )
    rejected_text = json.dumps(
        repaired_payload["rejected_channels"],
        ensure_ascii=False,
    )
    assert "channel_config_invalid" in rejected_text
    for secret in (
        "must-not-survive",
        "camel-secret-must-not-survive",
        "password",
        "header-secret",
        "nested-secret",
    ):
        assert secret not in rejected_text
    repair_journal = json.loads(
        (target / "channel_id_migrations.json").read_text(encoding="utf-8")
    )
    assert repair_journal["removed_channel_ids"] == ["broken_custom"]

    _prepare_llm_config(roots)

    channels = ConfigStore(target).load_channels().channels
    assert all(channel.channel_id != "broken_custom" for channel in channels)
    native = json.loads(native_path.read_text(encoding="utf-8"))
    assert native["channel_id"] is None
    assert native["model_id"] is None

    second_payload = json.loads((target / "channels.json").read_text(encoding="utf-8"))
    second_payload["channels"].append(
        {
            "channel_id": "second_broken",
            "provider_id": "custom",
            "adapter": "Still Invalid",
        }
    )
    second_payload["channels"].append(
        {
            "channel_id": {"api_key": "object-id-secret"},
            "provider_id": {"token": "object-provider-secret"},
            "adapter": ["object-adapter-secret"],
            "base_url": "https://invalid.example.test/path-secret?token=query-secret",
            "models": [
                {
                    "model_id": {"secret": "object-model-secret"},
                    "operations": [{"secret": "object-operation-secret"}],
                }
            ],
        }
    )
    (target / "channels.json").write_text(
        json.dumps(second_payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )
    _prepare_llm_config(roots)
    final_payload = json.loads((target / "channels.json").read_text(encoding="utf-8"))
    assert {
        item["channel"]["channel_id"] for item in final_payload["rejected_channels"]
    } == {"broken_custom", "second_broken", None}
    final_rejected_text = json.dumps(
        final_payload["rejected_channels"],
        ensure_ascii=False,
    )
    for secret in (
        "object-id-secret",
        "object-provider-secret",
        "object-adapter-secret",
        "path-secret",
        "query-secret",
        "object-model-secret",
        "object-operation-secret",
    ):
        assert secret not in final_rejected_text

    store = ConfigStore(target)
    openai = next(
        channel
        for channel in store.load_channels().channels
        if channel.channel_id == "openai"
    )
    store.update_channel("openai", openai)
    after_normal_save = json.loads(
        (target / "channels.json").read_text(encoding="utf-8")
    )
    assert {
        item["channel"]["channel_id"] for item in after_normal_save["rejected_channels"]
    } == {"broken_custom", "second_broken", None}


def test_prepare_llm_config_ignores_untrusted_route_migration_journal(
    tmp_path: Path,
) -> None:
    resource_root = tmp_path / "resources"
    source = resource_root / "core" / "llm_core" / "config"
    data_root = tmp_path / "data"
    target = data_root / "config" / "llm_core"
    shutil.copytree(PROJECT_ROOT / "core/llm_core/config", source)
    shutil.copytree(source, target)
    (target / "channel_id_migrations.json").write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "replacements": {
                    "openai": "deepseek",
                    "火山": "deepseek",
                },
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )
    state_root = data_root / "runtime_state" / "beichen_hub"
    state_root.mkdir(parents=True)
    native_path = state_root / "native_frontend.json"
    native_path.write_text(
        json.dumps({"channel_id": "openai", "model_id": "gpt"}),
        encoding="utf-8",
    )

    _prepare_llm_config(SidecarRoots.resolve(str(data_root), str(resource_root)))

    native = json.loads(native_path.read_text(encoding="utf-8"))
    assert native == {"channel_id": "openai", "model_id": "gpt"}


def test_prepare_llm_config_isolates_surrogate_channel_id(
    tmp_path: Path,
) -> None:
    resource_root = tmp_path / "resources"
    source = resource_root / "core" / "llm_core" / "config"
    data_root = tmp_path / "data"
    target = data_root / "config" / "llm_core"
    shutil.copytree(PROJECT_ROOT / "core/llm_core/config", source)
    shutil.copytree(source, target)
    surrogate_id = chr(0xD800)
    payload = json.loads((target / "channels.json").read_text(encoding="utf-8"))
    payload["channels"].append(
        {
            "channel_id": surrogate_id,
            "provider_id": "custom",
            "adapter": "custom",
            "enabled": False,
            "models": [],
        }
    )
    (target / "channels.json").write_text(
        json.dumps(payload, ensure_ascii=True, indent=2) + "\n",
        encoding="utf-8",
    )
    state_root = data_root / "runtime_state" / "beichen_hub"
    state_root.mkdir(parents=True)
    native_path = state_root / "native_frontend.json"
    native_path.write_text(
        json.dumps(
            {"channel_id": surrogate_id, "model_id": "broken"},
            ensure_ascii=True,
        ),
        encoding="utf-8",
    )
    roots = SidecarRoots.resolve(str(data_root), str(resource_root))

    _prepare_llm_config(roots)

    ConfigStore(target).load_channels()
    native = json.loads(native_path.read_text(encoding="utf-8"))
    assert native == {"channel_id": None, "model_id": None}
    repaired = json.loads((target / "channels.json").read_text(encoding="utf-8"))
    rejected = next(
        item
        for item in repaired["rejected_channels"]
        if item["reason"] == "channel_id_invalid_unicode"
    )
    assert rejected["channel"]["channel_id"] is None
    journal_text = (target / "channel_id_migrations.json").read_text(encoding="utf-8")
    assert "\\ud800" in journal_text
    _prepare_llm_config(roots)


def test_prepare_llm_config_isolates_nested_surrogate_and_repairs_route(
    tmp_path: Path,
) -> None:
    resource_root = tmp_path / "resources"
    source = resource_root / "core" / "llm_core" / "config"
    data_root = tmp_path / "data"
    target = data_root / "config" / "llm_core"
    shutil.copytree(PROJECT_ROOT / "core/llm_core/config", source)
    shutil.copytree(source, target)
    surrogate = chr(0xD800)
    payload = json.loads((target / "channels.json").read_text(encoding="utf-8"))
    payload["channels"].append(
        {
            "channel_id": "nested_surrogate",
            "provider_id": "openai",
            "adapter": "openai",
            "enabled": False,
            "base_url": f"https://invalid.example.test/path-{surrogate}",
            "auth_kind": "bearer",
            "credential_ref": "",
            "headers": {},
            "models": [
                {
                    "model_id": "broken-model",
                    "provider_model": f"provider-{surrogate}",
                    "operations": ["chat"],
                    "capabilities": [],
                    "default_parameters": {},
                }
            ],
            "options": {"opaque": surrogate},
        }
    )
    (target / "channels.json").write_text(
        json.dumps(payload, ensure_ascii=True, indent=2) + "\n",
        encoding="utf-8",
    )
    state_root = data_root / "runtime_state" / "beichen_hub"
    state_root.mkdir(parents=True)
    native_path = state_root / "native_frontend.json"
    native_path.write_text(
        json.dumps(
            {
                "channel_id": "nested_surrogate",
                "model_id": "broken-model",
                "opaque": surrogate,
            },
            ensure_ascii=True,
        ),
        encoding="utf-8",
    )
    roots = SidecarRoots.resolve(str(data_root), str(resource_root))

    _prepare_llm_config(roots)

    ConfigStore(target).load_channels()
    native = json.loads(native_path.read_text(encoding="utf-8"))
    assert native == {"channel_id": None, "model_id": None, "opaque": surrogate}
    repaired = json.loads((target / "channels.json").read_text(encoding="utf-8"))
    rejected = next(
        item
        for item in repaired["rejected_channels"]
        if item["channel"]["channel_id"] == "nested_surrogate"
    )
    assert rejected["reason"] == "channel_config_invalid"
    assert rejected["channel"]["base_url"] == "https://invalid.example.test"
    assert not _contains_unicode_surrogate(rejected)
    assert rejected["channel"]["models"][0]["provider_model"] is None

    _prepare_llm_config(roots)
    ConfigStore(target).load_channels()


def conversation_request(request_id: str = "conversation-01") -> SidecarRequest:
    return SidecarRequest(
        request_id=request_id,
        operation="conversation.send",
        trace={
            "trace_id": "0123456789abcdef0123456789abcdef",
            "span_id": "0123456789abcdef",
        },
        payload={
            "text": "hello",
            "session_id": "session-01",
            "actor_id": "person-01",
            "actor_name": "Test Person",
            "workspace_id": "workspace-01",
            "activity_context": {
                "projection": {
                    "surface": {
                        "surface_id": "desktop:personal",
                        "title": "Personal desktop",
                    }
                },
                "authorized_objects": [],
            },
        },
        max_output_bytes=4096,
    )


@pytest.mark.parametrize(
    ("field", "value", "expected_code"),
    [
        ("text", "\ud800", "beichen.message_invalid"),
        ("actor_name", "broken-\ud800", "beichen.conversation_identity_invalid"),
    ],
)
def test_conversation_payload_rejects_non_utf8_text_without_escaping_boundary(
    field: str,
    value: str,
    expected_code: str,
) -> None:
    sidecar = object.__new__(SidecarApplicationRuntime)
    sidecar.application = SimpleNamespace()
    sidecar.adapter = SimpleNamespace()
    sidecar.yichen_bridge = None
    sidecar.conversation_history = None
    sidecar.roots = SimpleNamespace(data_root=PROJECT_ROOT)
    request = conversation_request(f"invalid-unicode-{field}")
    request.payload[field] = value
    responder = CaptureResponder()

    sidecar._handle_conversation(request, responder, threading.Event())

    assert responder.failure == (expected_code, False)


def test_conversation_fails_closed_without_organizer_activity_host(
    tmp_path: Path,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    runtime.start()
    try:
        responder = CaptureResponder()
        runtime.handle(
            conversation_request("conversation-no-activity-host"),
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )
        assert responder.failure == (
            "xingshi.organizer.activity_host_unavailable",
            False,
        )
    finally:
        runtime.stop()


def _runtime_for_formal_stop(application, store) -> SidecarApplicationRuntime:
    runtime = object.__new__(SidecarApplicationRuntime)
    runtime.application = application
    runtime.frontend = None
    runtime._frontend_started = False
    runtime._llm_invocations = {}
    runtime._llm_invocations_lock = threading.Lock()
    runtime._conversations = {}
    runtime._conversations_lock = threading.Lock()
    runtime.xingshi_formal_artifacts = store
    return runtime


def _formal_reflection_handler(runtime: SidecarApplicationRuntime):
    provider = XingshiFormalTaskCapabilityProvider(
        lambda: runtime.xingshi_formal_artifacts
    )
    return next(
        item.handler
        for item in provider.load()
        if item.definition.llm_name == "xingshi_formal_reflection"
    )


def test_formal_store_remains_available_until_application_stop_returns(
    tmp_path: Path,
) -> None:
    store, context, _ = _formal_reflection_fixture(tmp_path)
    runtime = _runtime_for_formal_stop(None, store)
    reflection = _formal_reflection_handler(runtime)
    observed: dict[str, object] = {}

    def stop_application() -> None:
        assert runtime.xingshi_formal_artifacts is store
        observed["overview"] = reflection.execute({"action": "overview"}, context)

    runtime.application = SimpleNamespace(stop=stop_application)
    runtime.stop()

    overview = observed["overview"]
    assert isinstance(overview, dict)
    assert overview["eligibility"] == "due"
    assert runtime.xingshi_formal_artifacts is None


def test_formal_store_clears_after_application_stop_error_and_preserves_error(
    tmp_path: Path,
) -> None:
    store, context, _ = _formal_reflection_fixture(tmp_path)
    runtime = _runtime_for_formal_stop(None, store)
    reflection = _formal_reflection_handler(runtime)
    stop_error = RuntimeError("application stop failed")

    def stop_application() -> None:
        assert runtime.xingshi_formal_artifacts is store
        overview = reflection.execute({"action": "overview"}, context)
        assert overview["eligibility"] == "due"
        raise stop_error

    runtime.application = SimpleNamespace(stop=stop_application)
    with pytest.raises(RuntimeError) as captured:
        runtime.stop()

    assert captured.value is stop_error
    assert runtime.xingshi_formal_artifacts is None


@pytest.mark.parametrize(
    "activity_error_code",
    [
        "xingshi.organizer.activity_record_failed",
        "xingshi.formal_business_query_failed",
        "sidecar.host_request_timed_out",
    ],
)
def test_ordinary_activity_failure_never_arms_cognition_recovery_cache(
    tmp_path: Path,
    activity_error_code: str,
) -> None:
    class FailingActivityHost(_TrustedActivityHostGateway):
        def request(self, **values):
            if values["operation"] == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION:
                self.calls.append(
                    (
                        values["parent_request_id"],
                        values["operation"],
                        dict(values["payload"]),
                    )
                )
                raise SidecarHostGatewayError(activity_error_code)
            return super().request(**values)

    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    runtime = SidecarApplicationRuntime(roots)
    gateway = FailingActivityHost()
    runtime.start(host_gateway=gateway)  # type: ignore[arg-type]
    try:
        responder = CaptureResponder()
        runtime.handle(
            conversation_request(f"ordinary-failure-{activity_error_code}"),
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert responder.failure == (
            "xingshi.organizer.activity_record_failed",
            True,
        )
        assert runtime.cognition_recovery_cache is not None
        assert runtime.cognition_recovery_cache.status()["state"] == "inactive"
    finally:
        runtime.stop()


def test_confirmed_formal_quarantine_arms_cache_and_next_turn_skips_activity(
    tmp_path: Path,
) -> None:
    class QuarantinedActivityHost(_TrustedActivityHostGateway):
        def __init__(self) -> None:
            super().__init__()
            self.activity_attempts = 0

        def request(self, **values):
            if values["operation"] == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION:
                self.activity_attempts += 1
                self.calls.append(
                    (
                        values["parent_request_id"],
                        values["operation"],
                        dict(values["payload"]),
                    )
                )
                raise SidecarHostGatewayError("xingshi.formal_quarantined")
            return super().request(**values)

    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    runtime = SidecarApplicationRuntime(roots)
    gateway = QuarantinedActivityHost()
    runtime.start(host_gateway=gateway)  # type: ignore[arg-type]
    try:
        first = CaptureResponder()
        runtime.handle(
            conversation_request("formal-quarantine-first"),
            first,  # type: ignore[arg-type]
            threading.Event(),
        )
        second_request = conversation_request("formal-quarantine-second")
        second_request.payload["text"] = "continue recovery work"
        second = CaptureResponder()
        runtime.handle(
            second_request,
            second,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert first.failure is None
        assert first.result is not None and first.result["status"] == "completed"
        assert second.failure is None
        assert second.result is not None and second.result["status"] == "completed"
        assert gateway.activity_attempts == 1
        assert runtime.cognition_recovery_cache is not None
        status = runtime.cognition_recovery_cache.status()
        assert status["state"] == "active"
        assert status["trigger"] == "formal_quarantined"
        assert status["pending_entry_count"] == 4
        page = runtime.cognition_recovery_cache.begin_drain(
            activation_id=str(status["activation_id"]),
            after_sequence=0,
            limit=10,
        )
        first_entry = page["entries"][0]
        context = runtime.cognition_recovery_cache.session_context_for_query(
            source_instance_id=str(first_entry["source_instance_id"]),
            activity_scope=str(first_entry["activity_scope"]),
            actor_external_id=str(first_entry["actor_external_id"]),
        )
        assert "hello" in context
        assert "local placeholder response" in context
        assert "continue recovery work" in context
    finally:
        runtime.stop()


def test_formal_quarantine_with_unavailable_identity_still_completes_and_caches_turn(
    tmp_path: Path,
) -> None:
    """A stale formal reader must not block the quarantine cache fallback."""

    class QuarantinedIdentityUnavailableHost(_TrustedActivityHostGateway):
        def __init__(self) -> None:
            super().__init__()
            self.activity_attempts = 0
            self.identity_attempts = 0

        def request(self, **values):
            operation = values["operation"]
            if operation == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION:
                self.activity_attempts += 1
                self.calls.append(
                    (
                        values["parent_request_id"],
                        operation,
                        dict(values["payload"]),
                    )
                )
                raise SidecarHostGatewayError("xingshi.formal_quarantined")
            if operation == "xingshi.identity.resolve":
                self.identity_attempts += 1
                self.calls.append(
                    (
                        values["parent_request_id"],
                        operation,
                        dict(values["payload"]),
                    )
                )
                return {"status": "unavailable"}
            return super().request(**values)

    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    runtime = SidecarApplicationRuntime(roots)
    gateway = QuarantinedIdentityUnavailableHost()
    runtime.start(host_gateway=gateway)  # type: ignore[arg-type]
    try:
        responder = CaptureResponder()
        runtime.handle(
            conversation_request("formal-quarantine-identity-unavailable"),
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert responder.failure is None
        assert responder.result is not None
        assert responder.result["status"] == "completed"
        assert gateway.activity_attempts == 1
        assert gateway.identity_attempts == 1
        assert runtime.cognition_recovery_cache is not None
        status = runtime.cognition_recovery_cache.status()
        assert status["state"] == "active"
        assert status["trigger"] == "formal_quarantined"
        assert status["pending_entry_count"] == 2

        page = runtime.cognition_recovery_cache.begin_drain(
            activation_id=str(status["activation_id"]),
            after_sequence=0,
            limit=10,
        )
        assert [entry["role"] for entry in page["entries"]] == [
            "user",
            "assistant",
        ]
        assert page["entries"][0]["text"] == "hello"
        assert page["entries"][1]["text"] == "local placeholder response"
    finally:
        runtime.stop()


def test_formal_quarantine_cache_survives_sidecar_restart_with_same_scope(
    tmp_path: Path,
) -> None:
    class QuarantinedActivityHost(_TrustedActivityHostGateway):
        def __init__(self) -> None:
            super().__init__()
            self.activity_attempts = 0

        def request(self, **values):
            if values["operation"] == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION:
                self.activity_attempts += 1
                if self.activity_attempts == 1:
                    raise SidecarHostGatewayError("xingshi.formal_quarantined")
            return super().request(**values)

    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)

    first_runtime = SidecarApplicationRuntime(roots)
    first_gateway = QuarantinedActivityHost()
    first_runtime.start(host_gateway=first_gateway)  # type: ignore[arg-type]
    try:
        first_request = conversation_request("formal-quarantine-restart-first")
        first_request.payload["text"] = "before sidecar restart"
        first = CaptureResponder()
        first_runtime.handle(
            first_request,
            first,  # type: ignore[arg-type]
            threading.Event(),
        )
        assert first.failure is None
        assert first.result is not None
        assert first.result["status"] == "completed"
        assert first_gateway.activity_attempts == 1
        assert first_runtime.cognition_recovery_cache is not None
        first_status = first_runtime.cognition_recovery_cache.status()
        assert first_status["state"] == "active"
        activation_id = str(first_status["activation_id"])
    finally:
        first_runtime.stop()

    second_runtime = SidecarApplicationRuntime(roots)
    second_gateway = QuarantinedActivityHost()
    second_runtime.start(host_gateway=second_gateway)  # type: ignore[arg-type]
    try:
        second_request = conversation_request("formal-quarantine-restart-second")
        second_request.payload["text"] = "after sidecar restart"
        second = CaptureResponder()
        second_runtime.handle(
            second_request,
            second,  # type: ignore[arg-type]
            threading.Event(),
        )
        assert second.failure is None
        assert second.result is not None
        assert second.result["status"] == "completed"
        assert second_gateway.activity_attempts == 0
        assert second_runtime.cognition_recovery_cache is not None
        status = second_runtime.cognition_recovery_cache.status()
        assert status["state"] == "active"
        assert status["activation_id"] == activation_id
        assert status["pending_entry_count"] == 4

        page = second_runtime.cognition_recovery_cache.begin_drain(
            activation_id=activation_id,
            after_sequence=0,
            limit=10,
        )
        entries = page["entries"]
        assert len(entries) == 4
        scopes = {
            (
                item["source_instance_id"],
                item["activity_scope"],
                item["actor_external_id"],
            )
            for item in entries
        }
        assert len(scopes) == 1
        source_instance_id, activity_scope, actor_external_id = next(iter(scopes))
        context = second_runtime.cognition_recovery_cache.session_context_for_query(
            source_instance_id=str(source_instance_id),
            activity_scope=str(activity_scope),
            actor_external_id=str(actor_external_id),
        )
        assert "before sidecar restart" in context
        assert "after sidecar restart" in context
        assert context.count("local placeholder response") == 2
    finally:
        second_runtime.stop()


def test_conversation_uses_sidecar_request_id_as_durable_ingress_dedup_key(
    tmp_path: Path,
    monkeypatch,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    try:
        assert runtime.adapter is not None
        captured: dict[str, object] = {}
        submit_message = runtime.adapter.submit_message

        def capture_external_event_id(**kwargs):
            captured["external_event_id"] = kwargs.get("external_event_id")
            return submit_message(**kwargs)

        monkeypatch.setattr(
            runtime.adapter, "submit_message", capture_external_event_id
        )
        responder = CaptureResponder()
        runtime.handle(
            conversation_request("conversation-durable-01"),
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert responder.failure is None
        assert captured == {"external_event_id": "conversation-durable-01"}
    finally:
        runtime.stop()


def test_conversation_replays_already_acked_terminal_without_reexecution(
    tmp_path: Path,
    monkeypatch,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    submitted: list[dict[str, object]] = []
    request = conversation_request("conversation-acked-replay")
    runtime = SidecarApplicationRuntime(roots)
    first_gateway = _start_with_trusted_activity_host(runtime)
    try:
        assert runtime.adapter is not None
        submit_message = runtime.adapter.submit_message

        def capture_submission(**kwargs):
            result = submit_message(**kwargs)
            submitted.append(dict(result))
            return result

        monkeypatch.setattr(runtime.adapter, "submit_message", capture_submission)
        first = CaptureResponder()
        runtime.handle(request, first, threading.Event())  # type: ignore[arg-type]
        assert first.failure is None
        assert first.result is not None
        first_result = first.result
        assert (
            sum(
                operation == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION
                for _parent, operation, _payload in first_gateway.calls
            )
            == 1
        )
    finally:
        runtime.stop()

    replay_runtime = SidecarApplicationRuntime(roots)
    replay_gateway = _start_with_trusted_activity_host(replay_runtime)
    try:
        assert replay_runtime.adapter is not None
        replay_submit_message = replay_runtime.adapter.submit_message

        def capture_replay_submission(**kwargs):
            result = replay_submit_message(**kwargs)
            submitted.append(dict(result))
            return result

        monkeypatch.setattr(
            replay_runtime.adapter, "submit_message", capture_replay_submission
        )
        started = time.monotonic()
        replay = CaptureResponder()
        replay_runtime.handle(  # type: ignore[arg-type]
            request, replay, threading.Event()
        )
        elapsed = time.monotonic() - started

        assert replay.failure is None
        assert replay.result == first_result
        assert elapsed < 2
        assert len(submitted) == 2
        assert submitted[0]["run_id"] == submitted[1]["run_id"]
        assert submitted[1]["duplicate"] is True
        assert all(
            operation != XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION
            for _parent, operation, _payload in replay_gateway.calls
        )
    finally:
        replay_runtime.stop()


def attachment_payload(
    path: Path,
    *,
    index: int,
    media_kind: str = "file",
) -> dict[str, object]:
    return {
        "attachment_id": f"att_{index:032x}",
        "transfer_id": f"transfer-{index}",
        "display_name": path.name,
        "media_kind": media_kind,
        "mime_type": "application/octet-stream",
        "size_bytes": path.stat().st_size,
        "temporary": True,
        "local_path": str(path),
    }


def sparse_file(path: Path, size: int) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("wb") as handle:
        if size:
            handle.seek(size - 1)
            handle.write(b"\0")
    return path


def route_application(
    *models: tuple[str, str, set[str]],
    max_inline_bytes: int = 5 * 1024 * 1024,
) -> SimpleNamespace:
    channels = [
        SimpleNamespace(
            channel_id=channel_id,
            provider_id=("local" if adapter == "local_placeholder" else adapter),
            adapter=adapter,
            enabled=True,
            api_key="",
            credential_ref=(
                ""
                if adapter == "local_placeholder"
                else f"env:YICHEN_LLM_{adapter.upper()}_TEST_KEY"
            ),
            models=[
                SimpleNamespace(
                    model_id=f"{channel_id}-model",
                    operations={Operation.CHAT},
                    capabilities=capabilities,
                )
            ],
        )
        for channel_id, adapter, capabilities in models
    ]
    application = SimpleNamespace(
        llm_core_runtime=SimpleNamespace(
            channels_config=SimpleNamespace(channels=channels),
            runtime_config=SimpleNamespace(
                media=SimpleNamespace(max_inline_bytes=max_inline_bytes)
            ),
        )
    )
    application.available_model_routes = lambda: [
        {
            "channel_id": channel.channel_id,
            "model_id": model.model_id,
            "selectable": True,
            "operations": [operation.value for operation in model.operations],
        }
        for channel in channels
        for model in channel.models
    ]
    return application


def route_attachment(media_kind: str, *, size_bytes: int = 1) -> AttachmentReference:
    return AttachmentReference(
        attachment_id=f"att_{len(media_kind):032x}",
        media_type=AttachmentMediaType(media_kind),
        filename=f"input.{media_kind}",
        size_bytes=size_bytes,
        locators=[
            AttachmentLocator(
                kind=AttachmentLocatorKind.LOCAL_PATH,
                value=f"C:/temporary/input.{media_kind}",
                temporary=True,
            )
        ],
    )


def test_conversation_payload_accepts_attachment_only_inside_data_root(
    tmp_path: Path,
) -> None:
    data_root = tmp_path / "data"
    upload = data_root / "uploads" / "image.png"
    upload.parent.mkdir(parents=True)
    upload.write_bytes(b"png-bytes")
    payload = {
        "text": "",
        "session_id": "session-01",
        "actor_id": "person-01",
        "actor_name": "Test Person",
        "workspace_id": "workspace-01",
        "activity_context": {},
        "attachments": [
            {
                "attachment_id": "att_11111111111111111111111111111111",
                "transfer_id": "transfer-01",
                "display_name": "image.png",
                "media_kind": "image",
                "mime_type": "image/png",
                "size_bytes": upload.stat().st_size,
                "temporary": True,
                "local_path": str(upload),
            }
        ],
    }

    validated = _validate_conversation_payload(payload, allowed_root=data_root)

    assert validated["text"] == ""
    assert len(validated["attachments"]) == 1
    attachment = validated["attachments"][0]
    assert attachment.filename == "image.png"
    assert attachment.locators[0].value == str(upload.resolve())


def test_conversation_payload_accepts_only_matching_desktop_host_scope() -> None:
    base = {
        "text": "inspect current page",
        "session_id": "session-01",
        "actor_id": "person-01",
        "actor_name": "Tester",
        "workspace_id": "workspace-01",
        "activity_context": {},
    }
    scope = {
        "owner_id": "person-01",
        "principal_id": "a" * 64,
        "workspace_id": "workspace-01",
        "desktop_session_id": "session-01",
        "desktop_worker_generation": 17,
    }

    validated = _validate_conversation_payload(
        {**base, "beichen_trusted_host_scope": scope}
    )
    assert validated["trusted_host_scope"] == scope
    with pytest.raises(ValueError, match="beichen.conversation_host_scope_invalid"):
        _validate_conversation_payload(
            {
                **base,
                "beichen_trusted_host_scope": {
                    **scope,
                    "desktop_worker_generation": 18,
                    "owner_id": "forged-owner",
                },
            }
        )


def test_conversation_payload_limits_history_scope_to_the_desktop_slot() -> None:
    base = {
        "text": "inspect current page",
        "session_id": "desktop-conversation",
        "actor_id": "person-01",
        "actor_name": "Tester",
        "workspace_id": "workspace-01",
        "activity_context": {},
    }
    scope = {
        "owner_id": "person-01",
        "principal_id": "a" * 64,
        "workspace_id": "workspace-01",
        "desktop_session_id": "desktop-conversation",
        "desktop_worker_generation": 17,
    }
    validated = _validate_conversation_payload(
        {
            **base,
            "beichen_trusted_host_scope": scope,
            "history_workspace_id": DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
        }
    )
    assert (
        validated["history_workspace_id"] == DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
    )

    other_workspace = _validate_conversation_payload(
        {
            **base,
            "workspace_id": "workspace-02",
            "beichen_trusted_host_scope": {
                **scope,
                "workspace_id": "workspace-02",
            },
            "history_workspace_id": DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
        }
    )
    assert (
        other_workspace["history_workspace_id"]
        == DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
    )

    with pytest.raises(ValueError, match="beichen.conversation_history_scope_invalid"):
        _validate_conversation_payload(
            {
                **base,
                "history_workspace_id": DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
            }
        )
    with pytest.raises(ValueError, match="beichen.conversation_history_scope_invalid"):
        _validate_conversation_payload(
            {
                **base,
                "beichen_trusted_host_scope": scope,
                "history_workspace_id": "workspace-02",
            }
        )


def test_conversation_payload_accepts_rust_serialized_typed_interaction() -> None:
    base = {
        "text": "requested value",
        "session_id": "session-01",
        "actor_id": "person-01",
        "actor_name": "Tester",
        "workspace_id": "workspace-01",
        "activity_context": {},
        "interaction_response": {
            "run_id": "run-01",
            "interaction_id": "wait-01",
            "kind": "input",
        },
    }

    validated = _validate_conversation_payload(base)

    assert validated["interaction_response"] == {
        "run_id": "run-01",
        "interaction_id": "wait-01",
        "kind": InteractionKind.INPUT,
        "decision": None,
    }
    with pytest.raises(ValueError, match="beichen.interaction_response_invalid"):
        _validate_conversation_payload(
            {
                **base,
                "interaction_response": {
                    **base["interaction_response"],
                    "decision": "accepted",
                },
            }
        )
    cancelled = _validate_conversation_payload(
        {
            **base,
            "text": "",
            "interaction_response": {
                **base["interaction_response"],
                "decision": "cancelled",
            },
        }
    )
    assert (
        cancelled["interaction_response"]["decision"] == InteractionDecision.CANCELLED
    )


def test_interaction_response_item_preserves_resume_fields() -> None:
    responder = CaptureResponder()

    emitted = _emit_response_item(
        responder,  # type: ignore[arg-type]
        {
            "kind": "confirmation_request",
            "interaction_id": "wait-01",
            "prompt": "Allow write?",
            "subject": "write_file",
            "expires_at": "2030-01-01T00:00:00Z",
            "metadata": {"tool_call_id": "call-01"},
        },
        run_id="run-01",
    )

    assert emitted == {
        "kind": "confirmation_request",
        "run_id": "run-01",
        "interaction_id": "wait-01",
        "prompt": "Allow write?",
        "subject": "write_file",
        "expected_format": None,
        "expires_at_unix_ms": 1_893_456_000_000,
        "metadata": {"tool_call_id": "call-01"},
    }
    assert responder.events == [("status", emitted)]


def test_conversation_payload_accepts_context_only_and_enforces_combined_attachments(
    tmp_path: Path,
) -> None:
    data_root = tmp_path / "data"
    image = data_root / "uploads" / "context.png"
    image.parent.mkdir(parents=True)
    image.write_bytes(b"png-bytes")
    base = {
        "text": "",
        "session_id": "session-01",
        "actor_id": "person-01",
        "actor_name": "Test Person",
        "workspace_id": "workspace-01",
        "activity_context": {},
        "context_text": "hidden visual instruction",
    }
    context_attachment = attachment_payload(image, index=1, media_kind="image")

    validated = _validate_conversation_payload(
        {**base, "context_attachments": [context_attachment]},
        allowed_root=data_root,
    )
    assert validated["attachments"] == []
    assert validated["context_text"] == "hidden visual instruction"
    assert len(validated["context_attachments"]) == 1

    with pytest.raises(ValueError, match="beichen.attachment_invalid"):
        _validate_conversation_payload(
            {
                **base,
                "attachments": [context_attachment],
                "context_attachments": [context_attachment],
            },
            allowed_root=data_root,
        )

    reused_transfer = attachment_payload(image, index=2, media_kind="image")
    reused_transfer["transfer_id"] = context_attachment["transfer_id"]
    with pytest.raises(ValueError, match="beichen.attachment_invalid"):
        _validate_conversation_payload(
            {
                **base,
                "attachments": [reused_transfer],
                "context_attachments": [context_attachment],
            },
            allowed_root=data_root,
        )

    combined = [
        attachment_payload(image, index=index + 10, media_kind="image")
        for index in range(MAX_CONVERSATION_ATTACHMENTS + 1)
    ]
    with pytest.raises(ValueError, match="beichen.attachments_invalid"):
        _validate_conversation_payload(
            {
                **base,
                "attachments": combined[:8],
                "context_attachments": combined[8:],
            },
            allowed_root=data_root,
        )


def test_conversation_payload_requires_audio_for_speech_input(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    audio = data_root / "uploads" / "voice.wav"
    audio.parent.mkdir(parents=True)
    audio.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")
    base = {
        "text": "",
        "session_id": "session-01",
        "actor_id": "person-01",
        "actor_name": "Test Person",
        "workspace_id": "workspace-01",
        "activity_context": {},
        "speech_input": True,
        "speech_output": True,
        "speech_voice_id": "speaker-21",
    }

    validated = _validate_conversation_payload(
        {
            **base,
            "attachments": [
                {
                    **attachment_payload(audio, index=1, media_kind="audio"),
                    "capture_origin": "desktop_microphone",
                }
            ],
        },
        allowed_root=data_root,
    )
    assert validated["speech_input"] is True
    assert validated["speech_output"] is True
    assert validated["speech_voice_id"] == "speaker-21"

    with pytest.raises(ValueError, match="beichen.speech_attachment_required"):
        _validate_conversation_payload(
            {
                **base,
                "attachments": [attachment_payload(audio, index=3, media_kind="audio")],
            },
            allowed_root=data_root,
        )

    with pytest.raises(ValueError, match="beichen.speech_attachment_required"):
        _validate_conversation_payload(
            {**base, "text": "fallback", "attachments": []},
            allowed_root=data_root,
        )

    with pytest.raises(ValueError, match="beichen.speech_attachment_required"):
        _validate_conversation_payload(
            {
                **base,
                "text": "fallback",
                "attachments": [],
                "context_attachments": [
                    attachment_payload(audio, index=2, media_kind="audio")
                ],
            },
            allowed_root=data_root,
        )


def test_conversation_payload_rejects_attachment_outside_data_root(
    tmp_path: Path,
) -> None:
    outside = tmp_path / "outside.txt"
    outside.write_text("private", encoding="utf-8")
    payload = {
        "text": "",
        "session_id": "session-01",
        "actor_id": "person-01",
        "actor_name": "Test Person",
        "workspace_id": "workspace-01",
        "activity_context": {},
        "attachments": [
            {
                "attachment_id": "att_11111111111111111111111111111111",
                "transfer_id": "transfer-01",
                "display_name": "outside.txt",
                "media_kind": "file",
                "mime_type": "text/plain",
                "size_bytes": outside.stat().st_size,
                "temporary": True,
                "local_path": str(outside),
            }
        ],
    }

    with pytest.raises(ValueError, match="beichen.attachment_unavailable"):
        _validate_conversation_payload(payload, allowed_root=tmp_path / "data")


def test_conversation_payload_enforces_64_mib_per_file_limit(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    accepted = sparse_file(
        data_root / "uploads" / "accepted.bin",
        MAX_CONVERSATION_ATTACHMENT_BYTES,
    )
    rejected = sparse_file(
        data_root / "uploads" / "rejected.bin",
        MAX_CONVERSATION_ATTACHMENT_BYTES + 1,
    )
    base = {
        "text": "",
        "session_id": "session-01",
        "actor_id": "person-01",
        "actor_name": "Test Person",
        "workspace_id": "workspace-01",
        "activity_context": {},
    }

    validated = _validate_conversation_payload(
        {**base, "attachments": [attachment_payload(accepted, index=1)]},
        allowed_root=data_root,
    )
    assert validated["attachments"][0].size_bytes == (MAX_CONVERSATION_ATTACHMENT_BYTES)

    with pytest.raises(ValueError, match="beichen.attachment_invalid"):
        _validate_conversation_payload(
            {**base, "attachments": [attachment_payload(rejected, index=2)]},
            allowed_root=data_root,
        )


def test_conversation_payload_enforces_256_mib_batch_limit(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    accepted_paths = [
        sparse_file(
            data_root / "uploads" / f"part-{index}.bin",
            MAX_CONVERSATION_ATTACHMENT_BYTES,
        )
        for index in range(4)
    ]
    overflow = sparse_file(data_root / "uploads" / "overflow.bin", 1)
    base = {
        "text": "",
        "session_id": "session-01",
        "actor_id": "person-01",
        "actor_name": "Test Person",
        "workspace_id": "workspace-01",
        "activity_context": {},
    }
    accepted_payloads = [
        attachment_payload(path, index=index + 1)
        for index, path in enumerate(accepted_paths)
    ]

    validated = _validate_conversation_payload(
        {**base, "attachments": accepted_payloads},
        allowed_root=data_root,
    )
    assert sum(item.size_bytes or 0 for item in validated["attachments"]) == (
        MAX_CONVERSATION_TOTAL_ATTACHMENT_BYTES
    )

    with pytest.raises(ValueError, match="beichen.attachments_invalid"):
        _validate_conversation_payload(
            {
                **base,
                "attachments": [
                    *accepted_payloads,
                    attachment_payload(overflow, index=5),
                ],
            },
            allowed_root=data_root,
        )


def test_chat_route_prefers_attachment_capabilities_but_preserves_selected_route() -> (
    None
):
    application = route_application(
        ("text-only", "local_placeholder", {"tool_calling"}),
        (
            "multimodal",
            "local_placeholder",
            {"vision_input", "audio_input", "video_input", "file_input"},
        ),
    )
    attachments = [
        route_attachment("image"),
        route_attachment("audio"),
        route_attachment("video"),
        route_attachment("file"),
    ]

    selected = _select_chat_route(application, attachments=attachments)
    assert selected["channel_id"] == "multimodal"

    image_only = [route_attachment("image")]
    selected = _select_chat_route(
        application,
        {
            "channel_id": "text-only",
            "model_id": "text-only-model",
        },
        attachments=image_only,
    )
    assert selected["channel_id"] == "text-only"

    only_text_route = route_application(
        ("text-only", "local_placeholder", {"tool_calling"}),
    )
    selected = _select_chat_route(only_text_route, attachments=image_only)
    assert selected["channel_id"] == "text-only"

    with pytest.raises(ValueError, match="beichen.model_attachment_unsupported"):
        _select_chat_route(
            application,
            {
                "channel_id": "text-only",
                "model_id": "text-only-model",
            },
            attachments=attachments,
        )
    with pytest.raises(ValueError, match="beichen.model_attachment_unsupported"):
        _select_chat_route(only_text_route, attachments=attachments)


@pytest.mark.parametrize("media_type", ["image", "audio", "video"])
def test_remote_inline_routes_reject_attachments_over_runtime_limit(media_type) -> None:
    application = route_application(
        ("openai", "openai", {"vision_input", "audio_input", "video_input"}),
        max_inline_bytes=5 * 1024 * 1024,
    )

    with pytest.raises(ValueError, match="beichen.attachment_too_large_for_model"):
        _select_chat_route(
            application,
            attachments=[route_attachment(media_type, size_bytes=5 * 1024 * 1024 + 1)],
        )


def test_attachment_response_item_is_forwarded_to_desktop() -> None:
    responder = CaptureResponder()
    attachment = {
        "attachment_id": "attachment-out-01",
        "media_type": "file",
        "filename": "report.txt",
        "mime_type": "text/plain",
        "size_bytes": 6,
        "locators": [
            {
                "kind": "local_path",
                "value": "C:\\temp\\report.txt",
                "provider": None,
                "temporary": True,
                "metadata": {},
            }
        ],
        "metadata": {},
    }

    _emit_response_item(
        responder,  # type: ignore[arg-type]
        {"kind": "attachment", "attachment": attachment},
    )

    assert responder.events == [
        ("delta", {"kind": "attachment", "attachment": attachment})
    ]


def test_attachment_response_materializes_inline_data_to_temporary_file(
    tmp_path: Path,
) -> None:
    artifacts = tmp_path / "artifacts"
    uploads = tmp_path / "uploads"
    manager = ArtifactManager(
        MediaSettings(
            allowed_local_roots=[str(uploads), str(artifacts)],
            artifact_dir=str(artifacts),
        ),
        base_dir=tmp_path,
    )
    responder = CaptureResponder()
    payload = b"generated report"
    attachment = {
        "attachment_id": "att_22222222222222222222222222222222",
        "media_type": "file",
        "filename": "report.txt",
        "mime_type": "text/plain",
        "size_bytes": len(payload),
        "locators": [
            {
                "kind": "base64",
                "value": base64.b64encode(payload).decode("ascii"),
                "provider": None,
                "temporary": True,
                "metadata": {},
            }
        ],
        "metadata": {},
    }

    _emit_response_item(
        responder,  # type: ignore[arg-type]
        {"kind": "attachment", "attachment": attachment},
        artifact_manager=manager,
    )

    emitted = responder.events[0][1]["attachment"]
    assert isinstance(emitted, dict)
    locator = emitted["locators"][0]
    assert locator["kind"] == "local_path"
    assert locator["temporary"] is True
    assert Path(locator["value"]).read_bytes() == payload


def test_activity_context_projects_only_safe_summary_fields() -> None:
    context = _page_context(
        {
            "projection": {
                "surface": {
                    "surface_id": "window:music-player-01",
                    "title": "Music player",
                },
                "fields": [
                    {"key": "yichen.page_info.enabled", "value": {"type": "boolean", "value": True}},
                    {"key": "activity.windows", "value": {"type": "string", "value": "可见窗口共 2 个：日历、浏览器"}},
                    {
                        "key": "runtime.mode",
                        "value": {"type": "string", "value": "personal"},
                    },
                    {
                        "key": "activity.scope",
                        "value": {"type": "string", "value": "component"},
                    },
                    {
                        "key": "activity.module",
                        "value": {
                            "type": "string",
                            "value": "yichen.music_player",
                        },
                    },
                    {
                        "key": "journal.body",
                        "value": {"type": "string", "value": "private body"},
                    },
                ],
                "component": {
                    "component_id": "yichen.music_player",
                    "instance_id": "ignored-instance",
                    "view_id": "yichen.music_player.view.main.window",
                },
                "selection": {
                    "object_type": "resource.record",
                    "object_id": "resource-12",
                    "committed_revision": 8,
                    "content": "must not project",
                },
                "available_capabilities": [
                    "resource.read_metadata",
                    "activity.selection_reference",
                    "unsafe value",
                ],
            },
            "authorized_objects": [
                {
                    "authorization_id": "grant-01",
                    "allowed_fields": ["journal.body"],
                    "body": "must not project",
                }
            ],
        }
    )

    assert context["page_name"] == "Music player"
    assert context["page_path"] == "window:music-player-01"
    assert context["activity_module"] == "yichen.music_player"
    assert context["activity_summary"] == "yichen.music_player; 可见窗口共 2 个：日历、浏览器"
    serialized = str(context)
    assert "private body" not in serialized
    assert "must not project" not in serialized
    assert "ignored-instance" not in serialized
    assert "resource-12" not in serialized
    assert "resource.read_metadata" not in serialized


def test_page_context_rejects_unchecked_or_malformed_opt_in() -> None:
    for value in (None, {"type": "boolean", "value": False}, {"type": "string", "value": "true"}, {"type": "boolean", "value": 1}):
        assert _page_context({"projection": {
            "surface": {"title": "PAGE_SECRET", "surface_id": "page-secret"},
            "fields": [{"key": "yichen.page_info.enabled", "value": value}, {"key": "activity.windows", "value": {"type": "string", "value": "WINDOW_SECRET"}}],
        }}) == {}


def frontend_request() -> SidecarRequest:
    return SidecarRequest(
        request_id="frontend-01",
        operation="frontend.embed_info",
        trace={
            "trace_id": "0123456789abcdef0123456789abcdef",
            "span_id": "0123456789abcdef",
        },
        payload={},
        max_output_bytes=4096,
    )


def llm_request(operation: str, payload: dict[str, object]) -> SidecarRequest:
    return SidecarRequest(
        request_id=f"llm-{operation}",
        operation=operation,
        trace={
            "trace_id": "0123456789abcdef0123456789abcdef",
            "span_id": "0123456789abcdef",
        },
        payload=payload,
        max_output_bytes=1_048_576,
    )


def xingshi_node_request(graph_id: str) -> SidecarRequest:
    return SidecarRequest(
        request_id="xingshi-node-01",
        operation="xingshi.node.execute",
        trace={
            "trace_id": "0123456789abcdef0123456789abcdef",
            "span_id": "0123456789abcdef",
        },
        payload={
            "graph_id": graph_id,
            "node_id": "read_active_note",
            "capability_id": "xsy.notebook.active_note_read",
            "task_id": "job-01",
            "actor_id": "person-01",
            "workspace_id": "workspace-01",
            "arguments": {},
        },
        max_output_bytes=1_048_576,
    )


def test_xingshi_node_operation_reaches_the_real_capability_executor(
    tmp_path: Path,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    try:
        assert runtime.application is not None
        workspace = runtime.application.xingshi_design_workspace
        draft_id = workspace.snapshot()["selected_draft"]["draft_id"]
        workspace.upsert_node(
            draft_id,
            {
                "node_id": "read_active_note",
                "node_type": "tool_call",
                "title": "Read active note",
                "description": "Read the local active-note projection.",
                "callable_tools": ["xsy.notebook.active_note_read"],
            },
        )
        graph = workspace.publish_draft(draft_id)
        responder = CaptureResponder()

        runtime.handle(
            xingshi_node_request(graph.graph_id),
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert responder.failure is None
        assert responder.result is not None
        assert responder.result["status"] == "succeeded", responder.result
        assert responder.result["code"] == "xingshi.node_succeeded"
        fields = responder.result["output"]["fields"]
        assert isinstance(fields, list)
        assert len(fields) == 6
        assert all(
            isinstance(field, dict) and field.get("content") == "" for field in fields
        )
    finally:
        runtime.stop()


def test_real_application_conversation_uses_native_runtime_and_outbox(
    tmp_path: Path,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    runtime = SidecarApplicationRuntime(roots)
    host_gateway = _start_with_trusted_activity_host(runtime)
    try:
        assert runtime.application is not None
        favorite = roots.data_root / "favorites" / "kept-note.txt"
        favorite.parent.mkdir(parents=True, exist_ok=True)
        favorite.write_text("persistent knowledge", encoding="utf-8")
        readable = runtime.application.llm_core_runtime.artifacts.validate_local_path(
            str(favorite)
        )
        assert readable.read_text(encoding="utf-8") == "persistent knowledge"

        responder = CaptureResponder()
        request = conversation_request()
        request.payload["beichen_trusted_host_scope"] = {
            "owner_id": "person-01",
            "principal_id": "a" * 64,
            "workspace_id": "workspace-01",
            "desktop_session_id": "session-01",
            "desktop_worker_generation": 1,
        }
        request.payload["history_workspace_id"] = (
            DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
        )
        runtime.handle(
            request,
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert responder.failure is None
        assert responder.result is not None
        assert responder.result["status"] == "completed"
        activity_calls = [
            payload
            for _parent, operation, payload in host_gateway.calls
            if operation == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION
        ]
        assert len(activity_calls) == 1
        identity_calls = [
            payload
            for _parent, operation, payload in host_gateway.calls
            if operation == "xingshi.identity.resolve"
        ]
        assert identity_calls == [
            {
                "ingress_domain": "yichen_native",
                "stable_endpoint": "beichen-global",
                "channel_account_id": "a" * 64,
            }
        ]
        assert [
            payload
            for _parent, operation, payload in host_gateway.calls
            if operation == "beichen.governance.proposal.view"
        ] == [{"limit": 32}]
        assert all(
            operation != "beichen.governance.vote_active"
            for _parent, operation, _payload in host_gateway.calls
        )
        assert any(
            event == "delta" and payload.get("text") == "local placeholder response"
            for event, payload in responder.events
        )
        assert runtime.conversation_history is not None
        history = runtime.conversation_history.list_messages(
            workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
            actor_id="person-01",
            session_id="session-01",
        )
        assistant = history["messages"][-1]
        assert assistant["role"] == "assistant"
        assert assistant["progress"][0]["kind"] == "thinking"
        assert assistant["progress"][0]["state"] == "completed"
        assert [
            block["progress"]
            for block in assistant["blocks"]
            if block["kind"] == "progress"
        ] == assistant["progress"]
        assert (roots.data_root / "config/llm_core/channels.json").is_file()
        assert (roots.data_root / "runtime_state/beichen_hub").is_dir()
        runtime_config = json.loads(
            (roots.data_root / "config/llm_core/runtime.json").read_text(
                encoding="utf-8"
            )
        )
        assert runtime_config["media"]["allowed_local_roots"] == [
            str((roots.data_root / "uploads").resolve()),
            str((roots.data_root / "artifacts").resolve()),
            str((roots.data_root / "favorites").resolve()),
            str((roots.data_root / "conversation-receive-cache").resolve()),
            str((roots.data_root / "submitted-media").resolve()),
            str((roots.data_root / "runtime_state" / "beichen_hub" / "multimedia_cache").resolve()),
        ]
    finally:
        runtime.stop()


def test_conversation_internal_only_completed_run_closes_without_public_response(
    tmp_path: Path,
    monkeypatch,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    run_id = "run_" + "5" * 32
    completed = (
        HubRunState.create(inbound_event_id="evt_" + "6" * 32, run_id=run_id)
        .transition(HubRunStatus.RUNNING)
        .transition(HubRunStatus.COMPLETED)
    )

    class CompletedWithoutPublicResponse:
        def __init__(self) -> None:
            self.claim_calls = 0
            self.inspect_calls = 0
            self.cancel_calls = 0

        def claim_responses(self, **_kwargs):
            self.claim_calls += 1
            return ()

        def inspect_run_responses(self, inspected_run_id: str):
            assert inspected_run_id == run_id
            self.inspect_calls += 1
            return ()

        def get_run(self, inspected_run_id: str) -> HubRunState:
            assert inspected_run_id == run_id
            return completed

        def cancel_run(self, *_args, **_kwargs):
            self.cancel_calls += 1
            raise AssertionError("a completed internal-only Run must not be cancelled")

    runtime = CompletedWithoutPublicResponse()
    try:
        assert sidecar.application is not None
        assert sidecar.adapter is not None
        responder = CaptureResponder()
        with monkeypatch.context() as patch:
            patch.setattr(sidecar.application, "runtime", runtime)
            patch.setattr(
                sidecar.adapter,
                "submit_message",
                lambda **_kwargs: {"run_id": run_id},
            )
            sidecar.handle(
                conversation_request("conversation-internal-only"),
                responder,  # type: ignore[arg-type]
                threading.Event(),
            )

        assert responder.failure is None
        assert responder.result == {"status": "completed", "run_id": run_id}
        assert runtime.claim_calls == 1
        assert runtime.inspect_calls == 1
        assert runtime.cancel_calls == 0
    finally:
        sidecar.stop()


def test_conversation_completed_run_waits_for_pending_public_final(
    tmp_path: Path,
    monkeypatch,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    run_id = "run_" + "7" * 32
    completed = (
        HubRunState.create(inbound_event_id="evt_" + "8" * 32, run_id=run_id)
        .transition(HubRunStatus.RUNNING)
        .transition(HubRunStatus.COMPLETED)
    )
    final = HubResponse(
        run_id=run_id,
        inbound_event_id="evt_" + "8" * 32,
        sequence=1,
        kind=HubResponseKind.FINAL,
        reply_target=ReplyTarget(
            adapter="native_frontend",
            instance_id="native-default",
            address={"session_id": "session-01"},
        ),
        items=[ResponseTextItem(text="public final reply")],
    )
    final_delivery = ResponseDelivery(
        response=final,
        emission_key=f"final:{run_id}",
        status=ResponseDeliveryStatus.LEASED,
        attempt_count=1,
        consumer_id="sidecar-conversation-public-final",
        lease_id="lease-conversation-public-final",
        lease_expires_at=datetime.now(timezone.utc) + timedelta(seconds=5),
    )

    class CompletedWithPendingPublicFinal:
        def __init__(self) -> None:
            self.claim_calls = 0
            self.inspect_calls = 0
            self.ack_calls: list[dict[str, object]] = []
            self.cancel_calls = 0

        def claim_responses(self, **_kwargs):
            self.claim_calls += 1
            return () if self.claim_calls == 1 else (final_delivery,)

        def inspect_run_responses(self, inspected_run_id: str):
            assert inspected_run_id == run_id
            self.inspect_calls += 1
            return (
                ResponseDeliveryResult(
                    response_id=final.response_id,
                    status=ResponseDeliveryStatus.PENDING,
                    response=final,
                ),
            )

        def get_run(self, inspected_run_id: str) -> HubRunState:
            assert inspected_run_id == run_id
            return completed

        def ack_response(self, response_id: str, **kwargs):
            self.ack_calls.append({"response_id": response_id, **kwargs})

        def cancel_run(self, *_args, **_kwargs):
            self.cancel_calls += 1
            raise AssertionError("a completed Run with a public final must not cancel")

    runtime = CompletedWithPendingPublicFinal()
    try:
        assert sidecar.application is not None
        assert sidecar.adapter is not None
        responder = CaptureResponder()
        with monkeypatch.context() as patch:
            patch.setattr(sidecar.application, "runtime", runtime)
            patch.setattr(
                sidecar.adapter,
                "submit_message",
                lambda **_kwargs: {"run_id": run_id},
            )
            sidecar.handle(
                conversation_request("conversation-pending-public-final"),
                responder,  # type: ignore[arg-type]
                threading.Event(),
            )

        assert responder.failure is None
        assert responder.result == {"status": "completed", "run_id": run_id}
        assert ("delta", {"kind": "text", "text": "public final reply"}) in responder.events
        assert runtime.claim_calls == 2
        assert runtime.inspect_calls == 1
        assert runtime.ack_calls == [
            {
                "response_id": final.response_id,
                "consumer_id": "sidecar-conversation-public-final",
                "lease_id": "lease-conversation-public-final",
                "output_modality": None,
            }
        ]
        assert runtime.cancel_calls == 0
    finally:
        sidecar.stop()


@pytest.mark.parametrize(
    ("terminal_state", "expected_failure"),
    [
        (HubRunStatus.CANCELLED, ("sidecar.request_cancelled", False)),
        (HubRunStatus.FAILED, ("beichen.agent_protocol_invalid", False)),
    ],
)
def test_conversation_noncompleted_run_terminal_semantics_are_unchanged(
    tmp_path: Path,
    monkeypatch,
    terminal_state: HubRunStatus,
    expected_failure: tuple[str, bool],
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    run_id = "run_" + "9" * 32
    running = HubRunState.create(
        inbound_event_id="evt_" + "a" * 32,
        run_id=run_id,
    ).transition(HubRunStatus.RUNNING)
    terminal = (
        running.transition(
            HubRunStatus.FAILED,
            failure_code=HUB_AGENT_PROTOCOL_INVALID,
            failure_message="private failure detail",
        )
        if terminal_state == HubRunStatus.FAILED
        else running.transition(
            HubRunStatus.CANCELLED,
            cancellation_reason="test_cancelled",
        )
    )

    class TerminalRunRuntime:
        def __init__(self) -> None:
            self.inspect_calls = 0
            self.cancel_calls = 0

        def claim_responses(self, **_kwargs):
            return ()

        def get_run(self, inspected_run_id: str) -> HubRunState:
            assert inspected_run_id == run_id
            return terminal

        def inspect_run_responses(self, _inspected_run_id: str):
            self.inspect_calls += 1
            raise AssertionError("only completed Runs inspect native terminal responses")

        def cancel_run(self, *_args, **_kwargs):
            self.cancel_calls += 1
            raise AssertionError("terminal failure/cancellation must not cancel again")

    runtime = TerminalRunRuntime()
    try:
        assert sidecar.application is not None
        assert sidecar.adapter is not None
        responder = CaptureResponder()
        with monkeypatch.context() as patch:
            patch.setattr(sidecar.application, "runtime", runtime)
            patch.setattr(
                sidecar.adapter,
                "submit_message",
                lambda **_kwargs: {"run_id": run_id},
            )
            sidecar.handle(
                conversation_request(f"conversation-{terminal_state.value}"),
                responder,  # type: ignore[arg-type]
                threading.Event(),
            )

        assert responder.result is None
        assert responder.failure == expected_failure
        assert runtime.inspect_calls == 0
        assert runtime.cancel_calls == 0
    finally:
        sidecar.stop()


@pytest.mark.parametrize(
    ("directive_kind", "terminal_status", "expected_failure"),
    [
        (RunDirectiveKind.FAIL, HubRunStatus.FAILED, ("beichen.agent_protocol_invalid", False)),
        (RunDirectiveKind.TIME_OUT, HubRunStatus.TIMED_OUT, ("beichen.model_invocation_timed_out", True)),
    ],
)
def test_native_failure_commit_before_error_publish_keeps_poll_consumer_and_fifo(
    tmp_path: Path, monkeypatch, directive_kind, terminal_status, expected_failure
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources"))
    )
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    publication_entered = threading.Event()
    release_publication = threading.Event()

    class TerminalThenFinal:
        def process(self, context):
            if context.root_event.source.external_event_id == "terminal-race":
                return RunDirective(
                    kind=directive_kind,
                    failure_code=(
                        HUB_AGENT_PROTOCOL_INVALID
                        if directive_kind == RunDirectiveKind.FAIL
                        else HUB_LLM_INVOCATION_TIMEOUT
                    ),
                    public_message="The request failed.",
                )
            context.publish(HubResponseKind.FINAL, [ResponseTextItem(text="next reply")])
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    assert sidecar.application is not None
    runtime = sidecar.application.runtime
    outbox = sidecar.application.runtime_state.response_outbox
    enqueue = outbox.enqueue

    def delayed_enqueue(response, *, emission_key):
        if response.kind == HubResponseKind.ERROR:
            publication_entered.set()
            assert release_publication.wait(5)
        return enqueue(response, emission_key=emission_key)

    monkeypatch.setattr(runtime._coordinator, "_processor", TerminalThenFinal())
    monkeypatch.setattr(outbox, "enqueue", delayed_enqueue)
    try:
        request = conversation_request("terminal-race")
        request = SidecarRequest(
            request.request_id, "conversation.submit", request.trace,
            request.payload, request.max_output_bytes,
        )
        submitted = CaptureResponder()
        sidecar.handle(request, submitted, threading.Event())
        assert submitted.failure is None and submitted.result is not None
        run_id = submitted.result["run_id"]
        assert publication_entered.wait(3)
        assert runtime.get_run(run_id).status == terminal_status
        assert runtime.inspect_run_responses(run_id) == ()

        poll = SidecarRequest(
            "poll-race", "conversation.poll", request.trace,
            {"request_id": request.request_id}, request.max_output_bytes,
        )
        paused = CaptureResponder()
        poll_thread = threading.Thread(
            target=sidecar.handle, args=(poll, paused, threading.Event()), daemon=True
        )
        poll_thread.start()
        poll_thread.join(timeout=1)
        assert not poll_thread.is_alive(), "poll must not wait for the producer's publication lock"
        assert paused.failure is None
        assert paused.result["status"] == "pending"
        assert request.request_id in sidecar._conversations

        release_publication.set()
        deadline = time.monotonic() + 3
        delivered = CaptureResponder()
        while time.monotonic() < deadline:
            delivered = CaptureResponder()
            sidecar.handle(poll, delivered, threading.Event())
            if delivered.failure is not None:
                break
            time.sleep(0.01)
        assert delivered.failure == expected_failure
        results = runtime.inspect_run_responses(run_id)
        assert len(results) == 1
        assert results[0].status == ResponseDeliveryStatus.DELIVERED
        assert runtime.get_run_record(run_id).terminal_response_intent is None
        assert request.request_id not in sidecar._conversations

        following = CaptureResponder()
        sidecar.handle(conversation_request("after-terminal-race"), following, threading.Event())
        assert following.failure is None
        assert following.result["status"] == "completed"
        assert any(event == "delta" and payload.get("text") == "next reply" for event, payload in following.events)
        assert outbox.health()["pending"] == 0
        assert outbox.health()["leased"] == 0
    finally:
        release_publication.set()
        sidecar.stop()


def test_native_failure_publication_write_error_recovers_by_poll_without_restart(
    tmp_path: Path, monkeypatch
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources"))
    )
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    failed_enqueue = threading.Event()

    class FailedProcessor:
        def process(self, _context):
            return RunDirective(
                kind=RunDirectiveKind.FAIL, failure_code=HUB_AGENT_PROTOCOL_INVALID,
                public_message="The request failed.",
            )

    assert sidecar.application is not None
    runtime = sidecar.application.runtime
    outbox = sidecar.application.runtime_state.response_outbox
    enqueue = outbox.enqueue

    def fail_once(response, *, emission_key):
        if response.kind == HubResponseKind.ERROR and not failed_enqueue.is_set():
            failed_enqueue.set()
            raise OSError("simulated outbox write failure")
        return enqueue(response, emission_key=emission_key)

    monkeypatch.setattr(runtime._coordinator, "_processor", FailedProcessor())
    monkeypatch.setattr(outbox, "enqueue", fail_once)
    try:
        request = conversation_request("outbox-retry")
        submitted = CaptureResponder()
        sidecar._submit_conversation(request, submitted, threading.Event())
        assert submitted.result is not None
        run_id = submitted.result["run_id"]
        assert failed_enqueue.wait(3)
        poll = SidecarRequest(
            "poll-write-retry", "conversation.poll", request.trace,
            {"request_id": request.request_id}, request.max_output_bytes,
        )
        completed = CaptureResponder()
        sidecar.handle(poll, completed, threading.Event())
        assert completed.failure == ("beichen.agent_protocol_invalid", False)
        results = runtime.inspect_run_responses(run_id)
        assert len(results) == 1 and results[0].status == ResponseDeliveryStatus.DELIVERED
        assert results[0].response.sequence == 2
        assert runtime.get_run_record(run_id).terminal_response_intent is None
        assert outbox.health()["pending"] == 0
    finally:
        sidecar.stop()


def test_native_failure_persistent_outbox_write_error_has_bounded_live_consumer_recovery(
    tmp_path: Path, monkeypatch
) -> None:
    from core.beichen_hub import sidecar_application as sidecar_module

    roots = SidecarRoots.resolve(
        str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources"))
    )
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    failed_enqueue = threading.Event()

    class FailedThenFinal:
        def process(self, context):
            if context.root_event.source.external_event_id == "persistent-write-failure":
                return RunDirective(
                    kind=RunDirectiveKind.FAIL, failure_code=HUB_AGENT_PROTOCOL_INVALID,
                    public_message="The request failed.",
                )
            context.publish(HubResponseKind.FINAL, [ResponseTextItem(text="next reply")])
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    assert sidecar.application is not None
    runtime = sidecar.application.runtime
    outbox = sidecar.application.runtime_state.response_outbox
    enqueue = outbox.enqueue

    def reject_error(response, *, emission_key):
        if response.kind == HubResponseKind.ERROR:
            failed_enqueue.set()
            raise OSError("simulated persistent outbox write failure")
        return enqueue(response, emission_key=emission_key)

    monkeypatch.setattr(runtime._coordinator, "_processor", FailedThenFinal())
    monkeypatch.setattr(outbox, "enqueue", reject_error)
    try:
        request = conversation_request("persistent-write-failure")
        submitted = CaptureResponder()
        sidecar._submit_conversation(request, submitted, threading.Event())
        assert submitted.result is not None
        run_id = submitted.result["run_id"]
        assert failed_enqueue.wait(3)
        clock = [1000.0]
        with monkeypatch.context() as timer_patch:
            timer_patch.setattr(
                sidecar_module, "time",
                SimpleNamespace(monotonic=lambda: clock[0], time=time.time, sleep=time.sleep),
            )
            poll = SidecarRequest(
                "poll-persistent-write", "conversation.poll", request.trace,
                {"request_id": request.request_id}, request.max_output_bytes,
            )
            waiting = CaptureResponder()
            sidecar.handle(poll, waiting, threading.Event())
            assert waiting.failure is None and waiting.result["status"] == "pending"
            clock[0] += runtime.config.response_publish_timeout_seconds - 0.01
            still_waiting = CaptureResponder()
            sidecar.handle(poll, still_waiting, threading.Event())
            assert still_waiting.failure is None and still_waiting.result["status"] == "pending"
            clock[0] += 0.02
            ended = CaptureResponder()
            sidecar.handle(poll, ended, threading.Event())
            assert ended.failure == ("beichen.agent_protocol_invalid", False)
        assert request.request_id not in sidecar._conversations
        closed = runtime.get_run_record(run_id)
        assert closed.native_response_closed_reason == "native_conversation_consumer_failed"
        assert closed.terminal_response_intent is None
        assert runtime.inspect_run_responses(run_id) == ()

        following = CaptureResponder()
        sidecar.handle(conversation_request("after-persistent-failure"), following, threading.Event())
        assert following.failure is None and following.result["status"] == "completed"
        assert outbox.health()["pending"] == 0
    finally:
        sidecar.stop()


def test_native_cancelled_paused_poll_closes_unsent_frames_and_fences_late_publish(
    tmp_path: Path, monkeypatch
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources"))
    )
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    interim_ready = threading.Event()
    release = threading.Event()

    class PausedThenFinal:
        def process(self, context):
            if context.root_event.source.external_event_id == "paused-consumer":
                context.publish(HubResponseKind.PROGRESS, [ResponseTextItem(text="unsent")])
                interim_ready.set()
                assert release.wait(5)
            context.publish(HubResponseKind.FINAL, [ResponseTextItem(text="following")])
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    assert sidecar.application is not None
    runtime = sidecar.application.runtime
    monkeypatch.setattr(runtime._coordinator, "_processor", PausedThenFinal())
    closure_results = []
    observe_delivery = sidecar.application.response_delivery._result_observer

    def observe_closure(result):
        if result.status == ResponseDeliveryStatus.DEAD_LETTER:
            closure_results.append(result)
        observe_delivery(result)

    sidecar.application.response_delivery.bind_result_observer(observe_closure)
    try:
        request = conversation_request("paused-consumer")
        submitted = CaptureResponder()
        sidecar._submit_conversation(request, submitted, threading.Event())
        run_id = submitted.result["run_id"]
        assert interim_ready.wait(3)
        assert runtime.inspect_run_responses(run_id)[0].status == ResponseDeliveryStatus.PENDING

        paused = CaptureResponder()
        sidecar.handle(
            SidecarRequest(
                "cancel-paused-poll", "conversation.poll", request.trace,
                {"request_id": request.request_id, "cancelled": True}, request.max_output_bytes,
            ), paused, threading.Event(),
        )
        assert paused.failure == ("sidecar.request_cancelled", False)
        record = runtime.get_run_record(run_id)
        assert record.state.status == HubRunStatus.CANCELLED
        assert record.native_response_closed_reason == "native_conversation_cancelled"
        results = runtime.inspect_run_responses(run_id)
        assert len(results) == 1 and results[0].status == ResponseDeliveryStatus.DEAD_LETTER
        assert results[0].sent_at is None
        assert len(closure_results) == 1
        assert closure_results[0].response_id == results[0].response_id

        release.set()
        following = CaptureResponder()
        sidecar.handle(conversation_request("after-paused-consumer"), following, threading.Event())
        assert following.failure is None and following.result["status"] == "completed"
        assert len(runtime.inspect_run_responses(run_id)) == 1
        assert sidecar.application.runtime_state.response_outbox.health()["pending"] == 0
    finally:
        release.set()
        sidecar.stop()


def test_native_hot_reload_clears_legacy_error_before_producer_recovery_and_new_chat(
    tmp_path: Path, monkeypatch
) -> None:
    from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink

    roots = SidecarRoots.resolve(
        str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources"))
    )
    _pin_test_primary_chat(roots)
    first = SidecarApplicationRuntime(roots)
    host = _start_with_trusted_activity_host(first)
    assert first.application is not None and first.adapter is not None

    class FailedLegacyProducer:
        def process(self, _context):
            return RunDirective(
                kind=RunDirectiveKind.FAIL, failure_code=HUB_AGENT_PROTOCOL_INVALID,
                public_message="The old request failed.",
            )

    old_runtime = first.application.runtime
    monkeypatch.setattr(old_runtime._coordinator, "_processor", FailedLegacyProducer())
    old_submission = first.adapter.submit_message(
        text="legacy unconsumed request", channel_id="test-channel", model_id="test-model",
        session_id="session-01", actor_id="person-01", workspace_id="workspace-01",
        external_event_id="legacy-error-owner",
    )
    old_run_id = old_submission["run_id"]
    deadline = time.monotonic() + 3
    while time.monotonic() < deadline and not old_runtime.inspect_run_responses(old_run_id):
        time.sleep(0.01)
    old_results = old_runtime.inspect_run_responses(old_run_id)
    assert len(old_results) == 1 and old_results[0].status == ResponseDeliveryStatus.PENDING
    first.stop()

    second = SidecarApplicationRuntime(roots)
    gate = BootstrapEffectsGate(2)
    second.bind_bootstrap_contracts(gate, BootstrapProgressSink())
    second.bind_native_conversation_reset_owner("person-01")
    second.start(host)
    try:
        assert second.application is not None
        runtime = second.application.runtime
        reset = runtime.get_run_record(old_run_id)
        assert reset.native_response_closed_reason == "native_conversation_reloaded"
        assert reset.terminal_response_intent is None
        assert runtime.inspect_run_responses(old_run_id)[0].status == ResponseDeliveryStatus.DEAD_LETTER
        assert second.application.runtime_state.response_outbox.health()["pending"] == 0
        assert runtime._coordinator.queued_count == 0
        gate.require_closed()

        second.grant_bootstrap_effects("b" * 64)
        following = CaptureResponder()
        second.handle(conversation_request("new-generation-chat"), following, threading.Event())
        assert following.failure is None
        assert following.result["status"] == "completed"
        assert any(event == "delta" and payload.get("text") == "local placeholder response" for event, payload in following.events)
        assert second.application.runtime_state.response_outbox.health()["pending"] == 0
    finally:
        second.stop()


def test_terminal_frame_commits_history_before_next_same_session_request(
    tmp_path: Path,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    try:
        assert runtime.conversation_history is not None
        second = CaptureResponder()

        class ImmediateNextResponder(CaptureResponder):
            def complete(self, payload: dict[str, object]) -> bool:
                committed = runtime.conversation_history.list_messages(
                    workspace_id="workspace-01",
                    actor_id="person-01",
                    session_id="session-01",
                )
                assert [item["role"] for item in committed["messages"]] == [
                    "user",
                    "assistant",
                ]
                assert committed["messages"][-1]["text"] == (
                    "local placeholder response"
                )
                runtime.handle(
                    conversation_request("conversation-immediate-next"),
                    second,  # type: ignore[arg-type]
                    threading.Event(),
                )
                return super().complete(payload)

        first = ImmediateNextResponder()
        runtime.handle(
            conversation_request("conversation-first"),
            first,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert first.failure is None
        assert first.result is not None
        assert second.failure is None
        assert second.result is not None
        final_history = runtime.conversation_history.list_messages(
            workspace_id="workspace-01",
            actor_id="person-01",
            session_id="session-01",
        )
        assert [item["role"] for item in final_history["messages"]] == [
            "user",
            "assistant",
            "user",
            "assistant",
        ]
    finally:
        runtime.stop()


def test_desktop_sidecar_typed_input_resume_and_cancel_are_end_to_end(
    tmp_path: Path,
    monkeypatch,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    adapted_calls = 0

    def wait_then_complete(invocation) -> ModelOutput:
        nonlocal adapted_calls
        adapted_calls += 1
        if adapted_calls in {1, 3}:
            return ModelOutput(
                invocation_id=invocation.invocation_id,
                items=[
                    InputRequestItem(
                        prompt="请补充文件名",
                        expected_format={"type": "string"},
                    )
                ],
                next_action=ModelNextAction.WAIT_FOR_INPUT,
            )
        return ModelOutput(
            invocation_id=invocation.invocation_id,
            items=[AssistantMessageItem(content="已按补充信息继续")],
            next_action=ModelNextAction.FINAL,
        )

    monkeypatch.setattr(runner_module, "adapt_chat_invocation", wait_then_complete)
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    try:
        waiting = CaptureResponder()
        runtime.handle(
            conversation_request("desktop-interaction-wait"),
            waiting,  # type: ignore[arg-type]
            threading.Event(),
        )
        assert waiting.failure is None
        assert waiting.result is not None
        assert waiting.result["status"] == "waiting_for_interaction"
        interaction = next(
            payload
            for event, payload in waiting.events
            if event == "status" and payload.get("kind") == "input_request"
        )
        assert interaction["run_id"] == waiting.result["run_id"]
        assert interaction["prompt"] == "请补充文件名"
        assert interaction["expected_format"] == {"type": "string"}
        assert isinstance(interaction["expires_at_unix_ms"], int)
        history = runtime.conversation_history
        assert history is not None
        waiting_history = history.list_messages(workspace_id="workspace-01", actor_id="person-01", session_id="session-01")["messages"]
        question_message = waiting_history[-1]
        assert question_message["message_id"] == "desktop-interaction-wait:assistant"
        assert question_message["role"] == "assistant"
        assert question_message["text"] == "请补充文件名"
        assert any(block.get("kind") == "text" and block["text"] == "请补充文件名" for block in question_message["blocks"])
        budget_status_events = [
            (event, payload)
            for event, payload in waiting.events
            if payload.get("item_id") == "agent-budget"
        ]
        assert any(
            event == "status"
            and payload.get("item_id") == "agent-budget"
            and isinstance(payload.get("text"), str)
            and str(payload["text"]).startswith("工具调用 0，估算输入余量 ")
            for event, payload in budget_status_events
        ), (
            budget_status_events,
            [
                (record.category.value, record.name, record.payload)
                for record in runtime.application.xingshi_graph.trace_for_run(
                    interaction["run_id"], limit=100
                )
                if "budget" in record.name
            ],
        )

        resume_request = conversation_request("desktop-interaction-resume")
        resume_request.payload.update(
            {
                "text": "报告.txt",
                "interaction_response": {
                    "run_id": interaction["run_id"],
                    "interaction_id": interaction["interaction_id"],
                    "kind": "input",
                },
            }
        )
        resumed = CaptureResponder()
        runtime.handle(
            resume_request,
            resumed,  # type: ignore[arg-type]
            threading.Event(),
        )
        assert resumed.failure is None
        assert resumed.result is not None
        assert resumed.result["status"] == "completed"
        assert any(
            event == "delta" and payload.get("text") == "已按补充信息继续"
            for event, payload in resumed.events
        )
        resumed_history = history.list_messages(workspace_id="workspace-01", actor_id="person-01", session_id="session-01")["messages"]
        assert resumed_history[:2] == waiting_history
        assert resumed_history[2]["message_id"] == "desktop-interaction-resume:user"
        assert resumed_history[2]["role"] == "user" and resumed_history[2]["text"] == "报告.txt"

        cancel_wait = CaptureResponder()
        runtime.handle(
            conversation_request("desktop-interaction-cancel-wait"),
            cancel_wait,  # type: ignore[arg-type]
            threading.Event(),
        )
        cancel_interaction = next(
            payload
            for event, payload in cancel_wait.events
            if event == "status" and payload.get("kind") == "input_request"
        )
        cancel_request = conversation_request("desktop-interaction-cancel")
        cancel_request.payload.update(
            {
                "text": "",
                "interaction_response": {
                    "run_id": cancel_interaction["run_id"],
                    "interaction_id": cancel_interaction["interaction_id"],
                    "kind": "input",
                    "decision": "cancelled",
                },
            }
        )
        cancelled = CaptureResponder()
        runtime.handle(
            cancel_request,
            cancelled,  # type: ignore[arg-type]
            threading.Event(),
        )
        assert cancelled.failure is None
        assert cancelled.result == {
            "status": "cancelled",
            "run_id": cancel_interaction["run_id"],
        }
        assert adapted_calls == 3
    finally:
        runtime.stop()


@pytest.mark.parametrize("decision", ["accepted", "rejected", "cancelled", "invalid"])
def test_empty_confirmation_saves_validated_receipt_and_continuation(
    tmp_path: Path,
    monkeypatch,
    decision: str,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    adapted_calls = 0

    def wait_then_complete(invocation) -> ModelOutput:
        nonlocal adapted_calls
        adapted_calls += 1
        if adapted_calls == 1:
            return ModelOutput(
                invocation_id=invocation.invocation_id,
                items=[
                    ConfirmationRequestItem(prompt="Confirm test", subject="Local test")
                ],
                next_action=ModelNextAction.WAIT_FOR_CONFIRMATION,
            )
        return ModelOutput(
            invocation_id=invocation.invocation_id,
            items=[AssistantMessageItem(content="Confirmation continuation completed")],
            next_action=ModelNextAction.FINAL,
        )

    monkeypatch.setattr(runner_module, "adapt_chat_invocation", wait_then_complete)
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    try:
        waiting = CaptureResponder()
        runtime.handle(
            conversation_request("confirmation-history-wait"),
            waiting,
            threading.Event(),
        )
        assert waiting.failure is None
        assert waiting.result["status"] == "waiting_for_interaction"
        interaction = next(
            payload
            for event, payload in waiting.events
            if event == "status" and payload.get("kind") == "confirmation_request"
        )
        history = runtime.conversation_history
        assert history is not None

        def messages():
            return history.list_messages(
                workspace_id="workspace-01",
                actor_id="person-01",
                session_id="session-01",
            )["messages"]

        before = messages()
        assert [item["role"] for item in before] == ["user", "assistant"]
        assert before[1]["text"] == "Local test\n\nConfirm test"
        assert any(block.get("kind") == "text" and block["text"] == before[1]["text"] for block in before[1]["blocks"])
        resume = conversation_request("confirmation-history-resume")
        resume.payload.update(
            {
                "text": "",
                "interaction_response": {
                    "run_id": interaction["run_id"],
                    "interaction_id": (
                        ConfirmationRequestItem(
                            prompt="Other", subject="Other"
                        ).interaction_id
                        if decision == "invalid"
                        else interaction["interaction_id"]
                    ),
                    "kind": "confirmation",
                    "decision": "accepted" if decision == "invalid" else decision,
                },
            }
        )
        resumed = CaptureResponder()
        runtime.handle(resume, resumed, threading.Event())
        after = messages()
        if decision in {"accepted", "rejected"}:
            assert resumed.failure is None
            assert resumed.result["status"] == "completed"
            assert [item["role"] for item in after] == [
                "user",
                "assistant",
                "user",
                "assistant",
            ]
            assert after[:2] == before
            assert after[2]["message_id"] == "confirmation-history-resume:user"
            assert after[2]["text"] == (
                "确认执行" if decision == "accepted" else "拒绝执行"
            )
            assert resume.payload["text"] == ""
            assert after[-1]["message_id"] == "confirmation-history-resume:assistant"
            assert after[-1]["text"] == "Confirmation continuation completed"
            assert not any(item["state"] == "running" for item in after[-1]["progress"])
            runtime.handle(resume, CaptureResponder(), threading.Event())
            assert messages() == after
            assert adapted_calls == 2
        else:
            assert adapted_calls == 1
            if decision == "cancelled":
                assert resumed.failure is None
                assert resumed.result["status"] == "cancelled"
                assert after[:2] == before
                assert len(after) == 3
                assert after[-1]["role"] == "user"
                assert after[-1]["text"] == "取消任务"
            else:
                assert after == before
                assert resumed.failure is not None
    finally:
        runtime.stop()


def test_conversation_model_context_reaches_model_but_never_history(
    tmp_path: Path,
    monkeypatch,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    try:
        assert runtime.adapter is not None
        assert runtime.conversation_history is not None
        image = roots.data_root / "uploads" / "visual-context.png"
        image.parent.mkdir(parents=True, exist_ok=True)
        image.write_bytes(
            base64.b64decode(
                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk"
                "/x8AAusB9Wl2nMsAAAAASUVORK5CYII="
            )
        )
        captured: list[dict[str, object]] = []
        submit_message = runtime.adapter.submit_message

        def capture_submit(**kwargs):
            captured.append(dict(kwargs))
            return submit_message(**kwargs)

        monkeypatch.setattr(runtime.adapter, "submit_message", capture_submit)
        request = conversation_request("conversation-hidden-context")
        request.payload.update(
            {
                "context_text": "hidden visual instruction",
                "context_attachments": [
                    attachment_payload(image, index=31, media_kind="image")
                ],
            }
        )
        responder = CaptureResponder()

        runtime.handle(request, responder, threading.Event())

        assert responder.failure is None
        assert captured[0]["text"] == "hidden visual instruction\n\nhello"
        model_attachments = captured[0]["attachments"]
        assert isinstance(model_attachments, list)
        assert [item.attachment_id for item in model_attachments] == [
            "att_0000000000000000000000000000001f"
        ]
        visible_history = runtime.conversation_history.list_messages(
            workspace_id="workspace-01",
            actor_id="person-01",
            session_id="session-01",
        )
        user = visible_history["messages"][0]
        assert user["role"] == "user"
        assert user["text"] == "hello"
        assert user["attachments"] == []
        assert "hidden visual instruction" not in json.dumps(visible_history)
        assert "visual-context.png" not in json.dumps(visible_history)

        sentinel = conversation_request("conversation-context-only")
        sentinel.payload.update(
            {
                "session_id": "vision-control-sentinel-test",
                "text": "",
                "context_text": "silent active poll",
                "context_attachments": [
                    attachment_payload(image, index=32, media_kind="image")
                ],
            }
        )
        sentinel_responder = CaptureResponder()
        runtime.handle(sentinel, sentinel_responder, threading.Event())

        assert sentinel_responder.failure is None
        assert captured[1]["text"] == "silent active poll"
        sentinel_history = runtime.conversation_history.list_messages(
            workspace_id="workspace-01",
            actor_id="person-01",
            session_id="vision-control-sentinel-test",
        )
        assert sentinel_history["messages"] == []
    finally:
        runtime.stop()


def test_conversation_routes_avatar_action_outside_text_tts_and_history(
    tmp_path: Path,
    monkeypatch,
) -> None:
    from core.llm_core.contracts import (
        ChatOutput,
        TextOutputItem,
        UsageInfo,
    )
    from core.llm_core.llm_manager import LLMManager
    from core.llm_core.remote_call.base import ProviderEvent, ProviderResult

    current_factory = LLMManager._create_adapter

    def create_action_adapter(self, channel):
        adapter = current_factory(self, channel)
        if channel.adapter != "test_placeholder":
            return adapter

        output_chunks = (
            "回答正文\n",
            '{"channel":"ai_',
            'avatar","action":"desktop_pet.wave"}\n',
            "尾声",
        )

        def execute(_request, progress=None, resume_state=None):
            del progress, resume_state
            return ProviderResult(
                data=ChatOutput(
                    items=[TextOutputItem(text=text) for text in output_chunks],
                    finish_reason="stop",
                    provider_response_id="avatar-output-gate",
                ).to_event_data(),
                usage=UsageInfo(input_tokens=1, output_tokens=4, total_tokens=5),
            )

        def stream(_request):
            for text in output_chunks:
                yield ProviderEvent(kind="delta", data={"text": text})
            yield ProviderEvent(
                kind="completed",
                usage=UsageInfo(input_tokens=1, output_tokens=4, total_tokens=5),
            )

        adapter.execute = execute
        adapter.stream = stream
        return adapter

    monkeypatch.setattr(LLMManager, "_create_adapter", create_action_adapter)
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    synthesized: list[str] = []
    runtime.application.framework_channel.settings.update({
        "expected_revision": 0, "group_require_trigger": True, "group_regex_triggers": [],
        "tts_reply_policy": "always_voice",
    })
    speech_output = roots.data_root / "artifacts" / "avatar-filter-reply.wav"
    speech_output.parent.mkdir(parents=True, exist_ok=True)
    speech_output.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")

    def synthesize(text, **_kwargs):
        synthesized.append(text)
        return MediaAsset(
            media_type="audio",
            filename=speech_output.name,
            sources=[
                MediaSource(
                    kind=MediaSourceType.LOCAL_PATH,
                    value=str(speech_output),
                    mime_type="audio/wav",
                )
            ],
        )

    try:
        assert runtime.application is not None
        monkeypatch.setattr(runtime.application.speech, "synthesize", synthesize)
        base_request = conversation_request("conversation-avatar-output-gate")
        request = SidecarRequest(
            request_id=base_request.request_id,
            operation=base_request.operation,
            trace=base_request.trace,
            max_output_bytes=base_request.max_output_bytes,
            payload={
                **base_request.payload,
                "speech_output": True,
                "speech_voice_id": "speaker-66",
                "activity_context": {
                    "projection": {
                        "surface": {
                            "surface_id": "desktop:personal",
                            "title": "Personal desktop",
                        },
                        "fields": [
                            {
                                "key": "ai_avatar.mode",
                                "value": {
                                    "type": "string",
                                    "value": "desktop_pet",
                                },
                            },
                            {
                                "key": "ai_avatar.control_profile",
                                "value": {
                                    "type": "string",
                                    "value": "desktop_pet.codex_v2",
                                },
                            },
                        ],
                    },
                    "authorized_objects": [],
                },
            },
        )
        responder = CaptureResponder()

        runtime.handle(
            request,
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert responder.failure is None
        visible_text = "".join(
            str(payload.get("text", ""))
            for event, payload in responder.events
            if event == "delta" and payload.get("kind") == "text"
        )
        assert visible_text == "回答正文\n尾声"
        action_events = [
            payload
            for event, payload in responder.events
            if event == "status" and payload.get("kind") == "ai_avatar_action"
        ]
        assert action_events == [
            {
                "kind": "ai_avatar_action",
                "text": ('{"channel":"ai_avatar","action":"desktop_pet.wave"}'),
            }
        ]
        assert synthesized == ["回答正文\n尾声"]
        assert runtime.conversation_history is not None
        history = runtime.conversation_history.list_messages(
            workspace_id="workspace-01",
            actor_id="person-01",
            session_id="session-01",
        )
        assistant = history["messages"][-1]
        assert assistant["role"] == "assistant"
        assert assistant["text"] == "回答正文\n尾声"
        assert "desktop_pet.wave" not in json.dumps(
            assistant,
            ensure_ascii=False,
        )
    finally:
        runtime.stop()


def test_conversation_uses_route_selected_in_embedded_frontend(
    tmp_path: Path,
    monkeypatch,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    try:
        assert runtime.application is not None
        assert runtime.adapter is not None
        assert runtime.frontend is not None
        runtime.application.save_llm_channel(
            {
                "original_channel_id": None,
                "channel_id": "selected_local",
                "provider_id": "local",
                "adapter": "test_placeholder",
                "enabled": True,
                "base_url": "",
                "api_key": "",
                "max_concurrent": 1,
                "headers": {},
                "options": {},
                "models": [
                    {
                        "model_id": "selected_chat",
                        "provider_model": "local-placeholder",
                        "operations": ["chat"],
                        "capabilities": ["tool_calling"],
                        "default_parameters": {},
                    }
                ],
            }
        )
        runtime.frontend.settings.update(
            channel_id="selected_local",
            model_id="selected_chat",
        )

        captured: dict[str, str] = {}
        submit_message = runtime.adapter.submit_message

        def capture_route(**kwargs):
            captured["channel_id"] = kwargs["channel_id"]
            captured["model_id"] = kwargs["model_id"]
            return submit_message(**kwargs)

        monkeypatch.setattr(runtime.adapter, "submit_message", capture_route)
        responder = CaptureResponder()
        runtime.handle(
            conversation_request("conversation-selected-route"),
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert responder.failure is None
        assert captured == {
            "channel_id": "selected_local",
            "model_id": "selected_chat",
        }
    finally:
        runtime.stop()


def test_conversation_cancellation_reaches_the_beichen_run(
    tmp_path: Path,
    monkeypatch,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    admitted: list[dict] = []
    monkeypatch.setattr(
        runtime.adapter, "submit_message", lambda **kwargs: admitted.append(kwargs)
    )
    try:
        responder = CaptureResponder()
        cancelled = threading.Event()
        cancelled.set()
        runtime.handle(
            conversation_request("conversation-cancel"),
            responder,  # type: ignore[arg-type]
            cancelled,
        )

        assert responder.failure == ("sidecar.request_cancelled", False)
        assert admitted == []
    finally:
        runtime.stop()


@pytest.mark.parametrize(
    ("outcome", "error_code", "retryable"),
    [
        ("timeout", "speech.inference_timed_out", True),
        ("disabled", "speech.stt_disabled", False),
        ("empty", "speech.transcription_empty", False),
        ("invalid", "speech.transcription_invalid", False),
        ("exception", "speech.transcription_failed", True),
        ("cancelled", "speech.inference_cancelled", False),
        ("partial", "speech.transcription_empty", False),
    ],
)
def test_conversation_stt_failure_uses_hint_and_preserves_valid_input(
    tmp_path: Path,
    monkeypatch,
    outcome: str,
    error_code: str,
    retryable: bool,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    try:
        assert runtime.application is not None
        assert runtime.adapter is not None
        voice = roots.data_root / "uploads" / "voice.wav"
        voice.parent.mkdir(parents=True, exist_ok=True)
        voice.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")
        request = conversation_request("conversation-stt-failure")
        request.payload.update(
            {
                "text": "" if outcome == "partial" else "supplemental text",
                "context_text": "Earlier task: inspect relationship writes.",
                "speech_input": True,
                "attachments": [
                    {
                        **attachment_payload(voice, index=9, media_kind="audio"),
                        "capture_origin": "desktop_microphone",
                    }
                ],
            }
        )

        if outcome == "partial":
            request.payload["attachments"].append(
                {
                    **attachment_payload(voice, index=10, media_kind="audio"),
                    "capture_origin": "desktop_microphone",
                }
            )
        transcription_calls = []
        cancelled = threading.Event()

        def fail_transcription(*args, **kwargs):
            del args, kwargs
            transcription_calls.append(outcome)
            if outcome == "empty" or (outcome == "partial" and len(transcription_calls) > 1):
                return "  "
            if outcome == "partial":
                return "recognized only the first attachment"
            if outcome == "invalid":
                return None
            if outcome == "exception":
                raise RuntimeError("provider crashed")
            if outcome == "cancelled":
                cancelled.set()
                return "late transcript"
            raise SpeechServiceError(error_code, retryable=retryable)

        monkeypatch.setattr(
            runtime.application.speech,
            "transcribe_file",
            fail_transcription,
        )
        captured: list[dict[str, object]] = []
        def capture_submit(**kwargs):
            captured.append(dict(kwargs))
            raise RuntimeError("stop after verified admission boundary")

        monkeypatch.setattr(runtime.adapter, "submit_message", capture_submit)
        responder = CaptureResponder()
        runtime.handle(
            request,
            responder,  # type: ignore[arg-type]
            cancelled,
        )

        assert responder.failure == ((error_code, retryable) if outcome == "cancelled" else ("beichen.conversation_submit_failed", True))
        assert responder.result is None
        if outcome == "cancelled":
            assert captured == []
        else:
            assert len(captured) == 1
            assert captured[0]["internal_hints"][0][0] == error_code
            assert captured[0]["attachments"] == []
            if outcome == "partial":
                assert "recognized only the first attachment" in captured[0]["text"]
            if outcome == "empty":
                assert "supplemental text" in captured[0]["text"]
        speech_progress = [
            payload
            for event, payload in responder.events
            if event == "status" and payload.get("item_id") == "speech-transcription"
        ]
        assert [item["status"] for item in speech_progress] == (["progress", "error"] if outcome == "cancelled" else ["progress", "warning"])
        assert not any(payload.get("phase") == "thinking" for _, payload in responder.events)
        assert runtime.conversation_history is not None
        history = runtime.conversation_history.list_messages(
            workspace_id="workspace-01",
            actor_id="person-01",
            session_id="session-01",
        )
        if outcome == "cancelled":
            assert history["messages"] == []
        assert runtime.yichen_bridge._active_parent is None
    finally:
        runtime.stop()


@pytest.mark.parametrize("tts_fails", [False, True])
def test_conversation_speech_progress_closes_and_submits_current_transcript(
    tmp_path: Path, monkeypatch, tts_fails: bool,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    try:
        voice = roots.data_root / "uploads" / "voice.wav"
        voice.parent.mkdir(parents=True, exist_ok=True)
        voice.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")
        request = conversation_request("conversation-stt-success")
        request.payload.update({
            "text": "", "speech_input": True, "speech_output": True,
            "context_text": "Background only.",
            "attachments": [{
                **attachment_payload(voice, index=9, media_kind="audio"),
                "capture_origin": "desktop_microphone",
            }],
        })
        monkeypatch.setattr(runtime.application.speech, "transcribe_file", lambda *a, **kw: "  你好。  ")
        output = roots.data_root / "artifacts" / "reply.wav"
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")

        def synthesize(*args, **kwargs):
            if tts_fails:
                raise SpeechServiceError("speech.inference_timed_out", retryable=True)
            return MediaAsset(
                media_type="audio", filename=output.name,
                sources=[MediaSource(
                    kind=MediaSourceType.LOCAL_PATH,
                    value=str(output), mime_type="audio/wav", temporary=True,
                )],
            )

        monkeypatch.setattr(runtime.application.speech, "synthesize", synthesize)
        captured = []
        submit = runtime.adapter.submit_message

        def capture_submit(**kwargs):
            captured.append(kwargs)
            return submit(**kwargs)

        monkeypatch.setattr(runtime.adapter, "submit_message", capture_submit)
        responder = CaptureResponder()
        runtime.handle(request, responder, threading.Event())
        assert responder.failure is None
        assert len(captured) == 1
        assert captured[0]["text"] == "Background only.\n\n你好。"
        assert captured[0]["input_modality"] == "voice"
        assert captured[0]["attachments"] == []
        statuses = [payload for event, payload in responder.events if event == "status"]
        speech_progress = [item for item in statuses if item.get("item_id") == "speech-transcription"]
        assert [item["status"] for item in speech_progress] == ["progress", "success"]
        assert speech_progress[-1]["text"] == "语音识别完成"
        assert statuses.index(speech_progress[-1]) < next(
            index for index, item in enumerate(statuses) if item.get("phase") == "thinking"
        )
        synthesis = [item for item in statuses if item.get("item_id") == "speech-synthesis"]
        assert [item["status"] for item in synthesis] == [
            "progress", "warning" if tts_fails else "success",
        ]
        assert synthesis[-1]["text"] == (
            "语音生成失败，文字回复不受影响" if tts_fails else "语音生成完成"
        )
        history = runtime.conversation_history.list_messages(
            workspace_id="workspace-01", actor_id="person-01", session_id="session-01",
        )["messages"]
        assert history[0]["text"] == "你好。"
        saved_progress = [item for item in history[-1]["progress"] if item["item_id"] == "speech-transcription"]
        assert len(saved_progress) == 1
        assert saved_progress[0]["state"] == "completed"
        assert saved_progress[0]["label"] == "语音识别完成"
        saved_synthesis = [item for item in history[-1]["progress"] if item["item_id"] == "speech-synthesis"]
        assert len(saved_synthesis) == 1
        assert saved_synthesis[0]["state"] == ("failed" if tts_fails else "completed")
        assert saved_synthesis[0]["label"] == synthesis[-1]["text"]
    finally:
        runtime.stop()


def test_conversation_payload_does_not_accept_route_or_unknown_fields(
    tmp_path: Path,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    runtime.start()
    try:
        request = conversation_request()
        request.payload["channel_id"] = "untrusted-route"
        responder = CaptureResponder()
        runtime.handle(
            request,
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert responder.failure == ("beichen.conversation_payload_invalid", False)
    finally:
        runtime.stop()


def test_frontend_embed_info_is_launch_scoped_and_contains_no_chat_route(
    tmp_path: Path,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    runtime.start()
    try:
        responder = CaptureResponder()
        runtime.handle(
            frontend_request(),
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )

        assert responder.failure is None
        assert responder.result is not None
        url = responder.result["url"]
        assert isinstance(url, str)
        assert url.startswith("http://127.0.0.1:")
        assert "/settings#access_token=" in url
        assert "/chat" not in url
    finally:
        runtime.stop()


def test_star_forge_jobs_channels_and_roles_stay_in_beichen_sidecar(
    tmp_path: Path,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    runtime.start()
    job_ref = {"job_id": "job-01", "step_id": "step-01"}
    try:
        submit = CaptureResponder()
        runtime.handle(
            llm_request(
                "llm.submit",
                {
                    **job_ref,
                    "channel_id": "local_test",
                    "model_id": "local_all",
                    "operation": "chat",
                    "input": {
                        "messages": [
                            {
                                "role": "user",
                                "content": [{"type": "text", "text": "hello"}],
                            }
                        ]
                    },
                    "parameters": {},
                },
            ),
            submit,  # type: ignore[arg-type]
            threading.Event(),
        )
        assert submit.failure is None
        assert submit.result is not None
        assert submit.result["job_id"] == "job-01"

        result: dict[str, object] | None = None
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            poll = CaptureResponder()
            runtime.handle(
                llm_request("llm.poll", job_ref),
                poll,  # type: ignore[arg-type]
                threading.Event(),
            )
            assert poll.failure is None
            assert poll.result is not None
            if poll.result["state"] != "pending":
                result = poll.result
                break
            time.sleep(0.01)

        assert result is not None
        assert result["state"] == "succeeded"
        output = result["output"]
        assert isinstance(output, dict)
        assert output["data"]["text"] == "local placeholder response"

        channels = CaptureResponder()
        runtime.handle(
            llm_request("llm.channels", {}),
            channels,  # type: ignore[arg-type]
            threading.Event(),
        )
        assert channels.failure is None
        assert channels.result is not None
        local = next(
            item
            for item in channels.result["channels"]
            if item["definition"]["channel_id"] == "local_test"
        )
        assert local["state"] == "idle"

        roles = CaptureResponder()
        runtime.handle(
            llm_request("llm.role_status", {}),
            roles,  # type: ignore[arg-type]
            threading.Event(),
        )
        assert roles.failure is None
        assert roles.result is not None
        assert roles.result["activity"]["state"] == "idle"
        assert roles.result["roles"]["stt"]["model_id"] == ("sensevoice_zh_int8")
    finally:
        runtime.stop()


def test_star_forge_llm_protocol_rejects_unknown_submit_fields(tmp_path: Path) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    runtime.start()
    try:
        responder = CaptureResponder()
        runtime.handle(
            llm_request(
                "llm.submit",
                {
                    "job_id": "job-01",
                    "step_id": "step-01",
                    "channel_id": "local_test",
                    "model_id": "local_all",
                    "operation": "chat",
                    "input": {},
                    "parameters": {},
                    "tools": [],
                },
            ),
            responder,  # type: ignore[arg-type]
            threading.Event(),
        )
        assert responder.failure == ("llm.submit_failed", True)
    finally:
        runtime.stop()


def test_star_forge_sidecar_routes_local_stt_and_tts_and_cancels_jobs(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    runtime = SidecarApplicationRuntime(roots)
    runtime.start()
    submitted: list[object] = []

    class PendingHandle:
        def __init__(self, task_id: str) -> None:
            self.llm_task_id = task_id
            self.done = False
            self.abandoned = False

        def abandon(self) -> bool:
            self.abandoned = True
            return True

    handles: list[PendingHandle] = []

    def capture_submit(request: object, *, run_id: str) -> PendingHandle:
        assert run_id.startswith("run_")
        submitted.append(request)
        handle = PendingHandle(f"speech-task-{len(handles) + 1}")
        handles.append(handle)
        return handle

    assert runtime.application is not None
    monkeypatch.setattr(runtime.application.llm_gateway, "submit", capture_submit)
    sample = tmp_path / "sample.wav"
    sample.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")
    cases = (
        (
            "tts",
            "vits_aishell3_zh_int8",
            "text_to_speech",
            {"text": "hello"},
            {"voice": "speaker-66", "audio_format": "wav"},
        ),
        (
            "stt",
            "sensevoice_zh_int8",
            "speech_to_text",
            {
                "media": {
                    "media_type": "audio",
                    "filename": sample.name,
                    "sources": [
                        {
                            "kind": "local_path",
                            "value": str(sample),
                            "mime_type": "audio/wav",
                        }
                    ],
                }
            },
            {},
        ),
    )
    try:
        for step_id, model_id, operation, input_payload, parameters in cases:
            submit = CaptureResponder()
            runtime.handle(
                llm_request(
                    "llm.submit",
                    {
                        "job_id": "speech-job",
                        "step_id": step_id,
                        "channel_id": "local_placeholder",
                        "model_id": model_id,
                        "operation": operation,
                        "input": input_payload,
                        "parameters": parameters,
                    },
                ),
                submit,  # type: ignore[arg-type]
                threading.Event(),
            )
            assert submit.failure is None

            cancel = CaptureResponder()
            runtime.handle(
                llm_request(
                    "llm.cancel",
                    {"job_id": "speech-job", "step_id": step_id},
                ),
                cancel,  # type: ignore[arg-type]
                threading.Event(),
            )
            assert cancel.failure is None
            assert cancel.result is not None
            assert cancel.result["state"] == "cancelled"

        assert [request.operation for request in submitted] == [
            Operation.TEXT_TO_SPEECH,
            Operation.SPEECH_TO_TEXT,
        ]
        assert all(
            request.route.channel_id == "local_placeholder" for request in submitted
        )
        assert all(
            request.stream is False and request.tools == [] for request in submitted
        )
        assert all(handle.abandoned for handle in handles)
    finally:
        runtime.stop()
