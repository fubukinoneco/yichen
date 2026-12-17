from base64 import b64decode
from dataclasses import replace
from hashlib import sha256
import time
from types import SimpleNamespace

import pytest

from core.beichen_hub import AgentRunner, JsonPersonaStateStore, PromptManager, ToolExecutionStatus
from core.beichen_hub.agent.messages import (
    consume_page_capture_model_messages, fresh_browser_capture_model_messages, page_capture_model_messages,
    pin_local_document_model_images, tool_results_to_messages,
)
from core.beichen_hub.capabilities.yichen_gateway import INVOKE_OPERATION, PREPARE_OPERATION
from core.beichen_hub.contracts.capability import LOCAL_DOCUMENT_CAPTURE_TOOL_ID
from core.beichen_hub.processor import RunContext
from core.beichen_hub.response_projector import project_tool_result_attachments
from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.llm_core import ChatMessage, ContentPart, LLMInput, LLMRequest, LLMRoute, Operation
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import MediaSettings

from .test_browser_capture_gateway_pipeline import CALL_ID, OWNER, SCOPE, WORKER_GENERATION, WORKSPACE, _png
from .test_capture_gateway_pipeline import _pipeline
from .test_native_media_qa023 import frozen_test_routes


_SCHEMA = {"type": "object", "properties": {"intent_id": {"type": "string"}, "observation_id": {"type": "string"}},
           "required": ["intent_id", "observation_id"], "additionalProperties": False}


@pytest.mark.parametrize("native_error", [None, "browser.document_commit_unconfirmed", "browser.document_scope_denied"])
def test_original_document_receipt_never_recaptures_or_commits(native_error):
    calls = []
    intent = "a" * 32

    def request(**fields):
        calls.append(fields)
        if native_error:
            raise SidecarHostGatewayError(native_error)
        return {"receipt": {"intent_id": intent, "status": "pending"}}

    def capture():
        pytest.fail("Original receipt lookup must not recapture the document")

    bridge = _SidecarYichenHostBridge(SimpleNamespace(request=request))
    bridge.begin("exact-parent")
    bridge.bind_run("exact-run", "exact-parent")
    bridge.release("exact-parent")
    bridge.begin("unrelated-active-parent")
    context = SimpleNamespace(run_id="exact-run", current_execution_id="original-execution", is_cancelled=lambda: False)

    expected = {"status": "unknown"} if native_error else {"status": "pending", "preview_intent_id": intent}
    assert bridge.present_local_document(context, capture) == expected
    assert calls == [{
        "parent_request_id": "exact-parent",
        "operation": "beichen.browser.document.offer_receipt",
        "payload": {"operation_id": sha256(b"beichen-local-document.v1:original-execution").hexdigest()[:32]},
        "timeout_seconds": 5.0,
    }]


def _case(tmp_path):
    root = tmp_path / "uploads"
    root.mkdir()
    path = root / f"att_{'a' * 32}-image-capture-fixture.png"
    data = _png()
    path.write_bytes(data)
    digest = sha256(data).hexdigest()
    args = {"intent_id": "c" * 32, "observation_id": "d" * 32}
    capture_id = sha256(CALL_ID.encode()).hexdigest()[:32]
    now = time.time_ns() // 1_000_000
    proof = {"artifact_ref": f"local-document-capture-{digest[:16]}-{capture_id}", "capture_id": capture_id,
             **args, "content_digest": digest, "size_bytes": len(data), "mime_type": "image/png",
             "captured_at_unix_ms": now, "expires_at_unix_ms": now + 60_000, "generation": WORKER_GENERATION}
    attachment = {"attachment_id": "att_" + "a" * 32, "media_type": "image", "filename": "local-document.png",
        "mime_type": "image/png", "size_bytes": len(data),
        "locators": [{"kind": "local_path", "value": str(path), "temporary": True}],
        "metadata": {**proof, "yichen_local_document_capture": True, "owner_person_id": OWNER, "workspace_id": WORKSPACE}}
    wire = {"call_id": CALL_ID, "tool_id": LOCAL_DOCUMENT_CAPTURE_TOOL_ID, "status": "succeeded",
            "output": {"artifact": proof, "_response_attachments": [attachment]}}
    return args, wire, path, data


