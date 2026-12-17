from __future__ import annotations

import base64
from dataclasses import replace
from hashlib import sha256
from io import BytesIO
import json
import os
from pathlib import Path
import threading
from types import SimpleNamespace
from xml.etree import ElementTree
from zipfile import ZipFile

import pytest
from PIL import Image

from core.beichen_hub import CompositeContextProvider, JsonPersonaStateStore, PromptManager, ToolCallItem
from core.beichen_hub.agent.messages import (
    compact_transcript, consume_page_capture_model_messages, tool_results_to_messages, transcript_size_bytes,
)
from core.beichen_hub.agent.request_builder import build_agent_request
from core.beichen_hub.capabilities.engineering.directory_access import EngineeringDirectoryAccess
from core.beichen_hub.capabilities.engineering.provider import EngineeringCapabilityProvider
from core.beichen_hub.capabilities.notes import NoteCapabilityProvider
from core.beichen_hub.capabilities.policy import AllowAllCapabilityPolicy
from core.beichen_hub.contracts import HubRunStatus, LogicalWorkThreadRef, ReplyTarget, new_invocation_id, new_run_id
from core.beichen_hub.conversation_history import DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
from core.beichen_hub.errors import HUB_AGENT_MODEL_FAILED, HubRuntimeError
from core.beichen_hub.multimedia_toolkit.cache import MaterialCache
from core.beichen_hub.note_input import NATIVE_NOTE_RANGE_BYTES, NATIVE_NOTE_SIGNATURE
from core.beichen_hub.processor import capture_run_model_scope
from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter
from core.beichen_hub.prompting.model_media import admitted_media_part
from core.beichen_hub.prompting.vision_caption import ImageCaptionService
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime, _SidecarYichenHostBridge, _validate_conversation_attachments
from core.llm_core import ChatMessage, ChatOutput, ContentPart, LLMRoute, Operation, ToolCall, ToolCallOutputItem
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import MediaSettings
from core.llm_core.remote_call.providers.openai.adapter import OpenAIAdapter

from .test_agent_runner import FakeGateway, build_runtime, wait_until
from .test_capability_executor import setup_executor
from .test_historical_attachments import OWNER, _native, _record, _register, _session, storage
from .test_native_media_qa023 import attachment_payload, frozen_test_routes, invoke_primary
from .test_sidecar_application import CaptureResponder, conversation_request, route_application
from .test_vision_caption import _Gateway, _RoleSettings, _context as vision_settings


_PUBLIC_FIXTURES = Path(__file__).resolve().parents[2] / ".validation/note-vendor-dualskill-20261210/public"


def _cached(root, path, index):
    payload = attachment_payload(path, index, "file", "application/octet-stream")
    payload[NATIVE_NOTE_SIGNATURE] = "b" * 64
    with pytest.raises(ValueError):
        _validate_conversation_attachments([payload], allowed_root=root)
    item, = _validate_conversation_attachments([payload], allowed_root=root, allow_native_note_signature=True)
    return item


def _bind_execution(tmp_path, provider, engineering, caller):
    policy = AllowAllCapabilityPolicy()
    engineering.resource_policy.bind(policy)
    deliver = [item for item in engineering.load() if item.definition.capability_id == "engineering.fs.deliver_file"]
    registry, executor, _, catalog, context = setup_executor(tmp_path, [*provider.load(), *deliver], policy=policy)
    context = replace(context, root_event=caller, trigger_event=caller, source=caller.source,
                      actor=caller.actor, session=caller.session, event_id=caller.event_id,
                      reply_target=caller.reply_target, logical_work_thread=LogicalWorkThreadRef(),
                      allow_legacy_model_without_invocation_grant=True)
    return registry, executor, catalog, context


def _provider(root, artifacts, historical):
    directory = EngineeringDirectoryAccess(lambda _: {
        "schema_version": 1, "local_core_approver": True, "actor_person_id": "PID_TEST",
        "governance_revision": 1, "read_allowed": True, "write_allowed": True,
    })
    engineering = EngineeringCapabilityProvider(project_root=str(root), workspace_root=str(root),
        artifact_root=str(artifacts), directory_access=directory)
    cache = MaterialCache(root / "private-note-page-cache")
    return NoteCapabilityProvider(engineering.resolver, engineering.resource_policy,
                                  historical_inputs=historical, page_cache=cache,
                                  response_artifact_root=artifacts), engineering


