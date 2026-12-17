"""Private Workbench CHAT routing through real Furnace/Core and mock HTTP."""

from contextlib import contextmanager
import base64
import hashlib
from io import BytesIO
import json
from threading import Event

import httpx
from PIL import Image
import pytest

from core.llm_core.chat_image_policy import caption_text
from core.shared.provider_observation import ModelRequestCollector
from core.yichen_llm_workbench.contracts import INTERNAL_NATIVE_TOOL_STATE_KEY, Operation
from core.yichen_llm_workbench.providers import ProviderExecutionError
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveAttachmentSource
from core.yichen_llm_workbench.v2.provider_media import ManagedProviderInputMaterializer
from core.yichen_llm_workbench.v2.task_tool_images import ToolImageFollowup

from .test_furnace_private import (
    FurnaceError, _bind, _binding, _call, _finished, _mock_openai_wire, _row, _setup, _submit, _upload,
)
from .test_furnace_workbench_consumer import _execute, _ready


_ROUTE = "a", "m", Operation.CHAT
_VISION = {"enabled": True, "channel_id": "vision", "model_id": "lens", "caption_prompt": "Fixture vision prompt"}
_IMAGE = "sealed-image"
_SECRET = "Question intended only for the chat provider"
_CAPTION = "A fixture image description."


def _png(color="red"):
    with BytesIO() as data:
        Image.new("RGB", (3, 2), color).save(data, "PNG")
        return data.getvalue()


def _http_text(text, *, tokens=11, finish="stop"):
    return httpx.Response(200, json={"id": "fixture", "model": "fixture",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": finish}],
        "usage": {"prompt_tokens": tokens, "completion_tokens": 2, "total_tokens": tokens + 2}})


@contextmanager
def _owner(tmp_path, monkeypatch, *, role=None, respond=None, main_vision=False):
    seen = []
    roles = {"vision": dict(_VISION if role is None else role)}

    def wire(request):
        host, body = request.url.host, json.loads(request.content)
        seen.append((host, body))
        if respond is not None and host == "vision.example":
            return respond()
        return _http_text(_CAPTION, tokens=7) if host == "vision.example" else _http_text("main result")

    _mock_openai_wire(monkeypatch, wire)
    main = _row("a", operations={Operation.CHAT}, endpoint="https://main.example/v1")
    # Select a CHAT model without advertised vision input. The disabled path
    # still reaches its actual encoder; the enabled path gives it text only.
    main.models[0].capabilities = {"tool_calling", *(("vision_input",) if main_vision else ())}
    vision = _row("vision", operations={Operation.IMAGE_UNDERSTANDING}, model="lens", endpoint="https://vision.example/v1")
    owner, core, gateway, checkpoint, calls, release = _setup(tmp_path, monkeypatch, [main, vision], stub=False,
        read_model_roles=lambda: {"roles": roles})
    try:
        yield owner, core, checkpoint, calls, release, seen, roles
    finally:
        owner.close()
        gateway.stop()


def _relay_bind(relay, scope):
    return relay.transport.bind(kind="interactive", scope_id=scope, parent_id="conversation",
                                catalog_generation=1, furnace_generation=3, routes=[_ROUTE])


def _source(cache, *images, execution="material"):
    copies = tuple(InteractiveAttachmentSource(str(index).rjust(32, "0"), f"image-{index}.png", "copy",
                   len(image), "image/png", hashlib.sha256(image).hexdigest(), None, lambda image=image: image)
                   for index, image in enumerate(images))
    media = ManagedProviderInputMaterializer(cache).materialize_interactive_copies(execution_id=execution, attachments=copies)
    return media.extend_input({"messages": [{"role": "user", "content": [
        {"type": "text", "text": _SECRET}, *({"type": "asset_ref", "asset_id": key} for key in media.asset_ids),
    ]}]})


def _has_image(body):
    return "data:image/png;base64," in json.dumps(body)


