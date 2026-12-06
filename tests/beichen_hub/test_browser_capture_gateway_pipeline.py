from __future__ import annotations

import base64
import hashlib
import json
import os
import time
from contextlib import contextmanager
from copy import deepcopy
from io import BytesIO
from pathlib import Path

import pytest
from PIL import Image

from core.beichen_hub import AgentRunner, JsonPersonaStateStore, PromptManager, ToolExecutionResult, ToolExecutionStatus
from core.beichen_hub.agent.messages import (
    consume_page_capture_model_messages,
    fresh_browser_capture_model_messages,
    page_capture_model_messages,
    tool_results_to_messages,
)
from core.beichen_hub.agent.request_builder import build_agent_request
from core.beichen_hub.capabilities.yichen_gateway import (
    DESCRIBE_OPERATION, INVOKE_OPERATION, PREPARE_OPERATION, SEARCH_OPERATION,
)
from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN
from core.beichen_hub.response_projector import project_tool_result_attachments
from core.llm_core import ChatMessage, ContentPart, ToolCall
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import MediaSettings

from .test_capture_gateway_pipeline import _pipeline


CAPTURE = "browser.service.browser_capture"
OWNER = "a" * 64
WORKSPACE = "personal"
WORKER_GENERATION = 7
CALL_ID = "call_" + "b" * 32
NEXT_INVOCATION_ID = "inv_" + "c" * 32
ATTACHMENT_ID = "att_" + "d" * 32
ARGUMENTS = {
    "lease": {"lease_ref": "lease-fixture", "generation": 2},
    "page": {"page_ref": "page-fixture", "generation": 3},
    "area": {"kind": "viewport"},
}
SCOPE = {
    "owner_id": OWNER,
    "principal_id": "user-1",
    "workspace_id": WORKSPACE,
    "desktop_session_id": "session-1",
    "desktop_worker_generation": WORKER_GENERATION,
}


def _png():
    buffer = BytesIO()
    Image.new("RGB", (4, 3), "blue").save(buffer, "PNG")
    return buffer.getvalue()


@pytest.fixture(scope="module")
def capture_schema():
    manifest = json.loads(
        (Path(__file__).resolve().parents[2] / "tool_packages/browser.service/manifest.json")
        .read_text(encoding="utf-8")
    )
    package_id, name = CAPTURE.rsplit(".", 1)
    assert manifest["package_id"] == package_id
    return next(tool["argument_schema"] for tool in manifest["tools"] if tool["name"] == name)


def _capture(tmp_path, *, png=None, age_ms=0):
    root = tmp_path / OWNER / "uploads"
    root.mkdir(parents=True)
    path = root / f"{ATTACHMENT_ID}-image-capture-capture-{'1' * 32}.png"
    data = _png() if png is None else png
    path.write_bytes(data)
    digest = hashlib.sha256(data).hexdigest()
    produced_at = int(time.time() * 1_000) - age_ms
    url = "https://example.test/fixture%20page"
    operation = hashlib.sha256(CALL_ID.encode("ascii")).hexdigest()[:32]
    provenance = {
        "operation": operation,
        "page": deepcopy(ARGUMENTS["page"]),
        "document_generation": 5,
        "final_url": url,
        "document_digest": "e" * 64,
        "produced_at_unix_ms": produced_at,
    }
    reference_payload = json.dumps(["capture", digest, provenance], separators=(",", ":"))
    artifact_ref = "browser-artifact-" + hashlib.sha256(reference_payload.encode()).hexdigest()
    output = {
        "protocol_version": {"major": 0, "minor": 1},
        "trace": {"trace_id": "f" * 32, "span_id": "0000000000000001"},
        "command_id": CALL_ID,
        "outcome": {"status": "succeeded", "data": {
            "context": {
                "schema_version": 2,
                "disposition": "succeeded",
                "outcome_known": True,
                "receipt_ref": f"browser-receipt-{'8' * 32}",
                "artifact_refs": [artifact_ref],
            },
            "page": {
                "page": deepcopy(ARGUMENTS["page"]),
                "document_generation": 5,
                "current_url": url,
                "title": "Local fixture",
                "load_state": "ready",
                "ready": True,
                "access": {"authentication_state": "unknown", "site_policy_state": "allowed"},
                "updated_at_unix_ms": produced_at,
            },
            "visual_state": {
                "viewport": {"width_px": 2, "height_px": 2},
                "device_scale_milli": 1750,
                "zoom_percent": 100,
                "scroll_x_px": 0,
                "scroll_y_px": 12,
            },
            "image_size": {"width_px": 4, "height_px": 3},
            "artifact": {
                "artifact_ref": artifact_ref,
                "kind": "capture",
                "content_digest": digest,
                "byte_length": len(data),
                "provenance": provenance,
            },
        }},
        "idempotency": {"key": operation, "origin": "executed"},
        "_response_attachments": [{
            "attachment_id": ATTACHMENT_ID,
            "media_type": "image",
            "filename": f"browser-{artifact_ref}.png",
            "mime_type": "image/png",
            "size_bytes": len(data),
            "locators": [{"kind": "local_path", "value": str(path), "temporary": True}],
            "metadata": {
                "yichen_browser_service": True,
                "owner_person_id": OWNER,
                "workspace_id": WORKSPACE,
                "expires_at_unix_ms": produced_at + 300_000,
                "artifact_ref": artifact_ref,
                "content_digest": digest,
                "provenance": deepcopy(provenance),
            },
        }],
    }
    return {
        "call_id": CALL_ID,
        "tool_id": CAPTURE,
        "status": "succeeded",
        "output": output,
        "task_id": None,
        "confirmation": None,
        "error": None,
        "result_bytes": len(json.dumps(output, separators=(",", ":")).encode("utf-8")),
    }, path