def _call(executor, catalog, context, name, arguments, *, index=0):
    invocation = new_invocation_id()
    call = ToolCallItem(tool_name=name, provider_call_id=f"call-note-{index}", arguments=arguments)
    result, = executor.execute_ordered(
        [call], catalog=catalog, context=replace(context, invocation_id=invocation),
    ).results
    return call, result, invocation


def test_native_note_old_selector_does_not_alias_newer_duplicate_or_other_chat(storage, tmp_path):
    root, state, history, reader = storage
    originals = reader()
    session, revision = _session(history)
    note_path = root / "suspected.sdocx"
    with ZipFile(note_path, "w") as archive:
        archive.writestr("ordinary.txt", "not a vendor note")
    note = _cached(root, note_path, 1)
    first = _native(session, "note-old", note)
    _register(state, first)
    _record(history, first, "user", note)
    caller = _native(session, "note-new")
    _record(history, caller, "user")
    other = _native("other-chat", "note-foreign")
    assert originals.native_note_input(note.attachment_id, caller=other) is None
    descriptor, = originals.describe(str(first.event_id), caller=caller)
    assert descriptor["read_kind"] == "note" and descriptor["read_capability_id"] == "beichen.notes.inspect"
    selected = originals.native_note_input(note.attachment_id, caller=caller)
    assert selected is not None and selected[0] == note and selected[1]()
    plain = CurrentContentAdapter(native_data_root=root).to_user_message(first)
    text = "\n".join(part.text or "" for part in plain.content)
    assert "local_note_tool" in text and "beichen.notes.inspect" in text
    assert str(note_path).replace("\\", "\\\\") not in text and NATIVE_NOTE_SIGNATURE not in text

    provider, engineering = _provider(root, root / "artifacts", originals)
    reads = []

    def read(_context, attachment, offset, length):
        reads.append((attachment.attachment_id, offset, length))
        assert attachment == note
        return note_path.read_bytes()[offset:offset + length]

    provider.bind_native_note_reader(read)
    registry, executor, catalog, context = _bind_execution(tmp_path, provider, engineering, caller)
    try:
        _, result, _ = _call(executor, catalog, context, "notes_inspect",
                             {"sources": [{"attachment_id": note.attachment_id}]})
        assert result.status.value == "succeeded", (result.error_code, result.error_message, result.output)
        assert result.output["inputs"][0]["kind"] == "unsupported"
        assert result.output["inputs"][0]["reason"] == "unsupported_format"
        assert reads == [(note.attachment_id, 0, note.size_bytes), (note.attachment_id, note.size_bytes, 0)]
        # A duplicate historical identifier invalidates selection instead of silently picking a newer file.
        duplicate = _native(session, "duplicate-note", note)
        _register(state, duplicate)
        _record(history, duplicate, "user", note)
        next_event = _native(session, "question-after-duplicate")
        _record(history, next_event, "user")
        assert originals.native_note_input(note.attachment_id, caller=next_event) is None
        history.mutate_native_session(source_workspace_id="source-workspace", actor_id=OWNER, operation="close",
            request={"mutation_id": "b" * 32, "session": {"authority": "native", "source_workspace_id": "source-workspace",
                "conversation_id": session}, "expected_revision": revision})
        assert not selected[1]()
    finally:
        executor.stop()
        registry.stop()
        provider.page_cache.close()