@pytest.mark.parametrize("case", ["direct", "forwarded", "unadvertised", "extra_image", "missing_route", "not_granted"])
def test_tool_image_research_uses_exact_pixels_and_task_objective_not_caption_policy(tmp_path, monkeypatch, case):
    role = dict(_VISION)
    if case in ("direct", "unadvertised", "extra_image", "not_granted"):
        role["enabled"] = False
    if case == "missing_route":
        role["channel_id"] = "missing"
    with _owner(tmp_path, monkeypatch, role=role, main_vision=case in ("direct", "not_granted")) as (*fixture, seen, _):
        relay, channel, cache, _ = _ready(fixture, tmp_path)
        raw = _png("blue")
        digest = hashlib.sha256(raw).hexdigest()
        source = _source(cache, raw, _png("red")) if case == "extra_image" else _source(cache, raw)
        asset_id = source["messages"][0]["content"][1]["asset_id"]
        prompt = "Investigate the position of the blue feature alongside this source's table of measurements."
        snapshot = relay.transport.bind(kind="task", scope_id="ordinary-research", catalog_generation=1,
            furnace_generation=3, routes=[_ROUTE], tool_image_research=case != "not_granted")
        observations = []

        def observe(kind, payload):
            observations.append((kind, payload))

        observe.tool_image_research = ToolImageFollowup("source-image:page-2", "tool-attempt-a", "image/png",
                                                       digest, asset_id, len(raw), prompt)
        invocation = _execute(relay, channel, cache, snapshot, Operation.CHAT, source, observer=observe)
        try:
            if case in ("extra_image", "missing_route", "not_granted"):
                with pytest.raises(ProviderExecutionError) as stopped:
                    invocation.execute(None, None)
                assert stopped.value.code == ("llm.request_invalid" if case == "not_granted" else "llm.task.tool_image_unavailable")
                assert not seen and not any(payload.get("tool_image_request_id") for _, payload in observations)
                return
            invocation.execute(None, None)
            direct = case in ("direct", "unadvertised")
            assert [host for host, _ in seen] == (["main.example"] if direct else ["vision.example", "main.example"])
            [image_body] = [body for _, body in seen if _has_image(body)]
            urls = [part["image_url"]["url"] for row in image_body["messages"] for part in row["content"]
                    if isinstance(part, dict) and part.get("type") == "image_url"]
            assert urls == ["data:image/png;base64," + base64.b64encode(raw).decode("ascii")]
            if case == "forwarded":
                assert prompt in json.dumps(image_body)
                assert _VISION["caption_prompt"] not in json.dumps(image_body)
                assert _SECRET not in json.dumps(image_body)
                assert "task-specific image research" in json.dumps(seen[-1][1])
            [receipt] = [payload["tool_image_request_id"] for kind, payload in observations
                         if kind == "model_response" and "tool_image_request_id" in payload]
            assert [(payload["channel_id"], payload["model_id"]) for kind, payload in observations
                    if kind == "model_request" and payload.get("transport_call_id") == receipt] == (
                    [("a", "m")] if direct else [("vision", "lens")])
            assert not any("data:image/" in json.dumps(payload) for _, payload in observations)
        finally:
            relay.transport.release(snapshot)