@contextmanager
def _browser_pipeline(tmp_path, response, schema, *, args=None, scope=SCOPE, tool=CAPTURE):
    with _pipeline(
        tmp_path, response, invoked_tool_id=tool,
        argument_schema=schema, tool_arguments=deepcopy(ARGUMENTS if args is None else args),
        tool_call_id=CALL_ID, trusted_host_scope=scope,
    ) as (executor, catalog, context, call, bridge, recorder):
        result = executor.execute_ordered([call], catalog=catalog, context=context).results[0]
        yield result, call, context, executor, bridge, recorder


def _model_images(results, root, **overrides):
    return page_capture_model_messages(results, **{
        "expected_owner_id": OWNER,
        "expected_workspace_id": WORKSPACE,
        "expected_generation": WORKER_GENERATION,
        "browser_upload_root": root,
        **overrides,
    })


def test_native_capture_reaches_the_next_provider_request_once(tmp_path, capture_schema):
    response, path = _capture(tmp_path)
    if os.name == "nt":
        # The native registry serializes Windows canonical paths verbatim.
        response["output"]["_response_attachments"][0]["locators"][0]["value"] = "\\\\?\\" + str(path)
    with _browser_pipeline(tmp_path, response, capture_schema) as (result, call, context, executor, bridge, recorder):
        assert result.status == ToolExecutionStatus.SUCCEEDED
        assert result.capture_tool_id == CAPTURE
        assert [operation for _, operation, _ in bridge.calls] == [
            SEARCH_OPERATION, DESCRIBE_OPERATION, PREPARE_OPERATION, INVOKE_OPERATION,
        ]
        assert bridge.calls[2][2]["arguments"] == ARGUMENTS
        assert bridge.calls[2][2]["invocation_id"] == CALL_ID
        assert project_tool_result_attachments([result]) == []
        tool_message = tool_results_to_messages([call], [result])[0].content[0].text
        assert "_response_attachments" not in tool_message
        assert '"attachments"' not in tool_message
        assert ATTACHMENT_ID not in tool_message
        assert "data:image" not in tool_message
        assert path.name not in tool_message
        assert result.output["output"]["outcome"]["data"]["artifact"] == response["output"]["outcome"]["data"]["artifact"]
        assert len(_model_images([result, result], path.parent)) == 1

        prompt_manager = PromptManager(persona_store=JsonPersonaStateStore(tmp_path / "persona.json"))
        runner = AgentRunner(
            prompt_manager=prompt_manager, gateway=object(),
            capability_executor=executor, recorder=recorder,
            browser_capture_upload_root=path.parent,
        )
        event = context.root_event
        lease = runner.session_repository.acquire(
            run_id=context.run_id, root_event_id=event.event_id, generation=1,
        )
        try:
            assistant = ChatMessage(
                role="assistant",
                content=[ContentPart(type="text", text="Read the current viewport.")],
                tool_calls=[ToolCall(
                    call_id=call.provider_call_id, name=call.tool_name, arguments=call.arguments,
                )],
            )
            session = runner._append_tool_results(
                context, lease, lease.session.model_copy(update={"transcript": [assistant]}),
                [call], [result],
            )
            session = runner._prune_browser_capture_messages(
                context, lease, session.model_copy(update={"prior_history": [session.transcript[-1]]}),
            )
            assert not session.prior_history
            assembly = prompt_manager.assemble(
                root_event=event, trigger_event=event, run_id=context.run_id,
                invocation_id=NEXT_INVOCATION_ID,
                continuation_messages=session.transcript,
                persist_snapshot=False,
            )
            request = build_agent_request(root_event=event, run_id=context.run_id, assembly=assembly)
            images = [part.media for message in request.input.messages for part in message.content if part.type == "image"]
            assert len(images) == 1
            source = images[0].sources[0]
            assert source.temporary is True
            artifacts = ArtifactManager(MediaSettings(
                allowed_local_roots=[str(path.parent)], artifact_dir=str(tmp_path / "artifacts"),
            ))
            assert base64.b64decode(artifacts.to_data_uri(source).partition(",")[2]) == path.read_bytes()
            consumed = consume_page_capture_model_messages(session.transcript)
            assert all(part.type != "image" for message in consumed for part in message.content)
        finally:
            runner.session_repository.release(lease)