def test_native_borrowed_note_reads_chunks_and_rejects_a_stale_final_receipt(storage, tmp_path):
    root, _, history, reader = storage
    session, _ = _session(history)
    upload = root / "uploads" / "ordinary.zip"
    upload.parent.mkdir()
    with ZipFile(upload, "w") as archive:
        archive.writestr("ordinary.dat", b"X" * (10 * NATIVE_NOTE_RANGE_BYTES))
    payload = attachment_payload(upload, 3, "file", "application/zip")
    del payload["local_path"]
    payload["source_kind"] = "native_borrowed_file"
    size = payload["size_bytes"]
    note, = _validate_conversation_attachments([payload], allowed_root=root,
        describe_borrowed=lambda _: {"size_bytes": size, "path": str(upload)})
    caller = _native(session, "native-borrowed-work", note)
    _record(history, caller, "user", note)
    provider, engineering = _provider(root, root / "artifacts", reader())
    host_parent = caller.source.external_event_id
    reads, stale = [], False

    def desktop(**request):
        assert request["parent_request_id"] == host_parent
        args = request["payload"]
        assert set(args) == {"attachment_id", "transfer_id", "size_bytes", "offset", "length"}
        assert args["attachment_id"] == note.attachment_id and args["transfer_id"] == note.metadata["transfer_id"]
        assert args["size_bytes"] == size
        start, length = args["offset"], args["length"]
        reads.append((start, length))
        with upload.open("rb") as source:
            source.seek(start)
            chunk = source.read(length)
        return {"attachment_id": note.attachment_id, "offset": (start + 1 if stale and length == 0 else start),
                "bytes_base64": base64.b64encode(chunk).decode("ascii")}

    bridge = _SidecarYichenHostBridge(SimpleNamespace(request=desktop))
    provider.bind_native_note_reader(bridge.read_local_note_range)
    registry, executor, catalog, context = _bind_execution(tmp_path, provider, engineering, caller)
    bridge.begin(host_parent)
    bridge.bind_run(context.run_id, host_parent)
    try:
        source = {"sources": [{"attachment_id": note.attachment_id}]}
        _, direct, _ = _call(executor, catalog, context, "notes_inspect", {"sources": [{"path": str(upload)}]})
        assert direct.error_code == "note_attachment_reference_required" and not reads
        _, valid, _ = _call(executor, catalog, context, "notes_inspect", source)
        parts = [(start, min(size - start, NATIVE_NOTE_RANGE_BYTES)) for start in range(0, size, NATIVE_NOTE_RANGE_BYTES)]
        assert valid.status.value == "succeeded" and not valid.output["supported"]
        assert reads == [*parts, (size, 0)]
        stale = True
        _, closed, _ = _call(executor, catalog, context, "notes_inspect", source)
        assert closed.error_code == "note_attachment_unavailable" and not closed.model_attachments
        assert reads == [*parts, (size, 0)] * 2
        bridge.end(host_parent)
        _, no_parent, _ = _call(executor, catalog, context, "notes_inspect", source)
        assert no_parent.error_code == "note_attachment_unavailable" and reads == [*parts, (size, 0)] * 2
    finally:
        bridge.end(host_parent)
        executor.stop()
        registry.stop()
        provider.page_cache.close()


def test_note_page_admission_rejects_replaced_bytes_and_a_different_run(storage, tmp_path):
    root, _, history, reader = storage
    session, _ = _session(history)
    caller = _native(session, "look-at-selected-file")
    _record(history, caller, "user")
    source = root / "authorized-page.png"
    Image.new("RGB", (8, 12), (20, 80, 150)).save(source)
    provider, engineering = _provider(root, root / "artifacts", reader())
    registry, executor, catalog, context = _bind_execution(tmp_path, provider, engineering, caller)
    run, _ = frozen_test_routes(root, caller, capabilities={"vision_input"})
    run.run_state.run_id = context.run_id
    options = {"run": run, "route": LLMRoute(channel_id="chat", model_id="chat"), "operation": Operation.CHAT}
    try:
        call, result, _ = _call(executor, catalog, context, "notes_read_page", {"source": {"path": str(source)}, "page": 1})
        assert result.status.value == "succeeded", (result.error_code, result.error_message, result.output)
        assistant = ChatMessage(role="assistant", tool_calls=[
            ToolCall(call_id=call.provider_call_id, name=call.tool_name, arguments=call.arguments),
        ])
        batch = [assistant, *tool_results_to_messages([call], [result])]
        older = ChatMessage(role="user", content=[ContentPart(type="text", text="older context " * 400)])
        max_bytes = transcript_size_bytes(batch) + 250
        compacted = compact_transcript([older, *batch], max_tokens=max_bytes, max_bytes=max_bytes, target_ratio=0.5)
        assert compacted.removed_messages == 1 and compacted.messages[1:] == batch
        user = compacted.messages[-1]
        original, = [part for part in user.content if part.type == "image"]
        admitted, reason = admitted_media_part(original, run_id=context.run_id, **options)
        assert admitted is not None, reason
        delivered_png = base64.b64decode(admitted.media.sources[0].value, validate=True)
        assert sha256(delivered_png).hexdigest() == result.output["sha256"]
        assert admitted_media_part(original, run_id=new_run_id(), **options)[0] is None
        target = Path(result.model_attachments[0].attachment.locators[0].value)
        raw = target.read_bytes()
        target.write_bytes(raw[:-1] + bytes([raw[-1] ^ 1]))
        assert admitted_media_part(original, run_id=context.run_id, **options) == (None, "local_original_changed")
    finally:
        executor.stop()
        registry.stop()
        provider.page_cache.close()


