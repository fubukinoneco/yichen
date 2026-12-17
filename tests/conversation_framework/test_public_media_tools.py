from base64 import b64decode
from hashlib import sha256
import json
from types import SimpleNamespace

import httpx
import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework import public_media_tools as media_tools
from core.web_search.public_media import PublicMedia, PublicMediaError
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired
from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF
from tests.conversation_framework.test_attachment_delivery import ATTACH, _attempt, _final
from tests.conversation_framework.test_design_documents import _create
from tests.conversation_framework.test_design_materials import _list as design_materials
from tests.conversation_framework.test_design_public_materials import _png
from tests.conversation_framework.test_local_history import conversation
from tests.conversation_framework.test_public_web_consent import _binding, _events, _resolution, _resolve, _session, RESOLVE
from tests.fixtures.rel022_conversation_sources import IDENTITY, opened, scope, uid


TOOL = media_tools.PUBLIC_MEDIA_REF
PAGE = "https://museum.example.edu/gallery"
VIDEO = "https://static.example.edu/clip.mp4"
IMAGE = "https://static.example.edu/map.png"
FIND = {"action": "discover", "url": PAGE}


class _SiteGateway:
    def __init__(self):
        self.calls = []
        self.generation = 7
        self.download_blocked = False

    def request(self, **request):
        assert request["parent_request_id"] == "conversation-framework-native"
        assert request["operation"] == "conversation.framework.native"
        envelope = request["payload"]
        assert {key: envelope[key] for key in IDENTITY} == IDENTITY
        assert envelope["action"] == "browser.public_media_policy"
        payload = envelope["payload"]
        assert set(payload) == {"url", "purpose"}
        assert payload["purpose"] in {"discover", "download"}
        self.calls.append((payload["purpose"], payload["url"]))
        if self.download_blocked and payload["purpose"] == "download":
            raise FrameworkError("site_denied")
        return {"site_policy_generation": self.generation}


class _Control:
    def assert_current_authority(self, *, allow_observation):
        assert allow_observation is False

    def checkpoint_deadline(self):
        pass


def _request(arguments, attempt_ref):
    return SimpleNamespace(execution_id="interactive-" + uid(), descriptor_ref=TOOL, source_artifacts=(),
        arguments=arguments, attempt_ref=attempt_ref, idempotency_key=uid(), request_sha256="a" * 64, generation=1)


def _run(lane, binding, turn, args, attempt_ref, permit, *, request=None, live=lambda: True):
    bundle = lane.host.public_media_tool_bundle()
    # Build the actual disclosed descriptor and exercise its original backend with only fake network I/O.
    descriptor, = bundle.descriptors
    assert descriptor.descriptor_ref == TOOL
    assert descriptor.security.credential_authority_ref is None
    request = _request(args, attempt_ref) if request is None else request
    context = SimpleNamespace(assert_request=lambda seen: request == seen, execution_control=_Control,
                              is_cancelled=lambda: False)
    call = SimpleNamespace(arguments=args, descriptor_ref=TOOL)
    active = SimpleNamespace(binding=binding, execution_id=request.execution_id, **turn)

    def effect(*_, record, authorize_dispatch):
        assert authorize_dispatch()
        return bundle.backends[TOOL].execute(request, context=context)

    return media_tools.run_public_media_effect(effect, active, call, record=None, authorize_dispatch=permit, current=live)


def _tools(lane):
    lane.host._tool_options = lambda: (TOOL, WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF)


def _approval(lane, session, binding, args):
    cap = binding.authorize("tool", TOOL, args)
    assert isinstance(cap, InteractiveApprovalRequired)
    card = _events(lane, session, "requested")[-1]
    assert card["ref"] == TOOL and card["mode"] == "user_approval"
    return cap, card


def _video(size):
    header = b"\0\0\0\x18ftypisom\0\0\x02\0isommp42"
    return header + (size - len(header)).to_bytes(4, "big") + b"mdat" + bytes(size - len(header) - 8)