@pytest.mark.parametrize("failure", [
    "wrong_tool", "wrong_request", "wrong_call", "stale_page", "stale_document",
    "bad_visual_state", "wrong_idempotency", "command_extra", "unknown", "fake_marker",
    "mixed_marker", "wrong_owner", "wrong_workspace", "host_generation_claim", "expired",
    "oversized", "outer_attachment",
])
def test_gateway_rejects_unbound_capture_evidence(tmp_path, capture_schema, failure):
    response, path = _capture(tmp_path, age_ms=300_001 if failure == "expired" else 0)
    output = response["output"]
    data = output["outcome"]["data"]
    attachment = output["_response_attachments"][0]
    args = deepcopy(ARGUMENTS)
    tool = CAPTURE
    if failure == "wrong_tool":
        response["tool_id"] = "yichen.vision_control.capture"
    elif failure == "wrong_request":
        tool = response["tool_id"] = "browser.service.browser_observe"
    elif failure == "wrong_call":
        response["call_id"] = output["command_id"] = "call_" + "5" * 32
    elif failure == "stale_page":
        args["page"]["generation"] += 1
    elif failure == "stale_document":
        data["page"]["document_generation"] += 1
    elif failure == "bad_visual_state":
        data["visual_state"]["device_scale_milli"] = True
    elif failure == "wrong_idempotency":
        output["idempotency"]["key"] = "5" * 32
    elif failure == "command_extra":
        output["local_path"] = str(path)
    elif failure == "unknown":
        data["context"].update(disposition="outcome_unknown", outcome_known=False)
    elif failure == "fake_marker":
        attachment["metadata"] = {"yichen_browser_service": True}
    elif failure == "mixed_marker":
        attachment["metadata"]["yichen_screen_capture"] = False
    elif failure == "wrong_owner":
        attachment["metadata"]["owner_person_id"] = "f" * 64
    elif failure == "wrong_workspace":
        attachment["metadata"]["workspace_id"] = "another-workspace"
    elif failure == "host_generation_claim":
        attachment["metadata"]["desktop_worker_generation"] = WORKER_GENERATION
    elif failure == "oversized":
        data["artifact"]["byte_length"] = attachment["size_bytes"] = 8 * 1024 * 1024 + 1
    elif failure == "outer_attachment":
        response["_response_attachments"] = output["_response_attachments"]
    with _browser_pipeline(tmp_path, response, capture_schema, args=args, tool=tool) as (result, *_):
        assert result.status == ToolExecutionStatus.FAILED
        assert result.capture_tool_id is None
        assert result.response_attachments == []
        assert _model_images([result], path.parent) == []