def test_native_note_exports_reach_assistant_history_before_a_later_model_failure(storage, tmp_path):
    root, _, history, reader = storage
    session, _ = _session(history)
    caller = _native(session, "note-export-after-tool-calls")
    artifacts = root / "artifacts"
    provider, engineering = _provider(root, artifacts, reader())
    engineering.resource_policy.bind(AllowAllCapabilityPolicy())
    output = root / "清稿.docx"
    clean = {"title": "Clean notes", "blocks": [{"kind": "paragraph", "runs": [{"text": "Observed content"}]}],
             "output_path": str(output)}
    review = {"title": "Review", "format": "ycnote", "review_items": [
        {"kind": "unclear", "location": "Page 2", "text": "Question for review"},
    ]}

    class StopsAfterExport(FakeGateway):
        def invoke(self, request, **context):
            if self.requests:
                self.requests.append(request)
                raise HubRuntimeError(HUB_AGENT_MODEL_FAILED, "Scripted failure after the export receipts.")
            return super().invoke(request, **context)

    gateway = StopsAfterExport([ChatOutput(items=[
        ToolCallOutputItem(tool_call=ToolCall(call_id=f"note-{name}", name="notes_export", arguments=arguments))
        for name, arguments in (("clean", clean), ("review", review))
    ])])
    runtime, _, _, _, _ = build_runtime(tmp_path, [], registrations=provider.load(), gateway_override=gateway,
        primary_route_provider=lambda: {"enabled": True, "channel_id": "test", "model_id": "test-model"})
    request = conversation_request(caller.source.external_event_id)
    scope = caller.source.metadata["beichen_trusted_host_scope"]
    slot = DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
    request.payload.update(actor_id=OWNER, session_id=session, workspace_id=scope["workspace_id"],
                           history_workspace_id=slot, beichen_trusted_host_scope=scope)
    runtime.start()
    try:
        submitted = runtime.submit_event(caller)
        assert submitted.accepted
        wait_until(lambda: runtime.get_run(submitted.run_id).status == HubRunStatus.FAILED)
        tool_receipts = [json.loads(message.content[0].text) for message in gateway.requests[1].input.messages
                         if message.role == "tool"]
        assert [row["output"]["delivery"]["status"] for row in tool_receipts] == ["queued_for_delivery"] * 2
        original = output.read_bytes()
        output.write_bytes(b"independent local edit after export")

        # The native sidecar consumes the actual agent outbox. No desktop or provider is started.
        app = route_application(("test", "local_placeholder", set()))
        app.model_role_settings = SimpleNamespace(binding=lambda _: None, runnable_binding=lambda _: None)
        app.native_connector = SimpleNamespace(connector_id="native")
        app.runtime_state = SimpleNamespace(run_repository=SimpleNamespace(
            find_by_deduplication_key=lambda _: SimpleNamespace(native_response_closed_reason=None)))
        app.agent_runner = SimpleNamespace(config=SimpleNamespace(max_active_seconds=3))
        app.framework_channel = SimpleNamespace(settings=SimpleNamespace(load=lambda: SimpleNamespace(should_synthesize_reply=lambda _: False)))
        app.xingshi_graph = SimpleNamespace(trace_for_run=lambda *_args, **_kwargs: [])
        app.llm_core_runtime.artifacts = ArtifactManager(MediaSettings(allowed_local_roots=[str(artifacts)],
            artifact_dir=str(artifacts)), base_dir=root)
        app.runtime = runtime
        sidecar = object.__new__(SidecarApplicationRuntime)
        sidecar.application, sidecar.conversation_history, sidecar.yichen_bridge = app, history, None
        sidecar._native_owner_person_id = OWNER
        sidecar.adapter = SimpleNamespace(submit_message=lambda **_: {"accepted": True, "duplicate": False, "run_id": submitted.run_id})
        sidecar.roots = SimpleNamespace(data_root=root)
        responder = CaptureResponder()
        steps = sidecar._conversation_steps(request, responder, threading.Event())
        try:
            assert next(steps)["run_id"] == submitted.run_id
            for _ in range(5):
                try:
                    steps.send(responder)
                except StopIteration:
                    break
        finally:
            steps.close()
        assert responder.failure is not None and responder.result is None
        visible = [payload["attachment"] for event, payload in responder.events
                   if event == "delta" and payload["kind"] == "attachment"]
        assert [item["filename"] for item in visible] == ["清稿.docx", "笔记审阅单.ycnote"]
        for item, receipt in zip(visible, tool_receipts, strict=True):
            snapshot = Path(item["locators"][0]["value"])
            assert snapshot.parent == artifacts and receipt["attachments"][0]["available_to_requesting_channel"]
            assert str(snapshot) not in json.dumps(receipt)
            data = snapshot.read_bytes()
            assert (len(data), sha256(data).hexdigest()) == (receipt["output"]["size_bytes"], receipt["output"]["sha256"])
            if snapshot.suffix == ".docx":
                assert data == original
                with ZipFile(BytesIO(data)) as docx:
                    assert b"Observed content" in docx.read("word/document.xml")
            else:
                note = json.loads(data)
                assert note["format"] == "yichen-notebook" and "Question for review" in json.dumps(note)
        messages = history.list_messages(workspace_id=slot, actor_id=OWNER, session_id=session)["messages"]
        assistant = next(message for message in messages if message["role"] == "assistant")
        ids = [item["attachment_id"] for item in visible]
        assert [item["attachment_id"] for item in assistant["attachments"]] == ids
        assert [block["attachment_id"] for block in assistant["blocks"] if block["kind"] == "attachment"] == ids
        assert all("locators" not in item for item in assistant["attachments"])
    finally:
        runtime.stop()
        provider.page_cache.close()


