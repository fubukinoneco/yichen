from __future__ import annotations

import base64
import asyncio
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import queue
import threading
from contextlib import contextmanager
from io import BytesIO
from time import monotonic, monotonic_ns

import httpx
import pytest

from core.beichen_hub import furnace_private
from core.beichen_hub.furnace_assets import CachedAsset
from core.beichen_hub.furnace_private import CHECK_OPERATION, CHECK_PARENT, PREFIX, FurnaceError, FurnacePrivateOwner
from core.beichen_hub.llm_gateway import LLMCoreGateway
from core.beichen_hub.runtime_config import HubRuntimeConfig
from core.beichen_hub.sidecar_protocol import SidecarProtocolServer, SidecarRequest, _FrameWriter
from core.beichen_hub.speech import BeichenSpeechService
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import (
    ChannelConfig, ChannelsConfig, ErrorInfo, MediaAsset, Operation, VOLCENGINE_CODING_OPENAI_BASE_URL,
)
from core.llm_core.bundled_local_channel import COMPACT_REVIEW_MODEL_INSTRUCTIONS, REVIEW_MODEL_INSTRUCTIONS
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.base import ProviderAdapter, ProviderError, ProviderEvent, ProviderResult
from core.llm_core.remote_call.http_transport import HttpTransport, current_provider_request_budget
from core.llm_core.remote_call.providers.openai import adapter as openai_module
from core.llm_core.runtime import LLMCoreRuntime


_WAV = b"RIFF" + (37).to_bytes(4, "little") + b"WAVEfmt " + bytes(32) + b"\x00"
_MESSAGE = {"messages": [{"role": "user", "content": [{"type": "text", "text": "hello"}]}]}


class _Checkpoint:
    def __init__(self):
        self.checks = queue.Queue()
        self.allowed = True

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert parent_request_id == CHECK_PARENT and operation == CHECK_OPERATION
        assert timeout_seconds == 2.0 and payload.keys() == {"version", "binding", "snapshot_id", "attempt_id"}
        self.checks.put(payload)
        return {"allowed": self.allowed}


class _StubAdapter(ProviderAdapter):
    provider_id = "fake"

    def __init__(self, channel, runtime, artifacts, calls, release):
        super().__init__(channel, runtime, artifacts)
        self.calls, self.release = calls, release

    def execute(self, request, progress=None, resume_state=None):
        claim = self.channel.channel_id, request.operation, self.channel.base_url, self.channel.api_key
        self.calls.put(claim)
        operation = request.operation
        if operation in (Operation.CHAT, Operation.IMAGE_UNDERSTANDING):
            text = request.input.messages[-1].content[0].text
            if text.startswith("long-budget:"):
                budget = current_provider_request_budget()
                assert 1795 < budget.deadline - monotonic() <= 1800
                assert budget.owner_read_deadline and budget.owner_io_timeout == 15
            if text == "hold":
                assert self.release.wait(5)
            if text == "lost-transport":
                raise ProviderError(ErrorInfo(code="REMOTE-005", module="REMOTE", message="private raw provider body"))
            return ProviderResult(data={"text": text, "finish_reason": "stop"})
        if operation == Operation.EMBEDDING:
            return ProviderResult(data={"embeddings": [[0.5]], "provider_model": "provider-secret-model"})
        if operation == Operation.RERANK:
            return ProviderResult(data={"results": [{"index": 0, "relevance_score": 0.9}]})
        if operation == Operation.SPEECH_TO_TEXT:
            content, mime, _ = self.artifacts.read_bytes(request.input.media)
            assert (content, mime) == (_WAV, "audio/wav")
            return ProviderResult(data={"text": "transcribed"})
        if operation == Operation.TEXT_TO_SPEECH:
            target = self.artifacts.artifact_dir / "owner-only-output.wav"
            target.write_bytes(_WAV)
            self.artifacts.mark_temporary_output(target)
            artifact = MediaAsset(media_type="audio", sources=[{"kind": "local_path", "value": str(target),
                                                                "mime_type": "audio/wav", "temporary": True}])
        elif operation == Operation.IMAGE_GENERATION:
            artifact = MediaAsset(media_type="image", sources=[{"kind": "base64", "mime_type": "image/png",
                "value": base64.b64encode(b"\x89PNG\r\n\x1a\nbody").decode()}])
        else:
            artifact = MediaAsset(media_type="video", sources=[{"kind": "base64", "mime_type": "video/mp4",
                "value": base64.b64encode(b"\x00\x00\x00\x18ftypmp42").decode()}])
        return ProviderResult(artifacts=[artifact])

    def reconnect(self):
        raise AssertionError("one private attempt cannot reset the channel transport")

    def close(self):
        pass


_PROVIDER_OPERATIONS = set(Operation) - {Operation.OCR}


def _row(channel, *, model="m", endpoint="https://old.example/v1", api_key="old-key", operations=None):
    return ChannelConfig(channel_id=channel, provider_id="mock", adapter="openai", enabled=True,
                         base_url=endpoint, auth_kind="bearer", api_key=api_key,
                         models=[{"model_id": model, "provider_model": "private-model", "operations": operations or _PROVIDER_OPERATIONS,
                                  "capabilities": {"structured_output", "streaming", "vision_input", "tool_calling"}}])


def _setup(tmp_path, monkeypatch, channels, *, stub=True, worker_threads=1, process_observer=None, ocr_owner=None,
           read_model_roles=None):
    config_dir = tmp_path / "data" / "configuration" / "model"
    config_dir.mkdir(parents=True)
    config = ChannelsConfig(channels=channels)
    (config_dir / "channels.json").write_text(config.model_dump_json(), encoding="utf-8")
    outputs = tmp_path / "owned-output"
    (config_dir / "runtime.json").write_text(json.dumps({"worker_threads": worker_threads, "input_queue_size": 16,
        "output_queue_size": 0, "media": {"artifact_dir": str(outputs), "allowed_local_roots": [str(outputs)]}}), encoding="utf-8")
    (config_dir / "debug.json").write_text('{"console": false, "jsonl_path": null}', encoding="utf-8")
    calls, release = queue.Queue(), threading.Event()
    if stub:
        create = LLMManager._create_adapter
        monkeypatch.setattr(LLMManager, "_create_adapter", lambda manager, channel: (
            create(manager, channel) if channel.adapter == "furnace_ocr" else
            _StubAdapter(channel, manager.runtime_config, manager.artifacts, calls, release)
        ))
    core = LLMCoreRuntime(config_dir, channels_default_available=True, process_observer=process_observer, ocr_owner=ocr_owner)
    gateway = LLMCoreGateway(hub_config=HubRuntimeConfig(), core_runtime=core)
    gateway.start()
    checkpoint = _Checkpoint()
    owner = FurnacePrivateOwner(core, gateway, checkpoint, person=lambda: "person-id", ready=lambda: True,
                                catalog_ready=lambda: True, read_model_roles=read_model_roles)
    return owner, core, gateway, checkpoint, calls, release


def _mock_openai_wire(monkeypatch, handler):
    monkeypatch.setattr(openai_module, "HttpTransport", lambda **kwargs: HttpTransport(
        **kwargs, transport=httpx.MockTransport(handler)))


@pytest.fixture
def system(tmp_path, monkeypatch):
    owner, core, gateway, checkpoint, calls, release = _setup(tmp_path, monkeypatch, [_row("a"), _row("b")])
    try:
        yield owner, core, checkpoint, calls, release
    finally:
        release.set()
        owner.close()
        gateway.stop()


def _binding(scope, *, kind="task", epoch="epoch-1", furnace=3, workbench=2, parent=None):
    return {"person_id": "person-id", "identity_epoch": epoch, "furnace_generation": furnace,
            "workbench_generation": workbench, "scope": {"kind": kind, "id": scope, **({"parent_id": parent} if parent else {})}}


def _call(owner, bind, op, **body):
    return owner.dispatch(PREFIX + op, {"version": 1, "binding": bind, **body})


def _bind(owner, binding, *routes, revision=1, proof=None, review_deadline_ns=None):
    if proof is not None and review_deadline_ns is None:
        review_deadline_ns = monotonic_ns() + 55_000_000_000
    return _call(owner, binding, "bind", catalog_generation=revision,
                 routes=[{"channel_id": chan, "model_id": model, "operation": op} for chan, model, op in routes],
                 **({"review_proof": proof, "review_deadline_ns": review_deadline_ns} if proof is not None else {}))["snapshot_id"]


def _submit(owner, binding, snapshot, attempt, *, channel="a", model="m", operation=Operation.CHAT, inputs=_MESSAGE,
            timeout_ms=5000, **kwargs):
    return _call(owner, binding, "submit", snapshot_id=snapshot, attempt_id=attempt,
                 route={"channel_id": channel, "model_id": model}, operation=operation, input=inputs,
                 timeout_ms=timeout_ms, **kwargs)


def _finished(owner, binding, snapshot, attempt, *, physical=True):
    events, cursor = [], 0
    cutoff = monotonic() + 5
    while monotonic() < cutoff:
        result = _call(owner, binding, "read", snapshot_id=snapshot, attempt_id=attempt, cursor=cursor, wait_ms=100)
        events.extend(result["events"])
        cursor = result["next_cursor"]
        if result["terminal"] and (result["physical_done"] or not physical):
            return events, result
    raise AssertionError("attempt did not settle")


def _compact_review_inputs(proof):
    return {"messages": [{"role": "system", "content": [{"type": "text", "text": COMPACT_REVIEW_MODEL_INSTRUCTIONS}]},
             {"role": "user", "content": [{"type": "text", "text": json.dumps({**proof, "tool": "read-fixture",
                                "preview": {}, "owner_authorization": "within_owner_ceiling"})}]}]}