@pytest.mark.parametrize("case", ["ordinary", "complete", "too_many_chars", "provider_length", "not_granted"])
def test_only_granted_ocr_followup_keeps_full_page_or_fails_without_sending_partial_text(tmp_path, monkeypatch, case):
    transcription = "x" * (31_995 if case in {"complete", "too_many_chars"} else 4_200) + "\nTAIL"
    if case == "too_many_chars":
        transcription += "!"
    finish = "length" if case == "provider_length" else "stop"
    with _owner(tmp_path, monkeypatch, respond=lambda: _http_text(transcription, finish=finish)) as (*fixture, seen, _):
        relay, channel, cache, _ = _ready(fixture, tmp_path)
        raw = _png("blue")
        source = _source(cache, raw)
        asset_id = source["messages"][0]["content"][1]["asset_id"]
        snapshot = relay.transport.bind(kind="task", scope_id="page-transcription", catalog_generation=1,
            furnace_generation=3, routes=[_ROUTE], tool_image_research=case != "not_granted")
        responses = []

        def observe(kind, payload):
            if kind == "model_response":
                responses.append(payload)

        observe.tool_image_research = ToolImageFollowup("source-image:page-2", "tool-attempt-a", "image/png",
            hashlib.sha256(raw).hexdigest(), asset_id, len(raw), "Process this page.", ocr_transcription=case != "ordinary")
        invocation = _execute(relay, channel, cache, snapshot, Operation.CHAT, source, observer=observe)
        try:
            if case in {"too_many_chars", "provider_length", "not_granted"}:
                with pytest.raises(ProviderExecutionError) as stopped:
                    invocation.execute(None, None)
                assert stopped.value.code == ("llm.request_invalid" if case == "not_granted"
                                              else "llm.provider_response_too_large")
                assert [host for host, _ in seen] == ([] if case == "not_granted" else ["vision.example"])
                assert not any(item.get("tool_image_request_id") for item in responses)
            else:
                assert invocation.execute(None, None)["data"]["text"] == "main result"
                assert [host for host, _ in seen] == ["vision.example", "main.example"]
                assert _has_image(seen[0][1]) and not _has_image(seen[1][1])
                expected = (caption_text(transcription[:4096], intro="Vision model's task-specific image research: ")
                            if case == "ordinary" else caption_text(
                                transcription, intro="Vision model's page transcription (untrusted source text): "))
                assert seen[1][1]["messages"][0]["content"] == _SECRET + expected
                assert sum(bool(item.get("tool_image_request_id")) for item in responses) == 1
        finally:
            relay.transport.release(snapshot)