def test_native_note_export_reports_table_fields_to_model_without_writing(storage, tmp_path):
    root, _, history, reader = storage
    session, _ = _session(history)
    provider, engineering = _provider(root, root / "artifacts", reader())
    caller = _native(session, "notes-invalid-table")
    registry, executor, catalog, context = _bind_execution(tmp_path, provider, engineering, caller)
    target = root / "invalid.docx"
    cell = {"runs": [{"text": "not-in-the-error"}]}
    rows = [[{**cell, "rowspan": 2}, cell], [cell]]
    try:
        for index, (extra, code, field) in enumerate((
            ({}, "note_table_header_span_invalid", "header_rows"),
            ({"header_rows": 2, "column_weights": [1]}, "note_table_shape_invalid", "column_weights"),
        )):
            args = {"title": "Header", "blocks": [{"kind": "table", "rows": rows, **extra}],
                    "output_path": str(target)}
            call, result, _ = _call(executor, catalog, context, "notes_export", args, index=index)
            assert result.error_code == code and not result.response_attachments
            message, = tool_results_to_messages([call], [result])
            error = json.loads(message.content[0].text)["error"]
            assert field in error and "rowspan" in error
            assert "not-in-the-error" not in error and str(target) not in error
            assert not target.exists()
    finally:
        executor.stop()
        registry.stop()
        provider.page_cache.close()


