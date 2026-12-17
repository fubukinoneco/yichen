from __future__ import annotations

import hashlib
import json
import base64
import time
from contextlib import contextmanager, nullcontext
from copy import deepcopy
from datetime import datetime, timedelta, timezone
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest
from PIL import Image

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityExecutor,
    CapabilityInvocationGrant,
    CapabilityRegistry,
    JsonPersonaStateStore,
    LogicalWorkThreadRef,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionResult,
    ToolExecutionStatus,
    work_mode_scope_key,
)
from core.beichen_hub.agent.messages import (
    consume_page_capture_model_messages,
    page_capture_model_messages,
    tool_results_to_messages,
)
from core.beichen_hub.capabilities.yichen_gateway import (
    DESCRIBE_OPERATION,
    INVOKE_OPERATION,
    PREPARE_OPERATION,
    SEARCH_OPERATION,
    YichenGatewayCapabilityProvider,
)
from core.beichen_hub.contracts import CapabilityInvocationTarget
from core.beichen_hub.contracts.capability import build_typed_invocation_projection
from core.beichen_hub.response_projector import project_tool_result_attachments
from core.beichen_hub.state_store.config import RuntimeStateConfig
from core.beichen_hub.state_store.database import create_runtime_state_database
from core.beichen_hub.state_store.tool_execution_repository import SQLiteToolExecutionRepository
from core.beichen_hub.xingshi_graph.codec import PayloadCodec

from .runtime_factories import message_event
from .test_yichen_gateway_capabilities import (
    AllowPolicy,
    FakeBridge,
    INVOCATION_ID,
    RecordingExecutionRecorder,
    RUN_ID,
)


PAGE_TOOL = "yichen.agent_control.page_capture"
NOW_UNIX_MS = 1_000_000


def _capture_response(tmp_path, *, now=NOW_UNIX_MS, synthetic_png=None):
    path = tmp_path / "capture.png"
    if synthetic_png is None:
        with Image.new("RGB", (9, 5), (20, 110, 200)) as image:
            image.save(path, format="PNG")
    else:
        path.write_bytes(synthetic_png)
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    artifact = {
        "artifact_ref": f"page-capture-{digest[:16]}-{'a' * 32}",
        "captured_view_id": "main-fixture",
        "captured_at_unix_ms": now - 1,
        "expires_at_unix_ms": now + 60_000,
        "mime_type": "image/png",
        "size_bytes": path.stat().st_size,
        "content_digest": digest,
        "generation": 7,
    }
    return {
        "tool_id": PAGE_TOOL,
        "status": "succeeded",
        "output": {
            "artifact": artifact,
            "_response_attachments": [{
                "attachment_id": f"att_{digest[:32]}",
                "media_type": "image",
                "filename": "capture.png",
                "mime_type": "image/png",
                "size_bytes": path.stat().st_size,
                "locators": [{"kind": "local_path", "value": str(path), "temporary": True}],
                "metadata": {
                    "yichen_page_capture": True,
                    "owner_person_id": "owner-1",
                    "workspace_id": "workspace-1",
                    **{key: value for key, value in artifact.items() if key not in {"mime_type", "size_bytes"}},
                },
            }],
        },
    }