def test_approval_deadline_is_bound_to_the_exact_original_snapshot(system, monkeypatch):
    owner, _, checkpoint, calls, _ = system
    proof = {"approval_id": "1" * 32, "action_sha256": "a" * 64, "permission_revision": "b" * 64}
    binding = _binding(proof["approval_id"], kind="approval")
    route = "a", "m", Operation.CHAT
    now = monotonic_ns()
    cutoff = now + 30_000_000_000
    original = dict(catalog_generation=1, routes=[{"channel_id": "a", "model_id": "m", "operation": Operation.CHAT}],
                    review_proof=proof)
    with pytest.raises(FurnaceError, match="invalid_request"):
        _call(owner, binding, "bind", **original)
    for invalid in (True, 0, now + 120_000_000_000):
        with pytest.raises(FurnaceError, match="invalid_request"):
            _call(owner, binding, "bind", **original, review_deadline_ns=invalid)
    with pytest.raises(FurnaceError, match="deadline"):
        _call(owner, binding, "bind", **original, review_deadline_ns=now - 1)
    with pytest.raises(FurnaceError, match="invalid_request"):
        _call(owner, _binding("ordinary"), "bind", catalog_generation=1, routes=original["routes"],
              review_deadline_ns=cutoff)

    snapshot = _bind(owner, binding, route, proof=proof, review_deadline_ns=cutoff)
    original["review_deadline_ns"] = cutoff
    monkeypatch.setattr(furnace_private, "monotonic_ns", lambda: cutoff)
    assert _call(owner, binding, "bind", **original) == {"snapshot_id": snapshot}
    with pytest.raises(FurnaceError, match="deadline"):
        _submit(owner, binding, snapshot, "expired")
    changed = {**original, "review_deadline_ns": cutoff + 1_000_000_000}
    with pytest.raises(FurnaceError, match="idempotency_conflict"):
        _call(owner, binding, "bind", **changed)
    with pytest.raises(FurnaceError, match="idempotency_conflict"):
        _call(owner, binding, "release", abandoned_bind=changed)
    assert _call(owner, binding, "release", abandoned_bind=original) == {"released": True, "snapshot_id": snapshot}
    assert calls.empty() and checkpoint.checks.empty()


def test_approval_checkpoint_cannot_authorize_after_bound_deadline(system, monkeypatch):
    owner, _, checkpoint, calls, _ = system
    proof = {"approval_id": "2" * 32, "action_sha256": "a" * 64, "permission_revision": "b" * 64}
    binding = _binding(proof["approval_id"], kind="approval")
    cutoff = monotonic_ns() + 4_000_000_000
    snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT), proof=proof, review_deadline_ns=cutoff)
    boundary = cutoff / 1_000_000_000
    clock = [boundary - 0.5]
    monkeypatch.setattr(furnace_private, "monotonic", lambda: clock[0])
    received = []

    def answer_at_deadline(*, timeout_seconds, **_kwargs):
        received.append(timeout_seconds)
        clock[0] = boundary
        return {"allowed": True}

    monkeypatch.setattr(checkpoint, "request", answer_at_deadline)
    _submit(owner, binding, snapshot, "crosses-cutoff", inputs=_compact_review_inputs(proof), timeout_ms=120_000)
    events, receipt = _finished(owner, binding, snapshot, "crosses-cutoff")
    attempt = owner._snapshots[snapshot].attempts["crosses-cutoff"]
    assert attempt.deadline == boundary and not attempt.may_dispatch
    assert received == [0.5]
    assert receipt["physical_done"] and events[-1]["error"]["code"] == "furnace.deadline"
    assert calls.empty()


def test_approval_cancel_at_deadline_preserves_unsettled_physical_outcome(system, monkeypatch):
    owner, _, _, calls, release = system
    proof = {"approval_id": "3" * 32, "action_sha256": "a" * 64, "permission_revision": "b" * 64}
    binding = _binding(proof["approval_id"], kind="approval")
    cutoff = monotonic_ns() + 15_000_000_000
    snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT), proof=proof, review_deadline_ns=cutoff)
    running = threading.Event()
    original_execute = _StubAdapter.execute

    def hold_after_dispatch(self, *args, **kwargs):
        assert current_provider_request_budget().deadline == cutoff / 1_000_000_000
        running.set()
        assert release.wait(5)
        return original_execute(self, *args, **kwargs)

    monkeypatch.setattr(_StubAdapter, "execute", hold_after_dispatch)
    try:
        _submit(owner, binding, snapshot, "in-flight", inputs=_compact_review_inputs(proof), timeout_ms=120_000)
        assert running.wait(2)
        with owner._condition:
            monkeypatch.setattr(furnace_private, "monotonic", lambda: cutoff / 1_000_000_000)
            assert _call(owner, binding, "cancel", snapshot_id=snapshot, attempt_id="in-flight") == {
                "cancel_requested": True, "physical_done": False}
        events, receipt = _finished(owner, binding, snapshot, "in-flight", physical=False)
        assert events[-1]["error"]["code"] == "furnace.result_unknown" and not receipt["physical_done"]
    finally:
        release.set()
    events, receipt = _finished(owner, binding, snapshot, "in-flight")
    assert events[-1]["error"]["code"] == "furnace.result_unknown" and receipt["physical_done"]
    assert calls.get(timeout=1)[:2] == ("a", Operation.CHAT)
    assert calls.empty()


def test_deadline_between_physical_start_and_event_read_is_not_known_non_dispatch(system, monkeypatch):
    owner, core, checkpoint, calls, release = system
    event_waiting, release_reader = threading.Event(), threading.Event()
    original = owner._receive

    def held_receive(snapshot, attempt, event):
        if event.event_type.value == "task.started":
            event_waiting.set()
            assert release_reader.wait(5)
        return original(snapshot, attempt, event)

    monkeypatch.setattr(owner, "_receive", held_receive)
    binding = _binding("deadline-race")
    snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))
    try:
        _call(owner, binding, "submit", snapshot_id=snapshot, attempt_id="once",
              route={"channel_id": "a", "model_id": "m"}, operation=Operation.CHAT,
              input={"messages": [{"role": "user", "content": [{"type": "text", "text": "hold"}]}]},
              timeout_ms=500)
        assert event_waiting.wait(2)
        assert calls.get(timeout=2)[0] == "a"
        events, receipt = _finished(owner, binding, snapshot, "once", physical=False)
        assert not receipt["physical_done"]
        assert "model_requests" not in receipt
        assert events[-1]["error"]["code"] == "furnace.result_unknown"
    finally:
        release.set()
        release_reader.set()
    assert _finished(owner, binding, snapshot, "once")[1]["physical_done"]


def _upload(owner, binding, snapshot, attempt, name, content, *, mime, kind):
    return _call(owner, binding, "asset", snapshot_id=snapshot, attempt_id=attempt, direction="upload", asset_id=name,
        offset=0, data_b64=base64.b64encode(content).decode(),
        header={"size": len(content), "sha256": hashlib.sha256(content).hexdigest(), "mime_type": mime, "media_type": kind})


@pytest.mark.parametrize("staged", [False, True], ids=["inline", "uploaded"])
def test_commentary_observation_keeps_the_same_private_boundary_for_both_submit_paths(system, monkeypatch, staged):
    owner, _, checkpoint, calls, _ = system
    original_execute = _StubAdapter.execute
    observed = []

    def execute(adapter, request, *args, **kwargs):
        observed.append(request.metadata.get("furnace_observe_commentary"))
        return original_execute(adapter, request, *args, **kwargs)

    def stream(adapter, request):
        yield ProviderEvent(kind="completed", data=execute(adapter, request).data)

    monkeypatch.setattr(_StubAdapter, "execute", execute)
    monkeypatch.setattr(_StubAdapter, "stream", stream)
    interactive = _binding("interactive-commentary", kind="interactive", parent="own-conversation")
    task = _binding("task-commentary")
    snapshots = {scope["scope"]["id"]: _bind(owner, scope, ("a", "m", Operation.CHAT),
        ("a", "m", Operation.IMAGE_UNDERSTANDING)) for scope in (interactive, task)}

    for index, (binding, operation, stream, commentary, allowed) in enumerate((
        (interactive, Operation.CHAT, True, True, True),
        (interactive, Operation.CHAT, False, True, False),
        (task, Operation.CHAT, True, True, False),
        (interactive, Operation.IMAGE_UNDERSTANDING, True, True, False),
        (interactive, Operation.CHAT, True, 1, False),
        (task, Operation.CHAT, False, False, True),
    )):
        snapshot = snapshots[binding["scope"]["id"]]
        attempt = f"observe-{index}"
        body = {"route": {"channel_id": "a", "model_id": "m"}, "operation": operation, "input": _MESSAGE,
                "timeout_ms": 5000, "stream": stream, "observe_commentary": commentary}
        if staged:
            request_asset_id = "request-" + "1" * 32
            assert _upload(owner, binding, snapshot, attempt, request_asset_id, json.dumps(body).encode(),
                           mime="application/json", kind="file")["eof"]
            body = {"request_asset_id": request_asset_id}
        if not allowed:
            with pytest.raises(FurnaceError, match="invalid_request"):
                _call(owner, binding, "submit", snapshot_id=snapshot, attempt_id=attempt, **body)
            assert checkpoint.checks.empty() and calls.empty()
            continue
        assert _call(owner, binding, "submit", snapshot_id=snapshot, attempt_id=attempt, **body)["state"] == "accepted"
        events, _ = _finished(owner, binding, snapshot, attempt)
        assert events[-1]["type"] == "task.completed"
        assert checkpoint.checks.get(timeout=1)["attempt_id"] == attempt
        assert calls.get(timeout=1)[:2] == ("a", Operation.CHAT)
    assert observed == [True, None]