@pytest.mark.parametrize("failure", [
    "wrong_png", "truncated_png", "digest", "size", "foreign_uploads", "wrong_staged_name", "model_limit",
])
def test_model_handoff_requires_actual_managed_png_bytes(tmp_path, capture_schema, failure):
    payload = {"wrong_png": b"not a PNG", "truncated_png": _png()[:38]}.get(failure)
    response, path = _capture(tmp_path, png=payload)
    output = response["output"]
    if failure == "size":
        output["outcome"]["data"]["image_size"]["height_px"] += 1
    if failure == "foreign_uploads":
        forged = tmp_path / "other-owner" / "uploads" / path.name
        forged.parent.mkdir(parents=True)
        forged.write_bytes(path.read_bytes())
        output["_response_attachments"][0]["locators"][0]["value"] = str(forged)
    if failure == "wrong_staged_name":
        unrelated = path.with_name("unrelated.png")
        unrelated.write_bytes(path.read_bytes())
        output["_response_attachments"][0]["locators"][0]["value"] = str(unrelated)
    with _browser_pipeline(tmp_path, response, capture_schema) as (result, *_):
        assert result.capture_tool_id == CAPTURE
        if failure == "digest":
            path.write_bytes(b"x" * path.stat().st_size)
        overrides = {"browser_model_max_bytes": path.stat().st_size - 1} if failure == "model_limit" else {}
        assert _model_images([result], path.parent, **overrides) == []
        assert project_tool_result_attachments([result]) == []


def test_capture_handoff_rechecks_scope_expiry_and_legacy_records(tmp_path, capture_schema):
    response, path = _capture(tmp_path)
    with _browser_pipeline(tmp_path, response, capture_schema) as (result, *_):
        payload = result.model_dump(mode="json")
        restored = ToolExecutionResult.model_validate(payload)
        assert _model_images([restored], path.parent)
        assert not _model_images([restored], path.parent, expected_owner_id="2" * 64)
        assert not _model_images([restored], path.parent, expected_workspace_id="other")
        assert not _model_images([restored], path.parent, expected_generation=WORKER_GENERATION + 1)
        expires = restored.response_attachments[0].metadata["expires_at_unix_ms"]
        assert not _model_images([restored], path.parent, now_unix_ms=expires)
        queued = _model_images([restored], path.parent)
        assert fresh_browser_capture_model_messages(
            queued, capture_scope=(OWNER, WORKSPACE, WORKER_GENERATION), now_unix_ms=expires - 1,
        ) == queued
        assert not fresh_browser_capture_model_messages(
            queued, capture_scope=(OWNER, WORKSPACE, WORKER_GENERATION), now_unix_ms=expires,
        )
        assert not fresh_browser_capture_model_messages(
            queued, capture_scope=(OWNER, WORKSPACE, WORKER_GENERATION + 1), now_unix_ms=expires - 1,
        )
        with pytest.raises(ValueError, match="capture tool binding"):
            ToolExecutionResult.model_validate({
                **payload, "output": {**payload["output"], "call_id": "call_" + "1" * 32},
            })
        payload.pop("capture_tool_id")
        assert not _model_images([ToolExecutionResult.model_validate(payload)], path.parent)


def test_unscoped_capture_retains_only_the_public_receipt(tmp_path, capture_schema):
    response, path = _capture(tmp_path)
    with _browser_pipeline(tmp_path, response, capture_schema, scope=None) as (result, *_):
        assert result.status == ToolExecutionStatus.SUCCEEDED
        assert result.capture_tool_id is None
        assert result.response_attachments == []
        assert "_response_attachments" not in result.output["output"]
        assert not _model_images([result], path.parent)


@pytest.mark.parametrize("exact_binding", [True, False])
def test_native_unknown_result_does_not_become_capture_success(tmp_path, capture_schema, exact_binding):
    receipt_ref = f"browser-receipt-{'8' * 32}"
    response = {
        "call_id": CALL_ID if exact_binding else "call_" + "9" * 32,
        "tool_id": CAPTURE, "status": "uncertain", "output": None,
        "error": {"code": "browser_service.outcome_unknown",
                  "safe_params": {"receipt_ref": receipt_ref, "outcome_known": False}},
    }
    with _browser_pipeline(tmp_path, response, capture_schema) as (result, _, _, _, bridge, _):
        expected = {
            "dependency_code": "browser_service.outcome_unknown",
            "operation_ref": hashlib.sha256(CALL_ID.encode()).hexdigest()[:32],
        }
        if exact_binding:
            expected["receipt_ref"] = receipt_ref
        assert result.status == ToolExecutionStatus.UNCERTAIN
        assert result.error_code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
        assert result.output == expected
        assert result.capture_tool_id is None
        assert result.response_attachments == []
        assert [operation for _, operation, _ in bridge.calls].count(INVOKE_OPERATION) == 1