def test_search_consent_covers_html_discovery_but_not_an_exact_public_download(tmp_path, monkeypatch):
    gateway = _SiteGateway()
    candidates = [{"url": VIDEO, "kind": "video", "title": "Exhibit clip"}]

    def discover(url, *, check):
        check()
        assert url == PAGE
        return candidates

    monkeypatch.setattr(media_tools, "discover_public_media", discover)
    with opened(tmp_path, gateway=gateway) as lane:
        _tools(lane)
        session = _session(lane)
        binding, turn = _binding(lane, session)
        search = binding.authorize("tool", WEB_SEARCH_DESCRIPTOR_REF, {"query": "museum gallery"})
        card, = _events(lane, session, "requested")
        _resolve(lane, session, card)
        assert search.decision.result(1) and search.consume()
        assert binding.authorize("tool", TOOL, FIND) is True
        result = _run(lane, binding, turn, FIND, "attempt-" + uid(),
            lambda: binding.authorize("tool", TOOL, FIND) is True)
        assert result.payload == {"status": "candidates", "source_url": PAGE, "candidates": tuple(candidates)}
        assert len(_events(lane, session, "requested")) == 1
        assert set(gateway.calls) == {("discover", PAGE)}
        download = {"action": "import", "url": VIDEO}
        action, card = _approval(lane, session, binding, download)
        assert card["preview"] == {"operation": "public_media_download", "url": VIDEO, "destination": "conversation"}
        packet = _resolution(session, card)
        with lane.host.invocation(lane.wire(RESOLVE, packet), _control_only=True):
            with pytest.raises(FrameworkError, match="approval_denied"):
                lane.host.dispatch(RESOLVE, packet)
        assert not action.decision.done()
        _resolve(lane, session, card, "deny")
        assert action.decision.result(1) is False
        assert binding.authorize("tool", TOOL, download).reason_code == "approval_denied"
        for url in ("https://127.0.0.1/a.png", "file:///C:/temp/p.png", IMAGE + "?signature=secret"):
            assert binding.authorize("tool", TOOL, {**download, "url": url}) is False
        assert binding.authorize("tool", TOOL, {**download, "path": "x.mp4"}) is False


def test_full_still_requires_one_human_approval_and_delivers_owned_png_and_larger_mp4(tmp_path, monkeypatch):
    gateway = _SiteGateway()
    data = {IMAGE: _png(), VIDEO: _video(11 * 1024 * 1024 + 17)}
    media_calls = []

    def download(url, *, check):
        check()
        media_calls.append(url)
        return PublicMedia(url=url, mime_type="image/png" if url == IMAGE else "video/mp4",
                           name=url.rsplit("/", 1)[-1], content=data[url])

    monkeypatch.setattr(media_tools, "download_public_media", download)
    with opened(tmp_path, gateway=gateway) as lane:
        _tools(lane)
        session = _session(lane, mode="full")
        binding, turn = _binding(lane, session)
        assert binding.authorize("tool", TOOL, FIND) is True
        for url in (IMAGE, VIDEO):
            args = {"action": "import", "url": url}
            attempt_ref, _, settle = _attempt(binding, turn)
            result = _run(lane, binding, turn, args, attempt_ref, lambda: True)
            assert result.executed is False  # A dispatch boolean is not an import approval.
            approval, card = _approval(lane, session, binding, args)
            _resolve(lane, session, card)
            result = _run(lane, binding, turn, args, attempt_ref, approval.consume)
            assert result.executed and result.effect
            assert result.payload["ref"] == "artifact:" + sha256(data[url]).hexdigest()
            assert result.payload["source_url"] == url and result.payload["destination"] == "conversation"
            assert not approval.consume()
            settle("succeeded")
        assert media_calls == [IMAGE, VIDEO]
        target = scope(session)
        anchor = _final(binding, turn, "Media included in this reply.")
        [group] = lane.call(ATTACH + "list", {**target, "delivery_anchors": [anchor]})["deliveries"]
        [picture, video] = group["attachments"]
        assert picture["name"] == "map.png" and video["name"] == "clip.mp4"
        assert picture["media_ref"] == "artifact:" + sha256(data[IMAGE]).hexdigest()
        assert video["media_ref"] == "artifact:" + sha256(data[VIDEO]).hexdigest()
        exact = lane.call(ATTACH + "visual_preview", {**target, "attachment_id": video["id"],
            "offset": 11 * 1024 * 1024, "expected_sha256": sha256(data[VIDEO]).hexdigest()})
        assert b64decode(exact["bytes_base64"]) == data[VIDEO][-17:]
        stored = lane.host.attachments.owner._state(target["conversation_id"]).records
        assert [(stored[row["id"]]["public_media_mime"], stored[row["id"]]["source_url"]) for row in (picture, video)] == [
            ("image/png", IMAGE), ("video/mp4", VIDEO)]