def test_private_catalog_and_all_eight_operations_share_one_owner(system):
    owner, _, checkpoint, calls, _ = system
    catalog = _call(owner, _binding("model-catalog", kind="catalog"), "catalog")
    content = json.dumps(catalog)
    assert not any(value in content for value in ("https://", "old-key", "private-model"))
    assert set(catalog["channels"][0]["models"][0]["operations"]) == _PROVIDER_OPERATIONS
    binding = _binding("root-eight")
    snapshot = _bind(owner, binding, *(("a", "m", op) for op in _PROVIDER_OPERATIONS))
    assert _upload(owner, binding, snapshot, "unrelated-staged-audio", "asset", _WAV,
                   mime="audio/wav", kind="audio")["eof"]
    wav = {"asset_id": "authorized-audio", "media_type": "audio", "sources": []}
    inputs = {Operation.CHAT: _MESSAGE, Operation.IMAGE_UNDERSTANDING: _MESSAGE,
              Operation.EMBEDDING: {"texts": ["doc"]}, Operation.RERANK: {"query": "query", "documents": ["doc"]},
              Operation.IMAGE_GENERATION: {"prompt": "prompt"}, Operation.VIDEO_GENERATION: {"prompt": "prompt"},
              Operation.SPEECH_TO_TEXT: {"media": wav}, Operation.TEXT_TO_SPEECH: {"text": "speech"}}
    for op, data in inputs.items():
        if op == Operation.SPEECH_TO_TEXT:
            assert _upload(owner, binding, snapshot, op, "authorized-audio", _WAV, mime="audio/wav", kind="audio")["eof"]
        assert _submit(owner, binding, snapshot, op, operation=op, inputs=data)["state"] == "accepted"
        events, result = _finished(owner, binding, snapshot, op)
        assert [event["type"] for event in events] == ["task.started", "task.completed"]
        assert result["physical_done"] and checkpoint.checks.get(timeout=1)["attempt_id"] == op
        assert calls.get(timeout=1)[:2] == ("a", op)
        receipt = result["terminal_receipt"]
        for asset in events[-1].get("assets", []):
            with pytest.raises(FurnaceError, match="receipt_not_delivered"):
                _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id=op, terminal_receipt=receipt)
            assert "owner-only-output" not in json.dumps(asset)
            chunk = _call(owner, binding, "asset", snapshot_id=snapshot, attempt_id=op, direction="download",
                          asset_id=asset["asset_id"], offset=0)
            assert chunk["eof"] and hashlib.sha256(base64.b64decode(chunk["data_b64"])).hexdigest() == asset["sha256"]
        assert _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id=op, terminal_receipt=receipt) == {"acknowledged": True}
        assert _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id=op, terminal_receipt=receipt) == {"acknowledged": True}


def test_atomic_duplicate_and_exact_binding_and_checkpoint(system):
    owner, _, checkpoint, calls, _ = system
    binding = _binding("root-1")
    snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))
    with ThreadPoolExecutor(max_workers=8) as workers:
        replies = list(workers.map(lambda _: _submit(owner, binding, snapshot, "same-attempt"), range(16)))
    assert all(reply == replies[0] for reply in replies)
    events, _ = _finished(owner, binding, snapshot, "same-attempt")
    assert len(events) == 2 and calls.qsize() == checkpoint.checks.qsize() == 1
    assert _finished(owner, binding, snapshot, "same-attempt")[0] == events
    with pytest.raises(FurnaceError, match="idempotency_conflict"):
        _submit(owner, binding, snapshot, "same-attempt", inputs={"messages": [{"role": "user", "content": [{"type": "text", "text": "different"}]}]})
    for wrong in (_binding("other"), _binding("root-1", furnace=4), _binding("root-1", workbench=1)):
        with pytest.raises(FurnaceError):
            _call(owner, wrong, "read", snapshot_id=snapshot, attempt_id="same-attempt", cursor=0, wait_ms=0)
    checkpoint.allowed = False
    _submit(owner, binding, snapshot, "denied")
    failure, _ = _finished(owner, binding, snapshot, "denied")
    assert len(failure) == 1 and failure[0]["error"]["code"] == "furnace.authority_revoked"
    assert calls.qsize() == 1


def test_checkpoint_timeout_is_not_revocation_and_never_dispatches(system, monkeypatch):
    from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError

    owner, _, checkpoint, calls, _ = system
    binding = _binding("checkpoint-timeout")
    snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))

    def no_reply(**_):
        raise SidecarHostGatewayError("furnace.outcome_unknown")

    monkeypatch.setattr(checkpoint, "request", no_reply)
    _submit(owner, binding, snapshot, "not-dispatched")
    events, _ = _finished(owner, binding, snapshot, "not-dispatched")
    assert [event["type"] for event in events] == ["task.failed"]
    assert events[0]["error"]["code"] == "furnace.checkpoint_unavailable"
    assert calls.empty()


def test_lost_transport_is_not_a_known_failure_when_physical_slot_retires(system):
    owner, _, _, calls, _ = system
    binding = _binding("root-unknown")
    snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))
    lost = {"messages": [{"role": "user", "content": [{"type": "text", "text": "lost-transport"}]}]}
    first = _submit(owner, binding, snapshot, "original", inputs=lost)
    events, final = _finished(owner, binding, snapshot, "original")
    assert events[-1]["error"]["code"] == "furnace.result_unknown" and final["physical_done"]
    assert "private raw provider body" not in json.dumps(events)
    with pytest.raises(FurnaceError, match="receipt_not_delivered"):
        _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id="original", terminal_receipt=final["terminal_receipt"])
    assert _submit(owner, binding, snapshot, "original", inputs=lost) == first and calls.qsize() == 1


def test_http_stream_disconnect_is_unknown_without_replay_or_holding_the_finished_worker(tmp_path, monkeypatch):
    reading, disconnect, closed = threading.Event(), threading.Event(), threading.Event()
    sends, core_errors = [], []

    class InterruptedBody(httpx.SyncByteStream):
        def __iter__(self):
            yield b'data: {"id":"first","choices":[{"index":0,"delta":{"content":"partial"}}]}\n\n'
            reading.set()
            assert disconnect.wait(5)
            raise httpx.ReadError("private disconnect diagnostic")

        def close(self):
            closed.set()

    def wire(request):
        assert request.url.path == "/v1/chat/completions"
        payload = json.loads(request.content)
        sends.append(payload)
        if payload.get("stream"):
            return httpx.Response(200, stream=InterruptedBody())
        return httpx.Response(200, json={"id": "second", "choices": [{"finish_reason": "stop",
            "message": {"role": "assistant", "content": "fresh result"}}]})

    _mock_openai_wire(monkeypatch, wire)
    owner, core, gateway, _, _, _ = _setup(tmp_path, monkeypatch, [_row("a", operations={Operation.CHAT})], stub=False)
    receive = owner._receive

    def observe(snapshot, attempt, event):
        if event.error is not None:
            core_errors.append(event.error.code)
        receive(snapshot, attempt, event)

    monkeypatch.setattr(owner, "_receive", observe)
    binding = _binding("http-read-disconnect")
    try:
        snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))
        assert _submit(owner, binding, snapshot, "disconnect", stream=True)["state"] == "accepted"
        assert reading.wait(2)
        task_id = owner._snapshots[snapshot].attempts["disconnect"].task_id
        assert task_id is not None and core.task_active(task_id)
        assert not _call(owner, binding, "read", snapshot_id=snapshot, attempt_id="disconnect",
                         cursor=0, wait_ms=0)["physical_done"]
        assert _submit(owner, binding, snapshot, "following")["state"] == "accepted"
        assert len(sends) == 1 and not closed.is_set()
        disconnect.set()
        events, result = _finished(owner, binding, snapshot, "disconnect")
        assert core_errors == ["REMOTE-005"] and events[-1]["error"]["code"] == "furnace.result_unknown"
        assert closed.is_set() and result["physical_done"] and not core.task_active(task_id)
        assert events[-1]["usage"] is None and "private disconnect diagnostic" not in json.dumps(events)
        model_request, = result["model_requests"]["requests"]
        assert model_request["http_status"] == 200 and model_request["total_tokens"] is None
        with pytest.raises(FurnaceError, match="receipt_not_delivered"):
            _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id="disconnect", terminal_receipt=result["terminal_receipt"])
        assert _finished(owner, binding, snapshot, "following")[0][-1]["data"]["text"] == "fresh result"
        assert [bool(send.get("stream")) for send in sends] == [True, False]
    finally:
        disconnect.set()
        owner.close()
        gateway.stop()


def test_definition_edits_freeze_but_remove_recreate_closes_old_scope(system):
    owner, core, _, calls, _ = system
    first = _binding("before-edit")
    old = _bind(owner, first, ("a", "m", Operation.CHAT))
    store = core.config_store
    newer = _row("a", endpoint="https://new.example/v1", api_key="new-key").model_copy(update={"headers": {"X-Opt": "new"}})
    changed = store.update_channel("a", newer)
    second = _binding("after-edit")
    current = _bind(owner, second, ("a", "m", Operation.CHAT), revision=changed.catalog_revision)
    for binding, snapshot, endpoint, key in ((first, old, "https://old.example/v1", "old-key"),
                                              (second, current, "https://new.example/v1", "new-key")):
        _submit(owner, binding, snapshot, "job")
        assert _finished(owner, binding, snapshot, "job")[0][-1]["type"] == "task.completed"
        assert calls.get(timeout=1)[2:] == (endpoint, key)
    store.delete_channel("a")
    store.add_channel(newer)
    core.refresh_channel_catalog()
    _submit(owner, first, old, "attempt-after-deletion")
    failure, _ = _finished(owner, first, old, "attempt-after-deletion")
    assert failure[-1]["error"]["code"] == "MANAGER-004" and calls.empty()


def test_cancel_preserves_physical_channel_permit_but_not_logical_wait(system):
    owner, _, _, calls, release = system
    binding = _binding("physical-slot")
    snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT), ("b", "m", Operation.CHAT))
    hold = {"messages": [{"role": "user", "content": [{"type": "text", "text": "hold"}]}]}
    _submit(owner, binding, snapshot, "one", inputs=hold)
    assert calls.get(timeout=1)[0] == "a"
    _submit(owner, binding, snapshot, "two")
    _submit(owner, binding, snapshot, "three", channel="b")
    assert _call(owner, binding, "cancel", snapshot_id=snapshot, attempt_id="one") == {
        "cancel_requested": True, "physical_done": False}
    gone, physical = _finished(owner, binding, snapshot, "one", physical=False)
    assert gone[-1]["error"]["code"] == "TASK-CANCELLED" and not physical["physical_done"]
    assert calls.get(timeout=1)[0] == "b" and calls.empty()
    release.set()
    assert calls.get(timeout=1)[0] == "a"
    assert _finished(owner, binding, snapshot, "one")[1]["physical_done"]
    assert _finished(owner, binding, snapshot, "two")[0][-1]["type"] == "task.completed"