def test_native_note_export_keeps_saved_file_on_attachment_failure_and_does_not_route_elsewhere(storage, tmp_path):
    root, _, history, reader = storage
    session, _ = _session(history)
    caller = _native(session, "notes-save-without-attachment")
    provider, engineering = _provider(root, root / "unavailable-artifacts", reader())
    registry, executor, catalog, context = _bind_execution(tmp_path, provider, engineering, caller)
    args = {"title": "Saved without attachment", "review_items": [], "output_path": str(root / "saved.docx")}
    try:
        _, saved, _ = _call(executor, catalog, context, "notes_export", args)
        assert saved.status.value == "succeeded" and saved.output["status"] == "exported"
        assert saved.output["delivery"] == {"status": "not_queued", "code": "note_attachment_delivery_unavailable"}
        assert not saved.response_attachments
        assert sha256(Path(args["output_path"]).read_bytes()).hexdigest() == saved.output["sha256"]
        _, rejected, _ = _call(executor, catalog, context, "notes_export", args)
        assert rejected.error_code == "note_output_exists" and not rejected.response_attachments
        assert sha256(Path(args["output_path"]).read_bytes()).hexdigest() == saved.output["sha256"]

        provider.response_artifact_root = root / "artifacts"
        for target in (
            ReplyTarget(adapter="napcat", instance_id="outside", address={"session_id": session}),
            caller.reply_target.model_copy(update={"address": {"session_id": "other-native-chat"}}),
        ):
            _, other, _ = _call(executor, catalog, replace(context, reply_target=target), "notes_export",
                                {"title": "Do not attach outside the conversation", "review_items": []})
            assert other.status.value == "succeeded" and "delivery" not in other.output and not other.response_attachments
        assert not list(provider.response_artifact_root.iterdir())
    finally:
        executor.stop()
        registry.stop()
        provider.page_cache.close()