def test_site_policy_recheck_fails_closed_and_exact_arguments_cannot_be_swapped(tmp_path, monkeypatch):
    gateway = _SiteGateway()
    downloads = []

    def download(url, *, check):
        check()
        downloads.append(url)
        gateway.generation += 1
        check()
        pytest.fail("a revoked attempt must stop before publication")

    monkeypatch.setattr(media_tools, "download_public_media", download)
    with opened(tmp_path, gateway=gateway) as lane:
        _tools(lane)
        session = _session(lane)
        binding, turn = _binding(lane, session)
        attempt, _, _ = _attempt(binding, turn)
        args = {"action": "import", "url": VIDEO}
        cap, card = _approval(lane, session, binding, args)
        _resolve(lane, session, card)
        result = _run(lane, binding, turn, args, attempt, cap.consume, request=_request({**args, "url": IMAGE}, attempt))
        assert result.executed is False and not gateway.calls
        cap, card = _approval(lane, session, binding, args)
        _resolve(lane, session, card)
        gateway.download_blocked = True
        result = _run(lane, binding, turn, args, attempt, cap.consume)
        assert result.executed is False and not downloads
        cap, card = _approval(lane, session, binding, args)
        _resolve(lane, session, card)
        gateway.download_blocked = False
        result = _run(lane, binding, turn, args, attempt, cap.consume)
        assert result.executed is False and downloads == [VIDEO]
        assert lane.call(ATTACH + "list", scope(session))["attachments"] == []


def test_design_import_uses_the_shared_controller_without_reply_attachment(tmp_path, monkeypatch):
    gateway = _SiteGateway()
    synthetic = PublicMedia(url=VIDEO, mime_type="video/mp4", name="clip.mp4", content=_video(36))

    def download(url, *, check):
        check()
        if url == IMAGE:
            raise PublicMediaError("robots_denied")
        return synthetic

    monkeypatch.setattr(media_tools, "download_public_media", download)
    with opened(tmp_path, gateway=gateway) as lane:
        entry = _create(lane)
        session = entry["session"]
        _tools(lane)
        binding, turn = _binding(lane, session)
        media_outcomes = []
        for url in (IMAGE, VIDEO):
            args = {"action": "import", "url": url}
            cap, card = _approval(lane, session, binding, args)
            assert card["preview"]["destination"] == "design_project"
            _resolve(lane, session, card)
            media_outcomes.append(_run(lane, binding, turn, args, "attempt-" + uid(), cap.consume))
        refused, successful = media_outcomes
        assert refused.payload == {"status": "unavailable", "reason": "robots_denied"} and not refused.effect
        assert successful.effect and successful.payload["ref"].startswith("att_")
        [material] = design_materials(lane, entry)
        assert all(successful.payload[key] == material[key] for key in material)
        assert material["source_url"] == VIDEO
        assert lane.call(ATTACH + "list", scope(session))["attachments"] == []