@pytest.mark.parametrize(("busy_channel", "independent_channel"), [
    ("local_stt", "gpt_sovits_minimal"),
    ("gpt_sovits_minimal", "local_stt"),
    ("local_tts", "local_stt"),
])
def test_local_speech_admissions_are_fifo_across_native_and_workbench_scopes(
    tmp_path, monkeypatch, busy_channel, independent_channel,
):
    profiles = {channel.channel_id: channel for channel in ConfigStore().load_registered_channels().channels}
    channels = [profiles[channel_id] for channel_id in (busy_channel, independent_channel)]
    assert all(channel.max_concurrent == 1 for channel in channels)
    routes = {channel.channel_id: (channel.models[0].model_id, next(iter(channel.models[0].operations)))
              for channel in channels}
    admitted = queue.Queue()
    held = threading.Event()

    def observe(event):
        if event["stage"] == "request.enqueued":
            admitted.put((event["channel_id"], event["request_id"]))

    def execute(adapter, request, *_):
        channel = request.route.channel_id
        hold = channel == busy_channel and not held.is_set()
        if hold:
            held.set()
        adapter.calls.put((channel, request.request_id))
        if hold:
            assert adapter.release.wait(5)
        if request.operation == Operation.SPEECH_TO_TEXT:
            content, mime, _ = adapter.artifacts.read_bytes(request.input.media)
            assert (content, mime) == (_WAV, "audio/wav")
            return ProviderResult(data={"text": "transcribed"})
        return ProviderResult(artifacts=[MediaAsset(media_type="audio", sources=[{
            "kind": "base64", "mime_type": "audio/wav", "value": base64.b64encode(_WAV).decode(),
        }])])

    monkeypatch.setattr(_StubAdapter, "execute", execute)
    owner, core, gateway, checkpoint, started, release = _setup(
        tmp_path, monkeypatch, channels, worker_threads=2, process_observer=observe,
    )
    try:
        speech = BeichenSpeechService(gateway=gateway, runtime=core, data_root=core.artifacts.artifact_dir)
        recording = tmp_path / "recording.wav"
        recording.write_bytes(_WAV)

        def submit_voice(scope, window, channel_id):
            model_id, operation = routes[channel_id]
            binding = _binding(scope, kind="interactive", parent=window)
            snapshot = _bind(owner, binding, (channel_id, model_id, operation))
            if operation == Operation.SPEECH_TO_TEXT:
                assert _upload(owner, binding, snapshot, scope, "recording", _WAV, mime="audio/wav", kind="audio")["eof"]
                inputs = {"media": {"asset_id": "recording", "media_type": "audio", "sources": []}}
            else:
                inputs = {"text": "synthesize"}
            receipt = _submit(owner, binding, snapshot, scope, channel=channel_id, model=model_id,
                              operation=operation, inputs=inputs)
            assert receipt["state"] == "accepted"
            return binding, snapshot, scope

        def invoke_native():
            model_id, operation = routes[busy_channel]
            options = {"channel_id": busy_channel, "model_id": model_id}
            if operation == Operation.SPEECH_TO_TEXT:
                assert speech.transcribe_file(recording, **options) == "transcribed"
            else:
                assert speech.synthesize("synthesize", **options).media_type == "audio"

        first = submit_voice("first", "conversation-one", busy_channel)
        assert started.get(timeout=2) == admitted.get(timeout=2)
        with ThreadPoolExecutor(max_workers=1) as worker:
            try:
                native = worker.submit(invoke_native)
                native_admission = admitted.get(timeout=2)
                last = submit_voice("last", "conversation-two", busy_channel)
                last_admission = admitted.get(timeout=2)
                independent = submit_voice("independent", "conversation-two", independent_channel)
                assert started.get(timeout=2) == admitted.get(timeout=2)
                assert _finished(owner, *independent)[0][-1]["type"] == "task.completed"
                stats = core.queue_manager.stats(blocked_after_seconds=60)["channels"][busy_channel]
                assert (stats["running"], stats["queued"]) == (1, 2)
                assert not native.done() and started.empty()

                release.set()
                assert [started.get(timeout=2), started.get(timeout=2)] == [native_admission, last_admission]
                native.result(timeout=2)
                assert all(_finished(owner, *scope)[0][-1]["type"] == "task.completed" for scope in (first, last))
                assert [checkpoint.checks.get(timeout=2)["attempt_id"] for _ in range(3)] == [
                    "first", "independent", "last",
                ]
            finally:
                release.set()
    finally:
        release.set()
        owner.close()
        gateway.stop()


@pytest.mark.parametrize("instructions", [REVIEW_MODEL_INSTRUCTIONS, COMPACT_REVIEW_MODEL_INSTRUCTIONS])
def test_bundled_reviewer_requires_exact_approval_proof(tmp_path, monkeypatch, instructions):
    reviewer = "qwen3_5_0_8b_q8_0"
    row = ChannelConfig(channel_id="yichen_local", provider_id="yichen_local", adapter="llama_cpp", enabled=True,
                        base_url="local://llama.cpp", models=[{"model_id": reviewer, "provider_model": reviewer,
                            "operations": [Operation.CHAT], "capabilities": ["local", "structured_output"]}])
    owner, _, gateway, checkpoint, calls, _ = _setup(tmp_path, monkeypatch, [row])
    try:
        for kind in ("task", "interactive"):
            with pytest.raises(FurnaceError, match="route_unavailable"):
                _bind(owner, _binding(f"ordinary-{kind}", kind=kind), ("yichen_local", reviewer, Operation.CHAT))
        proof = {"approval_id": "1" * 32, "action_sha256": "a" * 64, "permission_revision": "b" * 64}
        binding = _binding(proof["approval_id"], kind="approval", parent="accepted-interactive")
        cutoff = monotonic_ns() + 30_000_000_000
        snapshot = _bind(owner, binding, ("yichen_local", reviewer, Operation.CHAT), proof=proof,
                         review_deadline_ns=cutoff)
        with pytest.raises(FurnaceError, match="authority_revoked"):
            _submit(owner, binding, snapshot, "review", channel="yichen_local", model=reviewer)
        assert calls.empty() and checkpoint.checks.empty()
        inputs = {"messages": [{"role": "system", "content": [{"type": "text", "text": instructions}]},
            {"role": "user", "content": [{"type": "text", "text": json.dumps({**proof, "tool": "tool-ref",
                                  "preview": {}, "owner_authorization": "within_owner_ceiling"})}]}]}
        _submit(owner, binding, snapshot, "review", channel="yichen_local", model=reviewer, timeout_ms=120_000,
                inputs=inputs, parameters={"response_format": "json_object", "provider_options": {"thinking": False}})
        events, terminal = _finished(owner, binding, snapshot, "review")
        assert events[-1]["type"] == "task.completed"
        assert checkpoint.checks.get(timeout=1)["binding"] == binding
        assert calls.get(timeout=1)[:2] == ("yichen_local", Operation.CHAT)
        with pytest.raises(FurnaceError, match="busy"):
            _submit(owner, binding, snapshot, "another-review", channel="yichen_local", model=reviewer, inputs=inputs)
        prior = "review"
        for attempt in ("second-review", "third-review"):
            _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id=prior, terminal_receipt=terminal["terminal_receipt"])
            _submit(owner, binding, snapshot, attempt, channel="yichen_local", model=reviewer, inputs=inputs, timeout_ms=120_000,
                    parameters={"response_format": "json_object", "provider_options": {"thinking": False}})
            _, terminal = _finished(owner, binding, snapshot, attempt)
            assert terminal["physical_done"] and checkpoint.checks.get(timeout=1)["attempt_id"] == attempt
            assert calls.get(timeout=1)[:2] == ("yichen_local", Operation.CHAT)
            prior = attempt
        _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id=prior, terminal_receipt=terminal["terminal_receipt"])
        with pytest.raises(FurnaceError, match="busy"):
            _submit(owner, binding, snapshot, "fourth-review", channel="yichen_local", model=reviewer, inputs=inputs)
        assert {item.deadline for item in owner._snapshots[snapshot].attempts.values()} == {cutoff / 1_000_000_000}
        assert calls.empty() and checkpoint.checks.empty()
    finally:
        owner.close()
        gateway.stop()


