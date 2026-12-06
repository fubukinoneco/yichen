from __future__ import annotations

import hashlib
import json
from contextlib import contextmanager
from copy import deepcopy
from datetime import datetime, timedelta, timezone

import pytest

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
from core.beichen_hub.capture_evidence import VISION_CAPTURE_MODE_METADATA
from core.beichen_hub.capabilities.yichen_gateway import (
    DESCRIBE_OPERATION,
    INVOKE_OPERATION,
    PREPARE_OPERATION,
    SEARCH_OPERATION,
    YichenGatewayCapabilityProvider,
)
from core.beichen_hub.contracts import CapabilityInvocationTarget
from core.beichen_hub.contracts.capability import build_typed_invocation_projection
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
VISION_TOOL = "yichen.vision_control.capture"
NOW_UNIX_MS = 1_000_000


def _capture_response(tmp_path, tool_id=VISION_TOOL):
    path = tmp_path / "capture.png"
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + b"isolated-fixture-pixels" * 3)
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    marker = "yichen_page_capture" if tool_id == PAGE_TOOL else "yichen_vision_capture"
    artifact = {
        "artifact_ref": f"page-capture-{digest[:16]}-{'a' * 32}",
        "captured_view_id": "main-fixture" if tool_id == PAGE_TOOL else "vision-fixture",
        "captured_at_unix_ms": NOW_UNIX_MS - 1,
        "expires_at_unix_ms": NOW_UNIX_MS + 60_000,
        "mime_type": "image/png",
        "size_bytes": path.stat().st_size,
        "content_digest": digest,
        "generation": 7,
    }
    return {
        "tool_id": tool_id,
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
                    marker: True,
                    "mode_name": "full_control",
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


@pytest.mark.parametrize("tool_id", [PAGE_TOOL, VISION_TOOL])
def test_real_invoke_wrapper_separates_and_promotes_scoped_capture_once(tmp_path, tool_id):
    response = _capture_response(tmp_path, tool_id)
    with _pipeline(tmp_path, response) as (executor, catalog, context, call, bridge, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED
        assert result.capability_id == "beichen.yichen.invoke_tool"
        assert result.capture_tool_id == tool_id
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
        assert messages[0].content[1].media.metadata.get(VISION_CAPTURE_MODE_METADATA) == (
            "full_control" if tool_id == VISION_TOOL else None
        )
        assert consume_page_capture_model_messages(messages) == []
        tool_messages = tool_results_to_messages([call], [result])
        assert tool_messages[0].role == "tool"
        assert str(tmp_path) not in json.dumps(tool_messages[0].model_dump(mode="json"))
        previous_calls = len(bridge.calls)
        replay = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert replay == result
        assert len(bridge.calls) == previous_calls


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


@pytest.mark.parametrize("failure", ["wrong_tool", "mixed_marker", "receipt_mismatch", "root_attachments", "wrong_source"])
def test_capture_wrapper_rejects_forged_or_inconsistent_success_receipt(tmp_path, failure):
    response = _capture_response(tmp_path)
    attachment = response["output"]["_response_attachments"][0]
    if failure == "wrong_tool":
        response["tool_id"] = PAGE_TOOL
    elif failure == "mixed_marker":
        attachment["metadata"]["yichen_page_capture"] = True
    elif failure == "receipt_mismatch":
        attachment["metadata"]["content_digest"] = "0" * 64
    elif failure == "root_attachments":
        response["_response_attachments"] = response["output"]["_response_attachments"]
    else:
        response["output"]["artifact"]["captured_view_id"] = "main-not-a-vision-target"
        attachment["metadata"]["captured_view_id"] = "main-not-a-vision-target"
    with _pipeline(tmp_path, response, invoked_tool_id=VISION_TOOL) as (executor, catalog, context, call, _, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.FAILED
        assert result.capture_tool_id is None
        assert result.response_attachments == []
        assert _model_images([result]) == []


@pytest.mark.parametrize("status", ["failed", "denied", "cancelled"])
def test_non_success_host_capture_never_promotes_even_if_it_contains_pixels(tmp_path, status):
    response = _capture_response(tmp_path)
    response["status"] = status
    response["error"] = "vision_control.disabled"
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
        metadata.pop("yichen_vision_capture")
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
        assert result.capture_tool_id == VISION_TOOL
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
            assert reloaded.capture_tool_id == VISION_TOOL
            assert len(_model_images([reloaded])) == 1
        finally:
            database.stop()
        old_payload = result.model_dump(mode="json")
        old_payload.pop("capture_tool_id")
        legacy = ToolExecutionResult.model_validate(old_payload)
        assert legacy.capture_tool_id is None
        assert _model_images([legacy]) == []


@pytest.mark.parametrize(
    "update",
    [
        {"capture_tool_id": "yichen.agent_control.screen_capture"},
        {"capability_id": "yichen.agent_control.page_capture"},
        {"response_attachments": []},
        {"output": {"tool_id": PAGE_TOOL, "status": "succeeded"}},
    ],
)
def test_persisted_capture_binding_cannot_change_wrapper_or_inner_tool(tmp_path, update):
    response = _capture_response(tmp_path)
    with _pipeline(tmp_path, response) as (executor, catalog, context, call, _, _):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        with pytest.raises(ValueError):
            ToolExecutionResult.model_validate({**result.model_dump(mode="json"), **update})