@contextmanager
def _pipeline(
    tmp_path, response, *, invoked_tool_id=None, argument_schema=None,
    tool_arguments=None, tool_call_id=None, trusted_host_scope=None, bound_document=False,
):
    if argument_schema is None:
        argument_schema = {"type": "object", "properties": {}, "additionalProperties": False}

    class CaptureBridge(FakeBridge):
        def request_local_document_tool(self, run_id, operation, payload):
            assert bound_document and run_id == RUN_ID and operation in (PREPARE_OPERATION, INVOKE_OPERATION)
            self.bound_calls.append(operation)
            return self.request(run_id, operation, payload)

        def request(self, run_id, operation, payload):
            result = super().request(run_id, operation, payload)
            if operation == DESCRIBE_OPERATION:
                result["definition"]["input_schema"] = deepcopy(argument_schema)
            if operation == INVOKE_OPERATION:
                return deepcopy(response)
            return result

    bridge = CaptureBridge("ready")
    bridge.bound_calls = []
    if not bound_document:
        bridge.request_local_document_tool = None
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(YichenGatewayCapabilityProvider(bridge),),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    recorder = RecordingExecutionRecorder()
    executor = CapabilityExecutor(registry=registry, recorder=recorder, policy=AllowPolicy())
    registry.start()
    executor.start()
    try:
        event = message_event("capture:isolated-pipeline")
        if trusted_host_scope is not None:
            event = event.model_copy(update={"source": event.source.model_copy(update={
                "metadata": {**event.source.metadata, "beichen_trusted_host_scope": trusted_host_scope},
            })})
        mode_scope = work_mode_scope_key(event)
        mode = persona.resolve_work_mode(mode_scope)
        catalog = registry.snapshot(mode, event.execution.control_mode)
        definition = next(item for item in catalog.capabilities if item.llm_name == "yichen_invoke_tool")
        tool_id = invoked_tool_id or response["tool_id"]
        target = CapabilityInvocationTarget(
            tool_id=tool_id,
            definition_hash="b" * 64,
            catalog_generation=1,
            catalog_hash="a" * 64,
            input_schema=argument_schema,
        )
        projection = build_typed_invocation_projection(definition=definition, targets=[target])
        assert projection is not None
        thread = LogicalWorkThreadRef()
        admitted_at = datetime.now(timezone.utc)
        grant = CapabilityInvocationGrant(
            grant_id="capd3_" + "d" * 32,
            definition_receipt_id="capd2_" + "e" * 32,
            capability_id=definition.capability_id,
            llm_name=definition.llm_name,
            definition_hash=definition.definition_hash,
            invocation_projection=projection,
            catalog_generation=catalog.generation,
            catalog_hash=catalog.catalog_hash,
            work_mode_id=mode.definition.mode_id,
            control_mode=event.execution.control_mode,
            run_id=RUN_ID,
            invocation_id=INVOCATION_ID,
            logical_work_thread_id=thread.thread_id,
            logical_work_thread_generation=thread.generation,
            provider_id=event.execution.model_route.channel_id,
            model_id=event.execution.model_route.model_id,
            model_generation=0,
            configuration_revision=0,
            issued_at=admitted_at - timedelta(seconds=1),
            expires_at=admitted_at + timedelta(minutes=5),
        )
        context = ToolExecutionContext(
            run_id=RUN_ID,
            invocation_id=INVOCATION_ID,
            event_id=event.event_id,
            source=event.source,
            actor=event.actor,
            session=event.session,
            control_mode=event.execution.control_mode,
            work_mode=mode,
            work_mode_scope_key=mode_scope,
            catalog_snapshot=catalog,
            reply_target=event.reply_target,
            cancellation_check=lambda: False,
            logical_work_thread=thread,
            execution_context=event.execution,
            root_event=event,
            trigger_event=event,
            invocation_grants={definition.llm_name: grant},
            provider_invocation_admitted_at=admitted_at,
        )
        call = ToolCallItem(
            **({"tool_call_id": tool_call_id} if tool_call_id is not None else {}),
            tool_name=definition.llm_name,
            provider_call_id="capture-provider-call",
            arguments={"call": {"tool_id": tool_id, "arguments": tool_arguments or {}}},
        )
        yield executor, catalog, context, call, bridge, recorder
    finally:
        executor.stop()
        registry.stop()


def _model_images(results):
    return page_capture_model_messages(
        results,
        expected_owner_id="owner-1",
        expected_workspace_id="workspace-1",
        expected_generation=7,
        now_unix_ms=NOW_UNIX_MS,
    )