@pytest.mark.parametrize(("adapter", "base_url", "provider_model", "responses", "send_disabled"), [
    pytest.param("volcengine", VOLCENGINE_CODING_OPENAI_BASE_URL, "ark-code-latest", False, True, id="ark-coding-chat"),
    pytest.param("volcengine", VOLCENGINE_CODING_OPENAI_BASE_URL, "ark-code-latest", True, False, id="ark-coding-responses"),
    pytest.param("volcengine", VOLCENGINE_CODING_OPENAI_BASE_URL, "glm-5.3-flash", False, False, id="other-coding-model"),
    pytest.param("volcengine", "https://proxy.example/v1", "ark-code-latest", False, False, id="proxy-chat"),
    pytest.param("openai", "https://models.example/v1", "plain-chat", True, False, id="openai-responses"),
])
def test_external_reviewer_ignores_model_format_defaults_only_for_approval(
        tmp_path, monkeypatch, adapter, base_url, provider_model, responses, send_disabled):
    endpoint_base = "/api/coding/v3" if base_url == VOLCENGINE_CODING_OPENAI_BASE_URL else "/v1"
    endpoint = endpoint_base + ("/responses" if responses else "/chat/completions")
    format_key = "text" if responses else "response_format"
    limit_key = "max_output_tokens" if responses else "max_completion_tokens"
    default_format = {"format": {"type": "json_object"}} if responses else {"type": "json_object"}
    defaults = {format_key: default_format, limit_key: 77}
    if adapter == "volcengine":
        defaults["thinking"] = {"type": "enabled"}
    channel = ChannelConfig(channel_id="external", provider_id=adapter, adapter=adapter, enabled=True,
        base_url=base_url, auth_kind="bearer", api_key="test-key",
        options={"api_variant": "responses" if responses else "openai_chat_completions"},
        models=[{"model_id": "reviewer", "provider_model": provider_model, "operations": [Operation.CHAT],
                 "capabilities": [], "default_parameters": defaults}])
    sent = []
    response = '{"decision":"approve"}'

    async def wire(request):
        payload = json.loads(request.content)
        sent.append((request.url.path, payload))
        if not responses:
            return httpx.Response(200, json={"choices": [{"message": {"content": response}, "finish_reason": "stop"}]})
        return httpx.Response(200, json={"status": "completed", "output": [
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": response}]},
        ]})

    _mock_openai_wire(monkeypatch, wire)
    owner, _, gateway, checkpoint, _, _ = _setup(tmp_path, monkeypatch, [channel], stub=False)
    try:
        proof = {"approval_id": "1" * 32, "action_sha256": "a" * 64, "permission_revision": "b" * 64}
        binding = _binding(proof["approval_id"], kind="approval")
        route = "external", "reviewer", Operation.CHAT
        snapshot = _bind(owner, binding, route, proof=proof)
        inputs = {"messages": [{"role": "system", "content": [{"type": "text", "text": COMPACT_REVIEW_MODEL_INSTRUCTIONS}]},
            {"role": "user", "content": [{"type": "text", "text": json.dumps({**proof, "tool": "read-fixture",
                                  "preview": {}, "owner_authorization": "within_owner_ceiling"})}]}]}
        with pytest.raises(FurnaceError, match="authority_revoked"):
            _submit(owner, binding, snapshot, "review", channel="external", model="reviewer",
                    inputs=inputs, parameters={"response_format": "json_object"})
        assert not sent and checkpoint.checks.empty()
        parameters = {"provider_options": {"thinking": False}}
        _submit(owner, binding, snapshot, "review", channel="external", model="reviewer", inputs=inputs, parameters=parameters)
        terminal = _finished(owner, binding, snapshot, "review")[0][-1]
        assert terminal["type"] == "task.completed" and terminal["data"]["text"] == response
        [(request_path, payload)] = sent
        assert request_path == endpoint and payload["model"] == provider_model
        assert payload.get("stream", False) is False
        assert not {"response_format", "text", "tools", "tool_choice", "web_search_options"} & payload.keys()
        assert payload[limit_key] == 77
        if send_disabled:
            assert payload["thinking"] == {"type": "disabled"}
        else:
            assert "thinking" not in payload

        ordinary = _binding("ordinary")
        normal_snapshot = _bind(owner, ordinary, route)
        _submit(owner, ordinary, normal_snapshot, "chat", channel="external", model="reviewer", parameters=parameters)
        assert _finished(owner, ordinary, normal_snapshot, "chat")[0][-1]["type"] == "task.completed"
        assert sent[1][1][format_key] == default_format
        assert sent[1][1].get("thinking") == defaults.get("thinking")
    finally:
        owner.close()
        gateway.stop()


def test_openai_chat_sse_preserves_native_call_and_real_usage(tmp_path, monkeypatch):
    owner, core, gateway, _, _, _ = _setup(tmp_path, monkeypatch, [_row("a", operations={Operation.CHAT})], stub=False)
    frames = [
        {"id": "exact", "choices": [{"index": 0, "delta": {"reasoning_content": "private thinking"}}]},
        {"id": "exact", "choices": [{"index": 0, "delta": {"content": "working"}}]},
        {"id": "exact", "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "call_exact",
                                    "function": {"name": "allowed_tool", "arguments": '{"x":'}}]}}]},
        {"id": "exact", "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0,
                                    "function": {"arguments": "1}"}}]}, "finish_reason": "tool_calls"}]},
        {"id": "exact", "choices": [], "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}},
    ]
    body = "".join("data: " + json.dumps(frame) + "\n\n" for frame in frames).encode() + b"data: [DONE]\n\n"

    class Exchange:
        def report(self, usage):
            assert usage["total_tokens"] == 18

    @contextmanager
    def fake_wire(path, *, json_body, timeout_seconds):
        assert path == "/chat/completions" and json_body["stream"] is True
        assert json_body["tools"][0]["function"]["name"] == "allowed_tool"
        yield [body[:9], body[9:]], Exchange()

    try:
        binding = _binding("stream-root", kind="interactive", parent="thread-exact")
        snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))
        monkeypatch.setattr(core.manager.catalog_adapter("a").transport, "bounded_event_body", fake_wire)
        _submit(owner, binding, snapshot, "chat-stream", stream=True, tools=[{"name": "allowed_tool",
            "parameters": {"type": "object", "properties": {"x": {"type": "integer"}}}}])
        events, _ = _finished(owner, binding, snapshot, "chat-stream")
        assert [event["type"] for event in events] == ["task.started", "stream.started", "stream.item_added",
                     "stream.item_added", "stream.delta", "task.completed"]
        terminal = events[-1]
        assert terminal["data"]["tool_calls"] == [{"call_id": "call_exact", "name": "allowed_tool",
                                                    "arguments": {"x": 1}, "provider_item_id": None}]
        assert terminal["usage"]["total_tokens"] == 18
        assert "private thinking" not in json.dumps(events)
        assert all("tool_calls" not in event["data"] for event in events[:-1])
    finally:
        owner.close()
        gateway.stop()


@pytest.fixture
def coding_owner(tmp_path, monkeypatch):
    @contextmanager
    def start(wire, *, kind="interactive"):
        _mock_openai_wire(monkeypatch, wire)
        channel = ChannelConfig(channel_id="volcengine", provider_id="volcengine", adapter="volcengine",
            channel_role="chat", enabled=True, base_url=VOLCENGINE_CODING_OPENAI_BASE_URL, auth_kind="bearer",
            api_key="test-key", options={"api_variant": "openai_chat_completions", "workbench_interactive_chat_sse": True},
            models=[{"model_id": "ark-code-latest", "provider_model": "ark-code-latest", "operations": ["chat"],
                     "capabilities": ["streaming", "tool_calling"]}])
        owner, core, gateway, _, _, _ = _setup(tmp_path, monkeypatch, [channel], stub=False)
        logs = []
        monkeypatch.setattr(core.debug, "emit", logs.append)
        binding = _binding("coding-root", kind=kind, parent="coding-thread" if kind == "interactive" else None)
        try:
            snapshot = _bind(owner, binding, ("volcengine", "ark-code-latest", Operation.CHAT))

            def invoke(attempt, *, stream=False, request_timeout_ms=200, **options):
                _submit(owner, binding, snapshot, attempt, channel="volcengine", model="ark-code-latest",
                        stream=stream, request_timeout_ms=request_timeout_ms, **options)
                return _finished(owner, binding, snapshot, attempt)

            yield invoke, logs
        finally:
            owner.close()
            gateway.stop()

    return start


@pytest.mark.parametrize("stalled", [False, True])
def test_coding_stream_awaits_first_output_and_ignores_keepalives_after_progress(coding_owner, stalled):
    sends = []
    closed = threading.Event()

    def sse(delta, reason=None):
        frame = {"id": "chat", "choices": [{"index": 0, "delta": delta, "finish_reason": reason}]}
        return f"data: {json.dumps(frame)}\n\n".encode()

    class Body(httpx.AsyncByteStream):
        async def __aiter__(self):
            yield sse({"content": "progress"})
            if stalled:
                for _ in range(30):
                    await asyncio.sleep(0.03)
                    yield b": keep-alive\n\n"
                    yield sse({"tool_calls": [{"index": 0}]})
                return
            await asyncio.sleep(0.12)
            yield sse({"tool_calls": [{"index": 0, "id": "call-1", "function": {
                "name": "read_file", "arguments": '{"path":'}}]})
            await asyncio.sleep(0.12)
            yield sse({"tool_calls": [{"index": 0, "function": {"arguments": '"notes.txt"}'}}]})
            await asyncio.sleep(0.12)
            yield sse({}, "tool_calls") + b"data: [DONE]\n\n"

        async def aclose(self):
            closed.set()

    async def wire(request):
        sends.append((request.url.path, json.loads(request.content)["stream"]))
        await asyncio.sleep(0.32)
        return httpx.Response(200, stream=Body())

    with coding_owner(wire) as (invoke, logs):
        events, receipt = invoke("stream", stream=True, request_timeout_ms=250)
        terminal = events[-1]
        model_request, = receipt["model_requests"]["requests"]
        assert model_request["http_status"] == 200 and receipt["physical_done"]
        assert closed.is_set() and sends == [("/api/coding/v3/chat/completions", True)]
        if stalled:
            assert terminal["error"]["code"] == "furnace.result_unknown" and terminal["error"]["details"] == {}
            diagnostic, = logs
            assert diagnostic.code == "QUEUE-003" and not diagnostic.retryable
            assert diagnostic.details == {
                "timeout_subtype": "stream_idle", "provider_phase": "stream_after_output", "status_code": 200,
            }
        else:
            assert not logs and terminal["type"] == "task.completed"
            assert terminal["data"]["text"] == "progress"
            assert terminal["data"]["tool_calls"][0]["arguments"] == {"path": "notes.txt"}