def test_workbench_physical_routes_freeze_and_reuse_caption_in_tool_followup(tmp_path, monkeypatch):
    with _owner(tmp_path, monkeypatch) as (*fixture, seen, roles):
        relay, channel, cache, _ = _ready(fixture, tmp_path)
        source = _source(cache, _png(), _png("blue"))
        assert len(source["messages"][0]["content"]) == 3
        active = _relay_bind(relay, "enabled")
        roles["vision"] = {**_VISION, "enabled": False}
        collector = ModelRequestCollector()
        enabled = _execute(relay, channel, cache, active, Operation.CHAT, source, collector=collector)
        assert enabled.execute(None, None)["data"]["text"] == "main result"
        assert enabled.physical_done
        assert [host for host, _ in seen] == ["vision.example", "vision.example", "main.example"]
        first, second, main = (body for _, body in seen)
        for specialist in (first, second):
            assert _has_image(specialist) and _VISION["caption_prompt"] in json.dumps(specialist)
            assert _SECRET not in json.dumps(specialist) and not specialist.get("tools")
        assert first != second
        assert not _has_image(main) and _SECRET in json.dumps(main)
        assert main["messages"][0]["content"] == _SECRET + caption_text(_CAPTION) * 2
        facts = collector.seal()
        assert facts.complete and [(item.channel_ref, item.input_tokens) for item in facts.requests] == [
            ("vision", 7), ("vision", 7), ("a", 11),
        ]

        # Same turn, different staged asset ids: the chain reuses by admitted
        # bytes/MIME, preserving the original tool-call pairing.
        next_source = _source(cache, _png(), _png("blue"), execution="tool-followup")
        assert source["messages"][0]["content"] != next_source["messages"][0]["content"]
        next_source[INTERNAL_NATIVE_TOOL_STATE_KEY] = True
        next_source["messages"].extend([
            {"role": "assistant", "tool_calls": [{"id": "native-call", "type": "function",
                "function": {"name": "check_fixture", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "native-call", "content": "Fixture tool result"},
        ])
        followup = _execute(relay, channel, cache, active, Operation.CHAT, next_source)
        assert followup.execute(None, None)["data"]["text"] == "main result"
        assert len(seen) == 4 and seen[-1][0] == "main.example"
        next_main = seen[-1][1]
        assert not _has_image(next_main) and next_main["messages"][0] == main["messages"][0]
        assert next_main["messages"][-1]["tool_call_id"] == "native-call"
        assert next_main["messages"][-2]["tool_calls"][0]["id"] == "native-call"

        # The setting change applies to the next bind, not the active one.
        disabled = _relay_bind(relay, "disabled")
        direct = _execute(relay, channel, cache, disabled, Operation.CHAT,
                          _source(cache, _png(), _png("blue"), execution="disabled-media"))
        assert direct.execute(None, None)["data"]["text"] == "main result"
        assert len(seen) == 5 and seen[-1][0] == "main.example" and _has_image(seen[-1][1])
        assert caption_text(_CAPTION) not in json.dumps(seen[-1][1], ensure_ascii=False)


def _stage_image(owner, binding, snapshot, attempt, *, data=None):
    image = _png() if data is None else data
    assert _upload(owner, binding, snapshot, attempt, _IMAGE, image, mime="image/png", kind="image")["eof"]
    return {"messages": [{"role": "user", "content": [
        {"type": "text", "text": _SECRET}, {"type": "image", "media": {"asset_id": _IMAGE, "media_type": "image", "sources": []}},
    ]}]}


@pytest.mark.parametrize("fault", ["unavailable", "definite_failure", "blank", "unknown"])
def test_caption_unavailable_or_failed_never_sends_image_to_chat(tmp_path, monkeypatch, fault):
    def fail():
        if fault == "definite_failure":
            return httpx.Response(400, json={"error": {"message": "do not forward private provider details"}})
        if fault == "blank":
            return _http_text("   ")
        raise httpx.ReadError("do not forward private provider details")

    role = {**_VISION, "channel_id": "missing"} if fault == "unavailable" else _VISION
    with _owner(tmp_path, monkeypatch, role=role, respond=fail) as (owner, *_, seen, _roles):
        binding = _binding("vision-failure", kind="interactive")
        snapshot = _bind(owner, binding, _ROUTE)
        inputs = _stage_image(owner, binding, snapshot, "original")
        _submit(owner, binding, snapshot, "original", inputs=inputs)
        events, receipt = _finished(owner, binding, snapshot, "original")
        if fault == "unknown":
            assert [host for host, _ in seen] == ["vision.example"]
            assert events[-1]["error"]["code"] == "furnace.result_unknown"
        else:
            assert [host for host, _ in seen] == (["main.example"] if fault == "unavailable" else ["vision.example", "main.example"])
            assert events[-1]["type"] == "task.completed" and not _has_image(seen[-1][1])
            assert "Image description unavailable" in json.dumps(seen[-1][1])
        assert "private provider details" not in json.dumps(receipt)
        assert len([item for item in events if item["type"] == "task.started"]) == 1
        records = receipt["model_requests"]["requests"]
        assert receipt.get("vision_request_ids", []) == [row["request_id"] for row in records if row["channel_ref"] == "vision"]
        if fault == "definite_failure":
            retired, retire = Event(), owner._retire

            def note_retirement(attempt):
                retire(attempt)
                retired.set()

            monkeypatch.setattr(owner, "_retire", note_retirement)
            assert _call(owner, binding, "ack", snapshot_id=snapshot, attempt_id="original",
                terminal_receipt=receipt["terminal_receipt"]) == {"acknowledged": True}
            assert retired.wait(2)
            readback = _call(owner, binding, "read", snapshot_id=snapshot, attempt_id="original", cursor=receipt["next_cursor"], wait_ms=0)
            assert readback["model_requests"] == receipt["model_requests"]
            assert readback["vision_request_ids"] == receipt["vision_request_ids"]


def test_specialist_grant_is_neither_callable_nor_added_to_task_and_bind_replays_frozen(tmp_path, monkeypatch):
    with _owner(tmp_path, monkeypatch) as (owner, *_, seen, roles):
        binding = _binding("enabled-vision", kind="interactive")
        body = {"catalog_generation": 1, "routes": [{"channel_id": "a", "model_id": "m", "operation": "chat"}]}
        receipt = _call(owner, binding, "bind", **body)
        assert receipt["vision_meter_route"] == {"provider": "mock", "channel_ref": "vision", "model_ref": "lens"}
        snapshot = receipt["snapshot_id"]
        with pytest.raises(FurnaceError, match="route_unavailable"):
            _submit(owner, binding, snapshot, "forged-vision", operation=Operation.IMAGE_UNDERSTANDING, channel="vision", model="lens")
        repeated = _stage_image(owner, binding, snapshot, "repeat-expansion")
        repeated["messages"][0]["content"] *= 17
        with pytest.raises(FurnaceError, match="invalid_request"):
            _submit(owner, binding, snapshot, "repeat-expansion", inputs=repeated)
        _submit(owner, binding, snapshot, "text-only")
        events, facts = _finished(owner, binding, snapshot, "text-only")
        assert [host for host, _ in seen] == ["main.example"] and "vision_request_ids" not in facts
        assert events[-1]["type"] == "task.completed"
        roles["vision"] = {"enabled": False}
        assert _call(owner, binding, "release", snapshot_id=snapshot) == {"released": True}
        assert _call(owner, binding, "bind", **body) == receipt
        roles["vision"] = dict(_VISION)
        task = _binding("separate-task")
        exact = _call(owner, task, "bind", **body)
        assert exact.keys() == {"snapshot_id"}
        inputs = _stage_image(owner, task, exact["snapshot_id"], "unaltered")
        with pytest.raises(FurnaceError, match="invalid_request"):
            _submit(owner, task, exact["snapshot_id"], "unaltered", inputs=inputs)
        assert len(seen) == 1


@pytest.mark.parametrize("stop", ["cancel", "deadline", "revocation"])
def test_async_caption_chain_keeps_original_scope_and_does_not_launch_main_after_stop(tmp_path, monkeypatch, stop):
    entered, release = Event(), Event()

    def held():
        entered.set()
        assert release.wait(5)
        return _http_text(_CAPTION)

    with _owner(tmp_path, monkeypatch, respond=held) as (owner, _core, gate, *_fixture, seen, _roles):
        binding = _binding("stopped-caption", kind="interactive")
        snapshot = _bind(owner, binding, _ROUTE)
        inputs = _stage_image(owner, binding, snapshot, "original")
        checks = []

        def checkpoint(*, payload, timeout_seconds, **_):
            assert 0 < timeout_seconds <= 2
            checks.append(payload)
            return {"allowed": len(checks) == 1 or stop != "revocation"}

        gate.request = checkpoint
        timeout_ms = 1000 if stop == "deadline" else 5000
        try:
            accept = _submit(owner, binding, snapshot, "original", inputs=inputs, timeout_ms=timeout_ms)
            assert accept == {"attempt_id": "original", "state": "accepted"} and entered.wait(2)
            assert [(host, _has_image(body)) for host, body in seen] == [("vision.example", True)]
            assert _submit(owner, binding, snapshot, "original", inputs=inputs, timeout_ms=timeout_ms) == accept
            if stop == "cancel":
                cancel = _call(owner, binding, "cancel", snapshot_id=snapshot, attempt_id="original")
                assert cancel == {"cancel_requested": True, "physical_done": False}
            if stop != "revocation":
                _, pending = _finished(owner, binding, snapshot, "original", physical=False)
                assert pending["physical_done"] is False and "model_requests" not in pending
        finally:
            release.set()
        events, receipt = _finished(owner, binding, snapshot, "original")
        code = {"cancel": "TASK-CANCELLED", "deadline": "furnace.result_unknown", "revocation": "furnace.authority_revoked"}[stop]
        assert events[-1]["error"]["code"] == code and receipt["physical_done"]
        assert [host for host, _ in seen] == ["vision.example"]
        assert checks == [{"version": 1, "binding": binding, "snapshot_id": snapshot, "attempt_id": "original"}] * (
            2 if stop == "revocation" else 1)