def test_real_invoke_wrapper_separates_and_promotes_scoped_capture_once(tmp_path):
    response = _capture_response(tmp_path)
    with _pipeline(tmp_path, response) as (executor, catalog, context, call, bridge, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED
        assert result.capability_id == "beichen.yichen.invoke_tool"
        assert result.capture_tool_id == PAGE_TOOL
        assert len(result.response_attachments) == 1
        assert "_response_attachments" not in result.output
        assert "_response_attachments" not in result.output["output"]
        assert [operation for _, operation, _ in bridge.calls] == [
            SEARCH_OPERATION, DESCRIBE_OPERATION, PREPARE_OPERATION, INVOKE_OPERATION,
        ]
        messages = _model_images([result, result])
        assert len(messages) == 1
        assert [part.type for part in messages[0].content] == ["text", "image"]
        assert messages[0].content[1].media.sources[0].temporary is True
        assert consume_page_capture_model_messages(messages) == []
        tool_messages = tool_results_to_messages([call], [result])
        assert tool_messages[0].role == "tool"
        assert str(tmp_path) not in json.dumps(tool_messages[0].model_dump(mode="json"))
        previous_calls = len(bridge.calls)
        replay = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert replay == result
        assert len(bridge.calls) == previous_calls


def _computer_use_fixture(tmp_path, now=NOW_UNIX_MS, *, synthetic_png=None):
    call_id = "call_" + "b" * 32
    frame = "frame:" + "a" * 32
    scope = dict(owner_id="owner-1", principal_id="user-1", workspace_id="workspace-1",
                 desktop_session_id="session-1", desktop_worker_generation=7)
    response = _capture_response(tmp_path, now=now, synthetic_png=synthetic_png)
    response.update(tool_id="yichen.computer_use.capture", call_id=call_id)
    output = response["output"]
    attachment = output["_response_attachments"][0]
    metadata = attachment["metadata"]
    del metadata["yichen_page_capture"]
    metadata["yichen_computer_use_capture"] = True
    metadata["captured_view_id"] = output["artifact"]["captured_view_id"] = "cu-test"
    metadata["frame_ref"] = output["frame_ref"] = frame
    attachment["attachment_id"] = "att_" + frame[6:]
    return response, scope, call_id, frame


@pytest.mark.parametrize("defect", [None, "no_scope", "wrong_call", "wrong_frame", "watch_marker", "wrong_view", "wrong_bytes"])
def test_computer_use_capture_requires_its_own_scope_call_frame_and_pixels(tmp_path, defect):
    response, scope, call_id, frame = _computer_use_fixture(tmp_path)
    output = response["output"]
    attachment = output["_response_attachments"][0]
    metadata = attachment["metadata"]
    if defect == "wrong_call":
        response["call_id"] = "call_" + "d" * 32
    elif defect == "wrong_frame":
        metadata["frame_ref"] = "frame:" + "c" * 32
    elif defect == "watch_marker":
        metadata["yichen_vision_capture"] = True
    elif defect == "wrong_view":
        metadata["captured_view_id"] = output["artifact"]["captured_view_id"] = "vision-test"
    elif defect == "wrong_bytes":
        path = tmp_path / "capture.png"
        path.write_bytes(b"0" * path.stat().st_size)
    with _pipeline(tmp_path, response, tool_call_id=call_id,
                   trusted_host_scope=None if defect == "no_scope" else scope) as (executor, catalog, context, call, _, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        if defect not in (None, "wrong_bytes"):
            assert result.status == ToolExecutionStatus.FAILED
        else:
            assert result.status == ToolExecutionStatus.SUCCEEDED
            assert result.output["output"]["frame_ref"] == frame
        images = _model_images([result])
        assert len(images) == (1 if defect is None else 0)
        if images:
            assert images[0].content[1].media.asset_id == attachment["attachment_id"]


@pytest.mark.parametrize("defect", [None, "other_capture", "other_frame", "same_call", "same_frame",
                                    "bad_input_frame", "effect_claim", "extra_instruction"])
def test_cu_readback_is_only_evidence_of_a_new_bound_observation(tmp_path, defect):
    response, scope, call_id, frame = _computer_use_fixture(tmp_path)
    link = {
        "capture_call_id": call_id, "frame_ref": frame,
        "input_call_id": "call_" + "c" * 32, "input_frame_ref": "frame:" + "d" * 32,
        "application_effect_verified": False,
    }
    mutations = {
        "other_capture": {"capture_call_id": "call_" + "e" * 32},
        "other_frame": {"frame_ref": "frame:" + "e" * 32}, "same_call": {"input_call_id": call_id},
        "same_frame": {"input_frame_ref": frame}, "bad_input_frame": {"input_frame_ref": ""},
        "effect_claim": {"application_effect_verified": True}, "extra_instruction": {"prompt": "fixture"},
    }
    response["output"]["readback"] = {**link, **mutations.get(defect, {})}
    with _pipeline(tmp_path, response, tool_call_id=call_id,
                   trusted_host_scope=scope) as (executor, catalog, context, call, _, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        if defect is None:
            assert result.status == ToolExecutionStatus.SUCCEEDED
            assert result.output["output"]["readback"] == link
            assert len(_model_images([result])) == 1
        else:
            assert result.status == ToolExecutionStatus.FAILED
            assert not _model_images([result])


@pytest.mark.parametrize("case", ["primary", "caption", "no_image_flag", "changed", "cross_run", "cross_workspace",
                                  "expire_during_read"])
def test_isolated_beichen_cu_model_handoff(tmp_path, case):
    check_isolated_beichen_cu_model_handoff(tmp_path, case)


def check_isolated_beichen_cu_model_handoff(tmp_path, case, *, synthetic_png=None):
    from core.beichen_hub.agent.messages import fresh_browser_capture_model_messages
    from core.beichen_hub.processor import capture_run_model_scope
    from core.beichen_hub.prompting.vision_caption import ImageCaptionService
    from .test_native_media_qa023 import frozen_test_routes, invoke_primary
    from .test_vision_caption import _Gateway

    stage_ms = {}
    now = time.time_ns() // 1_000_000
    response, scope, call_id, _ = _computer_use_fixture(tmp_path, now, synthetic_png=synthetic_png)
    with _pipeline(tmp_path, response, tool_call_id=call_id, trusted_host_scope=scope) as (
        executor, catalog, context, call, _, _,
    ):
        start = time.perf_counter_ns()
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED
        messages = page_capture_model_messages([result], expected_owner_id="owner-1", expected_workspace_id="workspace-1",
                                              expected_generation=7, now_unix_ms=now)
        stage_ms["executor_and_image_handoff"] = (time.perf_counter_ns() - start) / 1e6
        assert len(messages) == 1
        assert not fresh_browser_capture_model_messages(messages, capture_scope=("owner-1", "workspace-1", 7),
                                                       local_document_run=(str(result.run_id), 1), now_unix_ms=now+60_000)
        event = context.root_event
        if case == "cross_workspace":
            event = event.model_copy(update={"source": event.source.model_copy(update={
                "metadata": {"beichen_trusted_host_scope": {**scope, "workspace_id": "other"}}})})
        run, _ = frozen_test_routes(tmp_path, event, capabilities=() if case == "no_image_flag" else {"vision_input"},
                                    vision=set() if case == "caption" else None,
                                    maximum=2_097_152)
        if case != "cross_run":
            run.run_state.run_id = result.run_id
        path = tmp_path / "capture.png"
        original = path.read_bytes()
        if case == "changed":
            with Image.new("RGB", (9, 5), (200, 110, 20)) as image:
                image.save(path, "PNG")
        gateway = _Gateway(text="fixture caption only")
        service = ImageCaptionService(role_settings=SimpleNamespace(), gateway=gateway)
        start = time.perf_counter_ns()
        with capture_run_model_scope(run):
            prepared = service.caption_user_message(messages[0], run_id=run.run_state.run_id, invocation_id="inv-cu")
        stage_ms["caption_route_local"] = (time.perf_counter_ns() - start) / 1e6
        clock = SimpleNamespace(time_ns=Mock(side_effect=[now * 1_000_000, (now + 60_000) * 1_000_000]))
        check_deadline = (patch("core.beichen_hub.prompting.model_media.time", clock)
                          if case == "expire_during_read" else nullcontext())
        with check_deadline:
            start = time.perf_counter_ns()
            chat = invoke_primary(run, [prepared]).input.messages[0]
            stage_ms["primary_route_local"] = (time.perf_counter_ns() - start) / 1e6
        assert len(gateway.calls) == int(case == "caption")
        if case in {"primary", "no_image_flag", "caption"}:
            request = gateway.calls[0][0].input.messages[0] if case == "caption" else chat
            image, = [part for part in request.content if part.type == "image"]
            source, = image.media.sources
            assert source.kind.value == "base64" and base64.b64decode(source.value, validate=True) == original
            if case == "caption":
                with Image.open(path) as image:
                    width, height = image.size
                assert any(f"{width}×{height}" in (part.text or "") for part in request.content)
                assert all(part.type == "text" for part in chat.content)
                assert "fixture caption only" in chat.content[-1].text
        else:
            assert all(part.type == "text" for part in chat.content)
            reason = {"changed": "computer_use_frame_changed"}.get(
                case, "computer_use_frame_expired_or_other_scope")
            assert reason in chat.content[-1].text
        return {
            "local_wall_ms": {key: round(value, 3) for key, value in stage_ms.items()},
            "local_recorded_requests": {"primary": 1, "caption": len(gateway.calls)},
        }


@pytest.mark.parametrize(
    ("field", "value"),
    [
        ("owner_person_id", "other-owner"),
        ("workspace_id", "other-workspace"),
        ("generation", 8),
        ("expires_at_unix_ms", NOW_UNIX_MS - 1),
        ("captured_at_unix_ms", NOW_UNIX_MS + 1),
    ],
)
def test_successful_capture_wrong_scope_or_expired_lease_never_becomes_model_image(tmp_path, field, value):
    response = _capture_response(tmp_path)
    attachment = response["output"]["_response_attachments"][0]
    attachment["metadata"][field] = value
    if field in response["output"]["artifact"]:
        response["output"]["artifact"][field] = value
    with _pipeline(tmp_path, response) as (executor, catalog, context, call, _, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED
        assert _model_images([result]) == []


@pytest.mark.parametrize("failure", ["wrong_tool", "mixed_marker", "receipt_mismatch", "root_attachments", "wrong_source",
                                     "frame_mismatch", "frame_format"])
def test_capture_wrapper_rejects_forged_or_inconsistent_success_receipt(tmp_path, failure):
    response = _capture_response(tmp_path)
    attachment = response["output"]["_response_attachments"][0]
    if failure == "wrong_tool":
        response["tool_id"] = "yichen.resource.read"
    elif failure == "mixed_marker":
        attachment["metadata"]["yichen_computer_use_capture"] = True
    elif failure == "receipt_mismatch":
        attachment["metadata"]["content_digest"] = "0" * 64
    elif failure == "root_attachments":
        response["_response_attachments"] = response["output"]["_response_attachments"]
    elif failure == "frame_mismatch":
        response["output"]["frame_ref"] = "frame:" + "1" * 32
        attachment["metadata"]["frame_ref"] = "frame:" + "2" * 32
    elif failure == "frame_format":
        attachment["metadata"]["frame_ref"] = response["output"]["frame_ref"] = "../not-a-frame"
    else:
        response["output"]["artifact"]["captured_view_id"] = "vision-not-a-page"
        attachment["metadata"]["captured_view_id"] = "vision-not-a-page"
    with _pipeline(tmp_path, response, invoked_tool_id=PAGE_TOOL) as (executor, catalog, context, call, _, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.FAILED
        assert result.capture_tool_id is None
        assert result.response_attachments == []
        assert _model_images([result]) == []


@pytest.mark.parametrize("status", ["failed", "denied", "cancelled"])
def test_non_success_host_capture_never_promotes_even_if_it_contains_pixels(tmp_path, status):
    response = _capture_response(tmp_path)
    response["status"] = status
    response["error"] = "page_capture.unavailable"
    with _pipeline(tmp_path, response) as (executor, catalog, context, call, _, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.capture_tool_id is None
        assert result.response_attachments == []
        assert result.output == response
        assert _model_images([result]) == []


@pytest.mark.parametrize("tool_id", ["yichen.resource.read", "yichen.agent_control.screen_capture"])
def test_other_host_tools_cannot_promote_markers_and_keep_their_output_shape(tmp_path, tool_id):
    response = _capture_response(tmp_path)
    response["tool_id"] = tool_id
    if tool_id.endswith("screen_capture"):
        metadata = response["output"]["_response_attachments"][0]["metadata"]
        metadata.pop("yichen_page_capture")
        metadata["yichen_screen_capture"] = True
    with _pipeline(tmp_path, response) as (executor, catalog, context, call, _, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.capture_tool_id is None
        assert result.response_attachments == []
        assert result.output == response
        assert _model_images([result]) == []


def test_capture_digest_checked_again_at_model_materialization(tmp_path):
    response = _capture_response(tmp_path)
    with _pipeline(tmp_path, response) as (executor, catalog, context, call, _, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.capture_tool_id == PAGE_TOOL
        assert _model_images([result])
        path = tmp_path / "capture.png"
        path.write_bytes(b"x" * path.stat().st_size)
        assert _model_images([result]) == []


def test_trusted_capture_binding_survives_sqlite_reload_and_legacy_result_is_safe(tmp_path):
    response = _capture_response(tmp_path)
    with _pipeline(tmp_path, response) as (executor, catalog, context, call, _, recorder):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        request = recorder.requests[0][0]
        database = create_runtime_state_database(RuntimeStateConfig(data_directory=str(tmp_path / "state")))
        database.start()
        try:
            repository = SQLiteToolExecutionRepository(database, PayloadCodec())
            repository.reserve(request)
            repository.complete(request, result)
        finally:
            database.stop()
        database.start()
        try:
            reloaded = SQLiteToolExecutionRepository(database, PayloadCodec()).lookup(request)
            assert reloaded == result
            assert reloaded.capture_tool_id == PAGE_TOOL
            assert len(_model_images([reloaded])) == 1
        finally:
            database.stop()
        old_payload = result.model_dump(mode="json")
        old_payload.pop("capture_tool_id")
        legacy = ToolExecutionResult.model_validate(old_payload)
        assert legacy.capture_tool_id is None
        assert _model_images([legacy]) == []
        assert project_tool_result_attachments([legacy]) == []

        old_payload["capture_tool_id"] = "yichen.vision_control.capture"
        old_payload["output"] = {**old_payload["output"], "tool_id": old_payload["capture_tool_id"]}
        retired = ToolExecutionResult.model_validate(old_payload)
        assert retired.output == old_payload["output"] and retired.capture_tool_id is None
        assert not retired.response_attachments and not _model_images([retired])


@pytest.mark.parametrize("tool_id", ["yichen.vision_control.capture", PAGE_TOOL])
def test_retired_vision_tool_cannot_lift_pixels_even_if_the_host_claims_success(tmp_path, tool_id):
    response = _capture_response(tmp_path)
    response["tool_id"] = tool_id
    metadata = response["output"]["_response_attachments"][0]["metadata"]
    metadata["yichen_vision_capture"] = True
    if tool_id != PAGE_TOOL:
        metadata.pop("yichen_page_capture")
    with _pipeline(tmp_path, response) as (executor, catalog, context, call, _, _):
        result, = executor.execute_ordered([call], catalog=catalog, context=context).results
        assert result.status == ToolExecutionStatus.FAILED
        assert result.capture_tool_id is None and not result.response_attachments
        assert not _model_images([result])
        assert str(tmp_path) not in tool_results_to_messages([call], [result])[0].content[0].text


@pytest.mark.parametrize("vision_enabled", [False, True])
def test_pending_retired_tool_image_is_not_reissued_to_either_model_role(tmp_path, vision_enabled):
    from types import SimpleNamespace

    from core.beichen_hub.agent.messages import fresh_browser_capture_model_messages
    from core.beichen_hub.capture_evidence import VISION_CAPTURE_MODE_METADATA
    from core.beichen_hub.processor import capture_run_model_scope
    from core.beichen_hub.prompting.vision_caption import ImageCaptionService
    from .test_native_media_qa023 import frozen_test_routes, invoke_primary
    from .test_vision_caption import _Gateway

    with _pipeline(tmp_path, _capture_response(tmp_path)) as (executor, catalog, context, call, _, _):
        result, = executor.execute_ordered([call], catalog=catalog, context=context).results
        message, = _model_images([result])
        notice, image = message.content

        def with_metadata(metadata):
            part = image.model_copy(update={"media": image.media.model_copy(update={"metadata": metadata})})
            return message.model_copy(update={"content": [notice, part]})

        observation = {VISION_CAPTURE_MODE_METADATA: "full_control"}
        retired = with_metadata({**image.media.metadata, **observation})
        manual = with_metadata(observation)
        assert fresh_browser_capture_model_messages([retired, manual], capture_scope=None) == [manual]

        run, _ = frozen_test_routes(tmp_path, context.root_event, vision=set() if vision_enabled else None)
        gateway = _Gateway()
        with capture_run_model_scope(run):
            projected = ImageCaptionService(role_settings=SimpleNamespace(), gateway=gateway).caption_user_message(
                retired, run_id=run.run_state.run_id, invocation_id="fixture",
            )
        assert not gateway.calls
        wire = invoke_primary(run, [retired, projected])
        assert all(part.type == "text" for msg in wire.input.messages for part in msg.content)
        assert "retired_vision_tool_capture" in json.dumps(wire.input.model_dump(mode="json"))


@pytest.mark.parametrize(
    "update",
    [
        {"capture_tool_id": "yichen.agent_control.screen_capture"},
        {"capability_id": "yichen.agent_control.page_capture"},
        {"response_attachments": []},
        {"output": {"tool_id": "yichen.vision_control.capture", "status": "succeeded"}},
    ],
)
def test_persisted_capture_binding_cannot_change_wrapper_or_inner_tool(tmp_path, update):
    response = _capture_response(tmp_path)
    with _pipeline(tmp_path, response) as (executor, catalog, context, call, _, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        with pytest.raises(ValueError):
            ToolExecutionResult.model_validate({**result.model_dump(mode="json"), **update})