@pytest.mark.parametrize(("kind", "declare_tools"), [("interactive", True), ("interactive", False), ("task", True)])
def test_coding_nonstream_distinguishes_http_decode_envelope_and_tool_errors_in_owner_log(coding_owner, kind, declare_tools):
    invalid_text = "synthetic-private-response-content"
    replies = iter([
        httpx.Response(502, content=invalid_text),
        httpx.Response(200, content=invalid_text),
        httpx.Response(200, json={"unexpected": invalid_text}),
        httpx.Response(200, json={"choices": [{"message": {"tool_calls": [{"id": "tool-1", "function": {
            "name": "read_file", "arguments": invalid_text,
        }}]}}]}),
    ])
    sends = []

    async def wire(request):
        sends.append(json.loads(request.content)["stream"])
        return next(replies)

    tools = [{"name": "read_file", "parameters": {"type": "object"}}] if declare_tools else []
    with coding_owner(wire, kind=kind) as (invoke, logs):
        for index, code in enumerate(("REMOTE-004", "REMOTE-006", "REMOTE-006", "REMOTE-006")):
            events, receipt = invoke(f"invalid-{index}", tools=tools)
            assert len(receipt["model_requests"]["requests"]) == 1
            expected = {"tool_arguments_rejected": True} if index == 3 and kind == "interactive" and declare_tools else {}
            assert events[-1]["error"]["code"] == code and events[-1]["error"]["details"] == expected
            assert not events[-1]["error"]["retryable"] and invalid_text not in json.dumps(events)
        assert sends == [False] * 4
        assert [event.details for event in logs] == [
            {"status_code": 502}, {"response_stage": "http_json_decode", "status_code": 200},
            {"response_stage": "chat_response_shape"}, {"response_stage": "chat_tool_arguments",
                "argument_failure": "invalid_json", "argument_char_offset": 0, "argument_chars": len(invalid_text),
                "stream_requested": False},
        ]
        assert all(invalid_text not in event.model_dump_json() for event in logs)


@pytest.mark.parametrize(("kind", "declare_tools"), [("interactive", True), ("interactive", False), ("task", True)])
@pytest.mark.parametrize("stream", [False, True])
def test_coding_truncated_arguments_share_only_the_classification(coding_owner, stream, kind, declare_tools):
    arguments = '{"path":"not-complete'
    call = {"index": 0, "id": "tool-1", "function": {"name": "read_file", "arguments": arguments}}

    async def wire(request):
        assert json.loads(request.content)["stream"] is stream
        if not stream:
            return httpx.Response(200, json={"choices": [{"message": {"tool_calls": [call]}, "finish_reason": "length"}]})
        chunk = {"choices": [{"index": 0, "delta": {"tool_calls": [call]}, "finish_reason": "length"}]}
        return httpx.Response(200, content=("data: " + json.dumps(chunk) + "\n\ndata: [DONE]\n\n").encode(),
                              headers={"Content-Type": "text/event-stream"})

    tools = [{"name": "read_file", "parameters": {"type": "object"}}] if declare_tools else []
    with coding_owner(wire, kind=kind) as (invoke, logs):
        events, _ = invoke("truncated", stream=stream, tools=tools)
        assert events[-1]["error"]["code"] == "REMOTE-006"
        expected = {"tool_arguments_rejected": True, "tool_arguments_truncated": True} if kind == "interactive" and declare_tools else {}
        assert events[-1]["error"]["details"] == expected
        assert arguments not in json.dumps(events)
        diagnostic, = logs
        assert diagnostic.details == {"response_stage": "chat_tool_arguments", "finish_reason": "length",
                                       "argument_failure": "unterminated_string", "argument_char_offset": 8,
                                       "argument_chars": len(arguments), "stream_requested": stream}
        assert arguments not in diagnostic.model_dump_json()


def test_furnace_bulk_backpressure_cannot_block_cancel_or_channel_fence():
    read_entered, release = threading.Event(), threading.Event()
    count = queue.Queue()
    observed = queue.Queue()

    def read(request, responder, cancelled):
        count.put(request.request_id)
        read_entered.set()
        assert release.wait(2)
        responder.complete({"events": []})

    def control(request, responder, cancelled):
        observed.put(request.operation)
        responder.complete({"accepted": True})

    read_op, cancel_op, fence_op = PREFIX + "read", PREFIX + "cancel", "beichen.channels.fence"
    operations = {read_op: read, cancel_op: control, fence_op: control}
    server = SidecarProtocolServer(control, reserved_operations=operations, background_reserved_operations=set(operations),
        furnace_data_operations=frozenset({read_op}), furnace_control_operations=frozenset({cancel_op}))
    output = BytesIO()
    writer = _FrameWriter(output)

    def send(operation, index):
        server._start_background_reserved_request(SidecarRequest(f"private-furnace-{index}", operation, {}, {}, 10000),
                                                  operations[operation], writer)

    try:
        for index in range(8):
            send(read_op, index)
        assert read_entered.wait(1)
        assert len({count.get(timeout=1) for _ in range(8)}) == 8
        send(read_op, 8)
        send(cancel_op, 9)
        send(fence_op, 10)
        assert {observed.get(timeout=1), observed.get(timeout=1)} == {cancel_op, fence_op}
        assert b"sidecar.furnace_concurrency_limit_reached" in output.getvalue()
    finally:
        release.set()
        server._cancel_and_join_active()


def test_unicode_frame_escape_and_real_generation_deadline(system):
    owner, _, _, _, _ = system
    binding = _binding("unicode-spill")
    snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))
    text = "long-budget:" + "\u5927" * 375_000
    raw = json.dumps({"route": {"channel_id": "a", "model_id": "m"}, "operation": "chat",
        "input": {"messages": [{"role": "user", "content": [{"type": "text", "text": text}]}]},
        "timeout_ms": 1_800_000, "request_timeout_ms": 15_000}, ensure_ascii=False).encode()
    chunk_bytes = 256 * 1024
    request_asset_id = "request-" + "1" * 32
    for offset in range(0, len(raw), chunk_bytes):
        chunk = raw[offset:offset + chunk_bytes]
        reply = _call(owner, binding, "asset", snapshot_id=snapshot, attempt_id="large", direction="upload",
                      asset_id=request_asset_id, offset=offset, data_b64=base64.b64encode(chunk).decode(),
                      **({"header": {"size": len(raw), "sha256": hashlib.sha256(raw).hexdigest(),
                          "mime_type": "application/json", "media_type": "file"}} if not offset else {}))
        assert reply["next_offset"] == offset + len(chunk)
    _call(owner, binding, "submit", snapshot_id=snapshot, attempt_id="large", request_asset_id=request_asset_id)
    events, final = _finished(owner, binding, snapshot, "large")
    item = events[-1]
    ref, chunks = item["data_ref"], []
    for offset in range(0, ref["size"], chunk_bytes):
        reply = _call(owner, binding, "asset", snapshot_id=snapshot, attempt_id="large", direction="download",
                      asset_id=ref["asset_id"], offset=offset)
        chunks.append(base64.b64decode(reply["data_b64"]))
    expected = hashlib.sha256(json.dumps([snapshot, "large", item], ensure_ascii=False, sort_keys=True,
                                        separators=(",", ":"), allow_nan=False).encode()).hexdigest()
    assert final["terminal_receipt"]["sha256"] == expected
    assert final["terminal_receipt"]["assets"][0]["sha256"] == hashlib.sha256(b"".join(chunks)).hexdigest()
    assert json.loads(b"".join(chunks))["text"] == text
    with pytest.raises(FurnaceError, match="receipt_not_delivered"):
        bad = {**final["terminal_receipt"], "sha256": "0" * 64}
        _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id="large", terminal_receipt=bad)
    assert _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id="large",
                 terminal_receipt=final["terminal_receipt"])["acknowledged"]


@pytest.mark.parametrize("known_id", [True, False], ids=["snapshot-id", "original-bind"])
def test_release_waits_for_copy_exit_and_does_not_ack_abandoned_result(system, monkeypatch, known_id):
    owner, core, _, _, _ = system
    import core.beichen_hub.furnace_private as private

    incoming, release_copy, deleted = threading.Event(), threading.Event(), threading.Event()
    original_copy, original_retire = private.copy_output, owner._retire

    def copy(*args, **kwargs):
        incoming.set()
        assert release_copy.wait(2)
        return original_copy(*args, **kwargs)

    def retired(attempt):
        assert not attempt.acknowledged
        original_retire(attempt)
        deleted.set()

    monkeypatch.setattr(private, "copy_output", copy)
    monkeypatch.setattr(owner, "_retire", retired)
    binding = _binding("copy-abandoned")
    snapshot = _bind(owner, binding, ("a", "m", Operation.TEXT_TO_SPEECH))
    path = core.artifacts.artifact_dir / "owner-only-output.wav"
    release = (dict(snapshot_id=snapshot) if known_id else {
        "abandoned_bind": {"catalog_generation": 1, "routes": [
            {"channel_id": "a", "model_id": "m", "operation": Operation.TEXT_TO_SPEECH}]},
    })
    receipt = {"released": True, **({} if known_id else {"snapshot_id": snapshot})}
    try:
        _submit(owner, binding, snapshot, "voice", operation=Operation.TEXT_TO_SPEECH, inputs={"text": "hello"})
        assert incoming.wait(1) and path.exists()
        assert _call(owner, binding, "release", **release) == receipt
        assert _call(owner, binding, "release", **release) == receipt
        assert not deleted.wait(0.25) and path.exists()
    finally:
        release_copy.set()
    assert deleted.wait(1) and not path.exists()