def test_normal_registered_workbench_turn_uses_the_private_tool_and_exact_download_receipt(conversation, monkeypatch):
    c = conversation
    gateway = c.runtime._interactive_framework._native_gateway
    original = gateway.request
    checks, downloads = [], []
    png = _png()

    def request(*, operation, parent_request_id, payload, timeout_seconds):
        if operation == "conversation.framework.native" and payload.get("action") == "browser.public_media_policy":
            assert parent_request_id == "conversation-framework-native"
            assert payload["subject_id"] == "local-user" and payload["identity_epoch"] == "1"
            checks.append(payload["payload"])
            return {"site_policy_generation": 1}
        return original(operation=operation, parent_request_id=parent_request_id, payload=payload,
                        timeout_seconds=timeout_seconds)

    def discover(url, *, check):
        check()
        assert url == PAGE
        return [{"url": IMAGE, "kind": "image", "title": "Museum map"}]

    def download(url, *, check):
        check()
        assert url == IMAGE
        downloads.append(url)
        return PublicMedia(url=url, mime_type="image/png", name="museum-map.png", content=png)

    monkeypatch.setattr(gateway, "request", request)
    monkeypatch.setattr(media_tools, "discover_public_media", discover)
    monkeypatch.setattr(media_tools, "download_public_media", download)
    tool_name = tool_function_name(TOOL)
    expected = "artifact:" + sha256(png).hexdigest()

    def reply(message, reason):
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}]})

    def action(wire, arguments):
        catalog = {item["function"]["name"]: item["function"] for item in wire["tools"]}
        assert "each import needs separate approval" in catalog[tool_name]["description"]
        return reply({"content": "", "tool_calls": [{"id": uid(), "type": "function", "function": {
            "name": tool_name, "arguments": json.dumps(arguments),
        }}]}, "tool_calls")

    def select_link(wire):
        assert json.loads(wire["messages"][-1]["content"])["result"]["candidates"][0]["url"] == IMAGE
        return action(wire, {"action": "import", "url": IMAGE})

    def result(wire):
        data = json.loads(wire["messages"][-1]["content"])
        assert data["executed"] and data["effect"] and data["outcome_known"]
        assert data["result"]["ref"] == expected and data["result"]["source_url"] == IMAGE
        return reply({"content": 'Museum map\n\n```yc1\n{"type":"media","ref":"' + expected + '"}\n```'}, "stop")

    c.scripts.extend((lambda wire: action(wire, FIND), select_link, result))
    target, _ = c.session("Exact public material", mode="full")
    turn_id = c.start(target, "Use the map from the public museum page in this reply.")
    card, _ = c.events(target, turn_id, "approval.requested")
    assert not downloads
    assert card["preview"] == {"operation": media_tools.DOWNLOAD_OPERATION, "url": IMAGE, "destination": "conversation"}
    c.native(RESOLVE, **target, **{key: card[key] for key in ("approval_id", "action_sha256", "permission_revision")},
             decision="approve")
    terminal, events = c.events(target, turn_id, "turn.state")
    assert terminal["state"] == "completed" and downloads == [IMAGE]
    [event] = [row for row in events if row["kind"] == "turn.state" and row["payload"] == terminal]
    anchor = {"turn_id": turn_id, "turn_epoch": terminal["turn_epoch"], "item_id": terminal["final_item_id"],
              "terminal_event_id": event["event_id"]}
    [delivery] = c.native(ATTACH + "list", **target, delivery_anchors=[anchor])["deliveries"]
    [attachment] = delivery["attachments"]
    assert attachment["media_ref"] == expected
    assert b64decode(c.native(ATTACH + "visual_preview", **target, attachment_id=attachment["id"], offset=0)["bytes_base64"]) == png
    assert {tuple(sorted(row.items())) for row in checks} == {
        (("purpose", "discover"), ("url", PAGE)), (("purpose", "download"), ("url", IMAGE))}