def test_local_capture_promotes_only_to_one_bound_provider_wire_image(tmp_path):
    args, response, path, png = _case(tmp_path)
    with _pipeline(tmp_path, response, argument_schema=_SCHEMA, tool_arguments=args, tool_call_id=CALL_ID,
                   trusted_host_scope=SCOPE, bound_document=True) as (executor, catalog, context, call, bridge, recorder):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.status is ToolExecutionStatus.SUCCEEDED and result.capture_tool_id == LOCAL_DOCUMENT_CAPTURE_TOOL_ID
        assert bridge.bound_calls == [PREPARE_OPERATION, INVOKE_OPERATION]
        assert project_tool_result_attachments([result]) == []
        rendered = tool_results_to_messages([call], [result])[0].content[0].text
        assert "attachments" not in rendered and path.name not in rendered and "file:" not in rendered
        model_run = (str(result.run_id), 1)
        scope = (OWNER, WORKSPACE, WORKER_GENERATION)
        images = page_capture_model_messages([result, result], expected_owner_id=OWNER, expected_workspace_id=WORKSPACE,
            expected_generation=WORKER_GENERATION, browser_upload_root=path.parent, local_document_run=model_run)
        assert len(images) == 1
        assert not fresh_browser_capture_model_messages(images, capture_scope=scope, local_document_run=(model_run[0], 2))
        assert not fresh_browser_capture_model_messages(images, capture_scope=scope, local_document_run=("other-run", 1))
        assert not fresh_browser_capture_model_messages(images, capture_scope=None)
        assert not consume_page_capture_model_messages(images)

        posted = []

        def invoke(request, **_):
            posted.append(request)
            from core.beichen_hub.llm_gateway import LLMInvocationOutcome
            return SimpleNamespace(outcome=LLMInvocationOutcome.COMPLETED)

        runner = AgentRunner(prompt_manager=PromptManager(persona_store=JsonPersonaStateStore(tmp_path / "persona.json")),
            gateway=SimpleNamespace(invoke=invoke), capability_executor=executor, recorder=recorder,
            browser_capture_upload_root=path.parent)
        run = RunContext(run_state=SimpleNamespace(run_id=result.run_id), root_event=context.root_event,
            trigger_event=context.root_event, generation=1, _advance_phase=lambda *_: None, _publish=lambda *_: None,
            _is_cancelled=lambda: False)
        request = LLMRequest(route=LLMRoute(channel_id="chat", model_id="chat"), operation=Operation.CHAT,
            input=LLMInput(messages=[ChatMessage(role="user", content=[ContentPart(type="text", text="Inspect")]), *images]))
        runner._invoke_primary(context=run, request=request, invocation_id="inv_" + "e" * 32)
        denied, = posted
        assert "model_route_not_admitted" in denied.input.messages[-1].content[-1].text
        posted.clear()
        admitted, _ = frozen_test_routes(tmp_path, context.root_event)
        run = replace(run, model_snapshot=admitted.model_snapshot)
        runner._invoke_primary(context=run, request=request, invocation_id="inv_" + "f" * 32)
        assert len(posted) == 1 and len(posted[0].input.messages) == 2
        assert posted[0].metadata["beichen_allow_unadvertised_images"] is True
        source = posted[0].input.messages[-1].content[-1].media.sources[0]
        assert source.temporary is True and source.kind.value == "base64"
        # A replacement after final verification cannot affect the provider bytes.
        path.write_bytes(b"x" * len(png))
        artifacts = ArtifactManager(MediaSettings(allowed_local_roots=[str(path.parent)], artifact_dir=str(tmp_path / "artifacts")))
        assert b64decode(artifacts.to_data_uri(source).partition(",")[2]) == png
        assert not pin_local_document_model_images(images, capture_scope=scope, local_document_run=model_run,
                                                   upload_root=path.parent, model_max_bytes=1024 * 1024)


@pytest.mark.parametrize("fault", ["unbound", "no_scope", "wrong_run_generation", "wrong_observation", "mixed_marker"])
def test_local_capture_rejects_mismatched_native_evidence_before_model(tmp_path, fault):
    args, wire, _, _ = _case(tmp_path)
    if fault == "wrong_run_generation":
        wire["output"]["artifact"]["generation"] += 1
        wire["output"]["_response_attachments"][0]["metadata"]["generation"] += 1
    elif fault == "wrong_observation":
        args["observation_id"] = "f" * 32
    elif fault == "mixed_marker":
        wire["output"]["_response_attachments"][0]["metadata"]["yichen_browser_service"] = True
    with _pipeline(tmp_path, wire, argument_schema=_SCHEMA, tool_arguments=args, tool_call_id=CALL_ID,
                   trusted_host_scope=None if fault == "no_scope" else SCOPE, bound_document=fault != "unbound") as (
        executor, catalog, context, call, bridge, _,
    ):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        assert result.status is ToolExecutionStatus.FAILED and result.capture_tool_id is None
        assert not result.response_attachments
        if fault == "unbound":
            assert not bridge.bound_calls and not any(op == INVOKE_OPERATION for _, op, _ in bridge.calls)