def test_release_fences_late_delivery_of_a_completed_copy_even_without_its_reply(system, monkeypatch):
    owner, core, _, _, _ = system
    binding = _binding("receipt-abandoned")
    snapshot = _bind(owner, binding, ("a", "m", Operation.TEXT_TO_SPEECH))
    _submit(owner, binding, snapshot, "voice", operation=Operation.TEXT_TO_SPEECH, inputs={"text": "hello"})
    events, result = _finished(owner, binding, snapshot, "voice")
    attempt = owner._snapshots[snapshot].attempts["voice"]
    asset_id = events[-1]["assets"][0]["asset_id"]
    copied = attempt.outputs[asset_id].path
    original = core.artifacts.artifact_dir / "owner-only-output.wav"
    identity = {"snapshot_id": snapshot, "attempt_id": "voice"}

    def download():
        return _call(owner, binding, "asset", **identity, direction="download", asset_id=asset_id, offset=0)

    def read():
        return _call(owner, binding, "read", **identity, cursor=0, wait_ms=0)

    # Ensure the exact ACK was ready to be accepted before abandonment.
    assert base64.b64decode(download()["data_b64"]) == _WAV
    assert copied.is_file() and original.is_file()
    read_entered, download_entered = threading.Event(), threading.Event()
    finish_delivery, allow_reap, reaped = threading.Event(), threading.Event(), threading.Event()
    read_asset, physical_done, retire = CachedAsset.read, owner._physical_done, owner._retire

    def slow_download(asset, offset):
        download_entered.set()
        assert finish_delivery.wait(5)
        return read_asset(asset, offset)

    def slow_read(current):
        if threading.current_thread().name.startswith("delayed-furnace"):
            read_entered.set()
            assert finish_delivery.wait(5)
        return physical_done(current)

    def delayed_reap(current):
        assert allow_reap.wait(5)
        retire(current)
        reaped.set()

    monkeypatch.setattr(CachedAsset, "read", slow_download)
    monkeypatch.setattr(owner, "_physical_done", slow_read)
    monkeypatch.setattr(owner, "_retire", delayed_reap)
    try:
        with ThreadPoolExecutor(max_workers=2, thread_name_prefix="delayed-furnace") as workers:
            blocked = workers.submit(read), workers.submit(download)
            try:
                assert read_entered.wait(2) and download_entered.wait(2)
                _call(owner, binding, "release", snapshot_id=snapshot)  # Requester did not receive this reply.
                for late in (read, download, lambda: _call(owner, binding, "ack", **identity,
                                                           terminal_receipt=result["terminal_receipt"])):
                    with pytest.raises(FurnaceError, match="receipt_unavailable"):
                        late()
                assert not attempt.acknowledged and copied.is_file() and original.is_file()
            finally:
                finish_delivery.set()
            for response in blocked:
                with pytest.raises(FurnaceError, match="receipt_unavailable"):
                    response.result(timeout=2)
    finally:
        allow_reap.set()
    assert reaped.wait(2) and not attempt.acknowledged and not copied.exists() and not original.exists()
    assert _call(owner, binding, "release", snapshot_id=snapshot) == {"released": True}


def test_release_of_declined_bind_reclaims_active_slot_but_never_reopens_the_scope(system, monkeypatch):
    owner, _, checkpoint, calls, _ = system
    monkeypatch.setattr("core.beichen_hub.furnace_private._MAX_SNAPSHOTS", 1)
    route = "a", "m", Operation.CHAT
    original, other = _binding("declined-before-reply"), _binding("unrelated")
    snapshot = _bind(owner, original, route)
    with pytest.raises(FurnaceError, match="busy"):
        _bind(owner, other, route)
    with owner._condition:
        assert _call(owner, original, "release", snapshot_id=snapshot) == {"released": True}
        assert snapshot not in owner._snapshots
    assert _bind(owner, original, route) == snapshot
    assert _call(owner, original, "release", snapshot_id=snapshot) == {"released": True}
    with pytest.raises(FurnaceError, match="receipt_unavailable"):
        _call(owner, other, "release", snapshot_id=snapshot)
    with pytest.raises(FurnaceError, match="receipt_unavailable"):
        _submit(owner, original, snapshot, "must-not-reopen")
    assert _bind(owner, other, route) != snapshot
    assert checkpoint.checks.empty() and calls.empty()


def test_absent_bind_release_is_atomic_against_late_capture_and_requires_the_original_proof(system, monkeypatch):
    owner, core, checkpoint, calls, _ = system
    monkeypatch.setattr("core.beichen_hub.furnace_private._MAX_SNAPSHOTS", 1)
    entered, finish_capture = threading.Event(), threading.Event()
    capture_routes = core.capture_routes

    def capture(*args, **kwargs):
        captured = capture_routes(*args, **kwargs)
        entered.set()
        assert finish_capture.wait(3)
        return captured

    binding = _binding("never-admitted")
    route = "a", "m", Operation.CHAT
    original = {"catalog_generation": 1, "routes": [{"channel_id": "a", "model_id": "m", "operation": "chat"}]}
    neutral_scope = _binding("model-catalog", kind="catalog")
    _call(owner, neutral_scope, "catalog")
    monkeypatch.setattr(core, "capture_routes", capture)
    with ThreadPoolExecutor(max_workers=1) as workers:
        late = workers.submit(_bind, owner, binding, route)
        try:
            assert entered.wait(2)
            with owner._condition:
                assert not owner._snapshots
            with pytest.raises(FurnaceError, match="authority_revoked"):
                _call(owner, {**binding, "furnace_generation": 4}, "release", abandoned_bind=original)
            negative = {"released": True, "snapshot_id": None}
            assert _call(owner, binding, "release", abandoned_bind=original) == negative
            assert _call(owner, binding, "release", abandoned_bind=original) == negative
            with pytest.raises(FurnaceError, match="idempotency_conflict"):
                _call(owner, binding, "release", abandoned_bind={**original, "catalog_generation": 2})
        finally:
            finish_capture.set()
        with pytest.raises(FurnaceError, match="scope_abandoned"):
            late.result(timeout=2)
    with pytest.raises(FurnaceError, match="scope_abandoned"):
        _bind(owner, binding, route)
    assert _bind(owner, _binding("new-exact-scope"), route)
    assert calls.empty() and checkpoint.checks.empty()


@pytest.mark.parametrize("held", ["provider", "copy"])
def test_workbench_replacement_reclaims_idle_scopes_but_not_live_ownership(system, monkeypatch, held):
    import core.beichen_hub.furnace_private as private

    owner, core, _, calls, release = system
    monkeypatch.setattr(private, "_MAX_SNAPSHOTS", 3)
    original_copy, original_retire = private.copy_output, owner._retire
    ready_copy, finish_copy, already_retired, retired_live = (threading.Event() for _ in range(4))

    def copy(*args, **kwargs):
        ready_copy.set()
        assert finish_copy.wait(5)
        return original_copy(*args, **kwargs)

    def retire(attempt):
        original_retire(attempt)
        (already_retired if attempt.id == "settled" else retired_live).set()

    monkeypatch.setattr(private, "copy_output", copy)
    monkeypatch.setattr(owner, "_retire", retire)
    route = "a", "m", Operation.CHAT
    idle, completed, active = (_binding(name) for name in ("idle", "completed", "active"))
    idle_id = _bind(owner, idle, route)
    completed_id = _bind(owner, completed, route)
    _submit(owner, completed, completed_id, "settled")
    assert calls.get(timeout=2)[:2] == ("a", Operation.CHAT)
    _, terminal = _finished(owner, completed, completed_id, "settled")
    assert _call(owner, completed, "ack", snapshot_id=completed_id, attempt_id="settled",
                 terminal_receipt=terminal["terminal_receipt"]) == {"acknowledged": True}
    assert already_retired.wait(2)

    operation = Operation.CHAT if held == "provider" else Operation.TEXT_TO_SPEECH
    active_id = _bind(owner, active, ("a", "m", operation))
    output_path = core.artifacts.artifact_dir / "owner-only-output.wav"
    try:
        inputs = ({"messages": [{"role": "user", "content": [{"type": "text", "text": "hold"}]}]}
                  if held == "provider" else {"text": "hello"})
        assert _submit(owner, active, active_id, "pending", operation=operation, inputs=inputs)["state"] == "accepted"
        assert calls.get(timeout=2)[:2] == ("a", operation)
        if held == "copy":
            assert ready_copy.wait(2) and output_path.exists()
        with pytest.raises(FurnaceError, match="busy"):
            _bind(owner, _binding("full"), route)

        # Same Furnace and native identity, higher Workbench generation. Hold
        # the condition to show that no background wakeup is needed for idle slots.
        with owner._condition:
            _call(owner, _binding("model-catalog", kind="catalog", workbench=3), "catalog")
            assert idle_id not in owner._snapshots and completed_id not in owner._snapshots
            assert {idle_id, completed_id} <= {entry[1] for entry in owner._scopes.values()}
            displaced = owner._snapshots[active_id]
            pending = displaced.attempts["pending"]
            assert displaced.released and not pending.retired and not pending.acknowledged
            if held == "copy":
                assert pending.transfer_pending and output_path.exists()
            else:
                assert not owner._physical_done(pending)
        with pytest.raises(FurnaceError, match="authority_revoked"):
            _bind(owner, idle, route)
        assert _bind(owner, _binding("new-one", workbench=3), route) != idle_id
        assert _bind(owner, _binding("new-two", workbench=3), route) != completed_id
        assert not retired_live.is_set()
    finally:
        release.set()
        finish_copy.set()
    assert retired_live.wait(2) and not pending.acknowledged
    assert not output_path.exists()