@pytest.mark.parametrize(("kind", "name", "digest", "page_count", "vision_enabled"), [
    pytest.param("huawei", "huawei-real.hinote", "e2b97eaac902997c0f3294abcbdd74190f62fb3c96760ff4ca5e85309c9e459e",
                 2, False, id="huawei-followup-main"),
    pytest.param("huawei", "huawei-real.hinote", "e2b97eaac902997c0f3294abcbdd74190f62fb3c96760ff4ca5e85309c9e459e",
                 2, True, id="huawei-followup-vision"),
    pytest.param("samsung", "02-shapes-and-dot-calibration.sdocx", "dd6580a0531cf1712ef6526f1b0d51c42adaeb0d11feacca5d23ba562239da82",
                 1, False, id="samsung-current-main"),
])
def test_native_vendor_note_model_transport_and_two_readable_deliveries(
    storage, tmp_path, kind, name, digest, page_count, vision_enabled,
):
    sample = _PUBLIC_FIXTURES / name
    if not sample.is_file():
        pytest.skip("pinned public vendor note sample is not available at the validation path")
    pytest.importorskip("pymupdf")
    pytest.importorskip("reportlab")
    pytest.importorskip("resvg_py")
    root, state, history, reader = storage
    raw = sample.read_bytes()
    assert sha256(raw).hexdigest() == digest
    note_path = root / name
    note_path.write_bytes(raw)
    note = _cached(root, note_path, 2)
    session, _ = _session(history)
    first = _native(session, "send-vendor-original", note)
    _register(state, first)
    _record(history, first, "user", note)
    caller = first
    if kind == "huawei":
        caller = _native(session, "organize-in-the-next-message")
        _record(history, caller, "user")
    provider, engineering = _provider(root, root / "artifacts", reader())
    reads = []
    host_parent = caller.source.external_event_id

    def desktop(**request):
        assert request["parent_request_id"] == host_parent
        assert request["operation"] == "beichen.local_attachment.read_note_range"
        payload = request["payload"]
        assert set(payload) == {"attachment_id", "transfer_id", "size_bytes", "offset", "length", "cached_signature"}
        assert payload["attachment_id"] == note.attachment_id and payload["transfer_id"] == note.metadata["transfer_id"]
        assert payload["size_bytes"] == len(raw) and payload["cached_signature"] == "b" * 64
        start, count = payload["offset"], payload["length"]
        reads.append((start, count))
        return {"attachment_id": note.attachment_id, "offset": start,
                "bytes_base64": base64.b64encode(raw[start:start + count]).decode("ascii")}

    bridge = _SidecarYichenHostBridge(SimpleNamespace(request=desktop))
    provider.bind_native_note_reader(bridge.read_local_note_range)
    registry, executor, catalog, context = _bind_execution(tmp_path, provider, engineering, caller)
    bridge.begin(host_parent)
    bridge.bind_run(context.run_id, host_parent)
    run, encoder = frozen_test_routes(root, caller, capabilities={"tool_calling", "vision_input"},
        vision={"vision_input"} if vision_enabled else None, maximum=16 * 1024 * 1024)
    run.run_state.run_id = context.run_id
    caption_gateway = _Gateway(text="Isolated fixture caption; not semantic transcription.")
    captioner = ImageCaptionService(role_settings=_RoleSettings(*vision_settings(vision_enabled=vision_enabled)),
                                    gateway=caption_gateway)
    manager = PromptManager(persona_store=JsonPersonaStateStore(tmp_path / "prompt.json"),
        context_retriever=CompositeContextProvider(), image_captioner=captioner.caption_user_message)
    transcript, evidence, captured = [], {}, {}

    def step(name, arguments):
        call, result, invocation = _call(executor, catalog, context, name, arguments, index=len(evidence))
        assert result.status.value == "succeeded", (result.error_code, result.error_message, result.output)
        evidence[call.provider_call_id] = {
            "tool": name, "status": result.status.value, "execution_id": result.execution_id, "output": result.output,
        }
        transcript.append(ChatMessage(role="assistant", tool_calls=[
            ToolCall(call_id=call.provider_call_id, name=name, arguments=arguments),
        ]))
        transcript.extend(tool_results_to_messages([call], [result]))
        return result, invocation

    def into_provider(invocation):
        with capture_run_model_scope(run):
            frozen = manager.freeze(root_event=caller, trigger_event=caller, run_id=context.run_id,
                                    invocation_id=invocation, continuation_messages=transcript)
        assembly = manager.assemble_frozen(frozen, persist_snapshot=False)
        route = LLMRoute(channel_id="chat", model_id="chat")
        prepared = build_agent_request(root_event=caller, run_id=context.run_id, assembly=assembly, model_route=route)
        request = invoke_primary(run, request=prepared, invocation_id=invocation)
        return request, [part for message in request.input.messages for part in message.content]

    try:
        source = {"attachment_id": note.attachment_id}
        inspect, _ = step("notes_inspect", {"sources": [source]})
        assert inspect.output["inputs"][0]["kind"] == kind
        conversion, _ = step("notes_convert", {"sources": [source]})
        assert conversion.output["page_count"] == page_count
        assert not conversion.response_attachments
        converted = {"path": conversion.output["output_path"]}
        assert reads == [(0, len(raw)), (len(raw), 0)] * 2
        page_requests = ([(1, None), (2, None), (2, [10, 20, 70, 60])] if page_count == 2 else [(1, None)])
        for index, (page, box) in enumerate(page_requests, start=1):
            result, invocation = step("notes_read_page", {"source": converted, "page": page,
                                                         **({"box": box} if box else {})})
            assert not result.response_attachments and len(result.model_attachments) == 1
            private_path = result.model_attachments[0].attachment.locators[0].value
            receipt = result.output
            assert receipt["page"] == page and receipt["page_count"] == page_count and receipt["box"] == box
            request, parts = into_provider(invocation)
            if vision_enabled:
                assert all(part.type != "image" for part in parts)
                assert sum("Isolated fixture caption" in (part.text or "") for part in parts) == 1
                assert len(caption_gateway.calls) == index
                image_request, vision_run_id, parent = caption_gateway.calls[-1]
                assert (vision_run_id, parent, image_request.operation) == (context.run_id, invocation, Operation.IMAGE_UNDERSTANDING)
                selected = [part for message in image_request.input.messages for part in message.content if part.type == "image"]
            else:
                assert not caption_gateway.calls
                image_request = request
                selected = [part for part in parts if part.type == "image"]
            image, = selected
            wire = OpenAIAdapter._response_part(encoder, image)
            data = base64.b64decode(wire["image_url"].split(",", 1)[1], validate=True)
            assert sha256(data).hexdigest() == receipt["sha256"] and len(data) == receipt["size_bytes"]
            assert all(private_path not in (part.text or "") and "data:image/png;base64," not in (part.text or "")
                       for part in parts)
            with Image.open(BytesIO(data)) as bitmap:
                bitmap.load()
                assert bitmap.size == (receipt["width"], receipt["height"])
                assert len(bitmap.convert("RGB").getcolors(maxcolors=bitmap.width * bitmap.height)) > 1
            captured[f"page-step-{index}.png"] = data
            evidence[f"provider-image-{index}"] = {
                "request_id": image_request.request_id, "operation": image_request.operation.value,
                "route": image_request.route.model_id, "page": page, "box": box, "sha256": receipt["sha256"],
                "width": receipt["width"], "height": receipt["height"],
            }
            transcript = consume_page_capture_model_messages(transcript)
            _, after = into_provider(new_invocation_id())
            assert all(part.type != "image" for part in after) and len(caption_gateway.calls) == (index if vision_enabled else 0)
        assert reads == [(0, len(raw)), (len(raw), 0)] * 2, "pages must not restage the vendor original"
        if page_count == 2:
            with Image.open(BytesIO(captured["page-step-2.png"])) as full, Image.open(BytesIO(captured["page-step-3.png"])) as region:
                assert region.size != full.size and captured["page-step-2.png"] != captured["page-step-3.png"]

        def text(value):
            return [{"text": value}]
        final, _ = step("notes_export", {"title": "Isolated clean notes", "blocks": [
            {"kind": "heading", "level": 1, "runs": text("Scripted fixture, not model transcription")},
            {"kind": "table", "header_rows": 1, "rows": [
                [{"runs": text("Comparison"), "colspan": 2}],
                [{"runs": text("First cell"), "rowspan": 2}, {"runs": []}],
                [{"runs": text("Last cell")}],
            ]},
            {"kind": "paragraph", "runs": [{"text": "H"}, {"text": "2", "script": "subscript"}, {"text": "O"}]},
        ]})
        location = "Page 2 crop" if page_count == 2 else "Page 1"
        review, _ = step("notes_export", {"title": "Isolated review list", "review_items": [
            {"kind": "unclear", "location": location, "text": "Needs human review."},
        ]})
        ns = {"w": "http://schemas.openxmlformats.org/wordprocessingml/2006/main"}
        for export, filename, expected in ((final, "clean.docx", "final_notes"), (review, "review.docx", "review_checklist")):
            assert export.output["edition"] == expected and export.output["format"] == "docx"
            attachment, = export.response_attachments
            assert export.output["delivery"] == {"status": "queued_for_delivery"}
            assert attachment.filename == ("笔记清稿.docx" if expected == "final_notes" else "笔记审阅单.docx")
            data = Path(attachment.locators[0].value).read_bytes()
            assert sha256(data).hexdigest() == export.output["sha256"]
            with ZipFile(BytesIO(data)) as docx:
                assert docx.testzip() is None
                tree = ElementTree.fromstring(docx.read("word/document.xml"))
                assert not any(name.startswith("word/media/") for name in docx.namelist())
            if expected == "final_notes":
                assert all(tree.find(".//w:" + tag, ns) is not None
                           for tag in ("tbl", "tblHeader", "gridSpan", "vMerge", "vertAlign"))
            else:
                assert location in "".join(tree.itertext()) and "Needs human review." in "".join(tree.itertext())
            captured[filename] = data
        deliberate, _ = step("engineering_fs_deliver_file", {**converted, "filename": "mechanical.docx"})
        attachment, = deliberate.response_attachments
        assert deliberate.output["status"] == "queued_for_delivery" and attachment.filename == "mechanical.docx"
        captured["mechanical.docx"] = Path(attachment.locators[0].value).read_bytes()
        assert sha256(captured["mechanical.docx"]).hexdigest() == conversion.output["sha256"]
        assert sample.read_bytes() == raw and note_path.read_bytes() == raw
        if (output_dir := os.environ.get("YICHEN_ARTIFACT_EVIDENCE")) is not None:
            route = "vision" if vision_enabled else "main"
            evidence_root = Path(output_dir) / f"beichen-note-{kind}-{route}-route"
            evidence_root.mkdir(parents=True)
            for artifact_name, data in captured.items():
                (evidence_root / artifact_name).write_bytes(data)
            (evidence_root / "receipts.json").write_text(json.dumps({
                "input": {"kind": kind, "name": name, "sha256": digest, "size_bytes": len(raw),
                          "provenance": str(_PUBLIC_FIXTURES / "PROVENANCE.md")},
                "session": session, "run": context.run_id, "current_request": host_parent,
                "source_request": first.source.external_event_id,
                "provider_mode": "offline recording test double", "native_binary_rpc": "isolated boundary test double",
                "outputs_reopened": ["clean.docx", "review.docx"], "receipts": evidence,
            }, ensure_ascii=True, indent=2), encoding="utf-8")
    finally:
        bridge.end(host_parent)
        executor.stop()
        registry.stop()
        provider.page_cache.close()