def test_responses_stream_retains_exact_stateless_replay_only_for_original_context(tmp_path, monkeypatch):
    row = _row("a", endpoint="https://api.openai.com/v1", operations={Operation.CHAT}).model_copy(update={
        "provider_id": "openai", "options": {"api_variant": "responses"}, "native_web_search_enabled": True})
    owner, core, gateway, _, _, _ = _setup(tmp_path, monkeypatch, [row], stub=False)
    output = [
        {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "OWNER-ONLY-OPAQUE"},
        {"type": "message", "id": "msg_1", "role": "assistant", "phase": "commentary",
         "content": [{"type": "output_text", "text": "next", "annotations": []}]},
        {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "look", "arguments": '{"x":2}'},
    ]
    response = {"id": "resp_1", "status": "completed", "output": output,
                "usage": {"input_tokens": 4, "output_tokens": 6, "total_tokens": 10,
                          "output_tokens_details": {"reasoning_tokens": 2}}}
    frames = [
        *({"type": "response.output_item.added", "output_index": i, "item": item} for i, item in enumerate(output)),
        {"type": "response.output_text.delta", "output_index": 1, "item_id": "msg_1", "delta": "next"},
        {"type": "response.output_item.done", "output_index": 1, "item": output[1]},
        {"type": "response.function_call_arguments.delta", "output_index": 2, "item_id": "fc_1", "delta": '{"x":2}'},
        {"type": "response.completed", "response": response},
    ]
    body = "".join("data: " + json.dumps(frame) + "\n\n" for frame in frames).encode()
    observed = []

    @contextmanager
    def wire(path, *, json_body, timeout_seconds):
        assert path == "/responses" and json_body["store"] is False
        assert json_body["include"] == ["reasoning.encrypted_content"] and "previous_response_id" not in json_body
        observed.append(json_body)
        yield [body], type("Observation", (), {"report": lambda _self, usage: None})()

    try:
        binding = _binding("original-turn", kind="interactive", parent="original-conversation")
        snapshot = _bind(owner, binding, ("a", "m", Operation.CHAT))
        monkeypatch.setattr(core.manager.catalog_adapter("a").transport, "bounded_event_body", wire)
        tools = [{"name": "look", "strict": False, "parameters": {"type": "object", "properties": {"x": {"type": "integer"}}}}]
        _submit(owner, binding, snapshot, "responses-first", stream=True, tools=tools)
        events, final = _finished(owner, binding, snapshot, "responses-first")
        terminal = events[-1]
        assert terminal["data"]["tool_calls"] == [{"call_id": "call_1", "name": "look", "arguments": {"x": 2}, "provider_item_id": "fc_1"}]
        assert terminal["data"]["provider_items"][1] == {"index": 1, "item_type": "assistant_message",
            "text": "next", "channel": "commentary"}
        assert terminal["usage"]["provider_usage"]["output_tokens_details"]["reasoning_tokens"] == 2
        assert "OWNER-ONLY-OPAQUE" not in json.dumps(events)
        assert all("completed_item" not in event["data"] for event in events)  # No observation opt-in.
        token = terminal["data"]["continuation"]
        _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id="responses-first", terminal_receipt=final["terminal_receipt"])
        _call(owner, binding, "release", snapshot_id=snapshot)
        follow_up = {"messages": [_MESSAGE["messages"][0],
            {"role": "assistant", "content": [{"type": "text", "text": "next"}],
             "context_source_information_id": "assistant-1", "phase": "commentary"},
            _MESSAGE["messages"][0]]}
        task = _binding("ordinary-task")
        task_snapshot = _bind(owner, task, ("a", "m", Operation.CHAT))
        with pytest.raises(FurnaceError, match="invalid_request"):
            _submit(owner, task, task_snapshot, "tagged-task", inputs=follow_up)
        with pytest.raises(FurnaceError, match="invalid_request"):
            _submit(owner, task, task_snapshot, "observed-task", stream=True, observe_commentary=True)
        continuation = [{"context_source_information_id": "assistant-1", "token": token}]
        foreign = _binding("foreign-turn", kind="interactive", parent="foreign-conversation")
        with pytest.raises(FurnaceError, match="invalid_continuation"):
            _submit(owner, foreign, _bind(owner, foreign, ("a", "m", Operation.CHAT)), "denied",
                    stream=True, tools=tools, inputs=follow_up, continuations=continuation)
        assert len(observed) == 1
        next_turn = _binding("next-turn", kind="interactive", parent="original-conversation")
        next_snapshot = _bind(owner, next_turn, ("a", "m", Operation.CHAT))
        with pytest.raises(FurnaceError, match="invalid_request"):
            _submit(owner, next_turn, next_snapshot, "ambiguous-phase", inputs={"messages": [*follow_up["messages"],
                follow_up["messages"][1]]})
        _submit(owner, next_turn, next_snapshot, "responses-next", stream=True, tools=tools,
                inputs=follow_up, continuations=continuation)
        assert _finished(owner, next_turn, next_snapshot, "responses-next")[0][-1]["type"] == "task.completed"
        assert any(item.get("encrypted_content") == "OWNER-ONLY-OPAQUE" for item in observed[1]["input"])
        assert any(item.get("phase") == "commentary" for item in observed[1]["input"])
    finally:
        owner.close()
        gateway.stop()


def test_default_only_edit_reports_only_proven_stale_continuations_before_admission(tmp_path, monkeypatch):
    row = _row("a", endpoint="https://api.openai.com/v1", operations={Operation.CHAT}).model_copy(update={
        "provider_id": "openai", "options": {"api_variant": "responses"}})
    observed = []

    def wire(request):
        assert request.url.path == "/v1/responses"
        observed.append(json.loads(request.content))
        sequence = len(observed)
        return httpx.Response(200, json={"id": f"resp_{sequence}", "status": "completed", "output": [
            {"type": "reasoning", "id": f"rs_{sequence}", "summary": [], "encrypted_content": f"opaque-{sequence}"},
            {"type": "message", "id": f"msg_{sequence}", "role": "assistant",
             "content": [{"type": "output_text", "text": f"visible-{sequence}", "annotations": []}]},
        ]})

    _mock_openai_wire(monkeypatch, wire)
    owner, core, gateway, checkpoint, _, _ = _setup(tmp_path, monkeypatch, [row], stub=False)
    route = "a", "m", Operation.CHAT
    catalog_binding = _binding("model-catalog", kind="catalog")
    old, current, following = (_binding(turn, kind="interactive", parent="same-conversation")
                               for turn in ("first-turn", "current-turn", "following-turn"))

    def turn_material(binding, snapshot, attempt):
        assert _submit(owner, binding, snapshot, attempt)["state"] == "accepted"
        events, result = _finished(owner, binding, snapshot, attempt)
        assert events[-1]["type"] == "task.completed"
        assert _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id=attempt,
                     terminal_receipt=result["terminal_receipt"]) == {"acknowledged": True}
        return events[-1]["data"]

    def assistant(source, material):
        return {"role": "assistant", "content": [{"type": "text", "text": material["text"]}],
                "context_source_information_id": source}

    def continuation(source, material):
        return {"context_source_information_id": source, "token": material["continuation"]}

    def history(*messages):
        return {"messages": [_MESSAGE["messages"][0], *messages, _MESSAGE["messages"][0]]}

    try:
        catalog = _call(owner, catalog_binding, "catalog")
        original = _bind(owner, old, route)
        first = turn_material(old, original, "first")
        first_message, first_token = assistant("first-item", first), continuation("first-item", first)

        updated = row.model_copy(update={"models": [row.models[0].model_copy(update={
            "default_parameters": {"temperature": 0.25}})]})
        revision = core.config_store.update_channel("a", updated).catalog_revision
        published = _call(owner, catalog_binding, "catalog")
        assert published["catalog_generation"] == revision != catalog["catalog_generation"]
        assert published["channels"] == catalog["channels"] and published["channel_grants"] == catalog["channel_grants"]
        newer = _bind(owner, current, route, revision=revision)

        assert _submit(owner, old, original, "old-replay", inputs=history(first_message),
                       continuations=[first_token])["state"] == "accepted"
        assert _finished(owner, old, original, "old-replay")[0][-1]["type"] == "task.completed"
        assert any(item.get("encrypted_content") == "opaque-1" for item in observed[-1]["input"])
        assert "temperature" not in observed[-1]
        _call(owner, old, "release", snapshot_id=original)

        recent = turn_material(current, newer, "recent")
        assert observed[-1]["temperature"] == 0.25
        recent_message, recent_token = assistant("recent-item", recent), continuation("recent-item", recent)
        foreign = _binding("foreign-turn", kind="interactive", parent="another-conversation")
        unrelated = turn_material(foreign, _bind(owner, foreign, route, revision=revision), "unrelated")
        other_message, other_token = assistant("other-item", unrelated), continuation("other-item", unrelated)

        before = len(observed), checkpoint.checks.qsize()
        all_history = history(first_message, recent_message)
        assert _submit(owner, current, newer, "mixed", inputs=all_history, continuations=[recent_token, first_token]) == {
            "state": "rejected", "code": "furnace.continuation_stale", "indices": [1]}
        rejected = owner._snapshots[newer].attempts["mixed"]
        assert rejected.digest is None and rejected.task_id is None and rejected.handle is None
        assert not rejected.submitting and not rejected.may_dispatch
        for final_message, final_token in ((other_message, other_token),
                                           (assistant("recent-item", {"text": "not the originating text"}), recent_token)):
            with pytest.raises(FurnaceError, match="invalid_continuation"):
                _submit(owner, current, newer, "wrong-origin", inputs=history(first_message, final_message),
                        continuations=[first_token, final_token])
        assert before == (len(observed), checkpoint.checks.qsize())

        fresh_id = _bind(owner, following, route, revision=revision)
        assert _submit(owner, following, fresh_id, "fresh", inputs=all_history, continuations=[recent_token])["state"] == "accepted"
        assert _finished(owner, following, fresh_id, "fresh")[0][-1]["type"] == "task.completed"
        related_input = observed[-1]["input"]
        assert [item["encrypted_content"] for item in related_input if "encrypted_content" in item] == ["opaque-3"]
        assert first["text"] in json.dumps(related_input)

        core.config_store.delete_channel("a")
        recreated = core.config_store.add_channel(updated)
        later = _binding("after-recreate", kind="interactive", parent="same-conversation")
        before = len(observed), checkpoint.checks.qsize()
        with pytest.raises(FurnaceError, match="invalid_continuation"):
            _submit(owner, later, _bind(owner, later, route, revision=recreated.catalog_revision), "hard-revoked",
                    inputs=all_history, continuations=[recent_token])
        assert before == (len(observed), checkpoint.checks.qsize())
    finally:
        owner.close()
        gateway.stop()


def test_original_openai_tts_default_mp3_is_an_accepted_media_copy(tmp_path, monkeypatch):
    channel = _row("a", operations={Operation.TEXT_TO_SPEECH})
    owner, core, gateway, _, _, _ = _setup(tmp_path, monkeypatch, [channel], stub=False)
    sound = b"ID3\x04\x00\x00\x00\x00\x00\x01\x00"

    def speech(method, path, *, json_body, expected_binary):
        assert (method, path, expected_binary) == ("POST", "/audio/speech", True)
        assert json_body["response_format"] == "mp3"
        return sound

    try:
        binding = _binding("original-audio")
        snapshot = _bind(owner, binding, ("a", "m", Operation.TEXT_TO_SPEECH))
        monkeypatch.setattr(core.manager.catalog_adapter("a").transport, "request_json", speech)
        _submit(owner, binding, snapshot, "tts", operation=Operation.TEXT_TO_SPEECH, inputs={"text": "hello"})
        events, _ = _finished(owner, binding, snapshot, "tts")
        result = events[-1]["assets"][0]
        assert result["mime_type"] == "audio/mpeg" and result["sha256"] == hashlib.sha256(sound).hexdigest()
    finally:
        owner.close()
        gateway.stop()
