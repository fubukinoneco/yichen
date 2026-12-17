"""Observation-side image routing. Host admission and the UI timer have separate tests."""
import base64
import threading
import time
from hashlib import sha256
from types import SimpleNamespace

from PIL import Image

from core.beichen_hub.connectors.native import NativeInteractionConnector
from core.beichen_hub.processor import capture_run_model_scope
from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter
from core.beichen_hub.prompting.vision_caption import ImageCaptionService
from core.beichen_hub.sidecar_application import _native_caption_focus_span, _validate_conversation_payload
from core.llm_core.remote_call.providers.openai.adapter import OpenAIAdapter
from tests.beichen_hub.test_native_media_qa023 import attachment_payload, frozen_test_routes, invoke_primary
from tests.beichen_hub.test_sidecar_application import (
    CaptureResponder, SidecarApplicationRuntime, SidecarRequest, SidecarRoots, _pin_test_primary_chat,
    _start_with_trusted_activity_host, conversation_request, resource_fixture,
)
from tests.beichen_hub.test_vision_caption import _Gateway


GOAL = "Watch the upper-left quadrant."


def observation_payload(path, index, session):
    prefix = "Passive observation.\n"
    attachment = attachment_payload(path, index, "image", "image/png")
    return {
        **conversation_request().payload, "text": "", "context_text": f"{prefix}{GOAL}\nNo user message.",
        "session_id": session, "context_attachments": [attachment],
        "beichen_trusted_host_scope": {"owner_id": "person-01", "principal_id": "native-principal-01",
            "workspace_id": "workspace-01", "desktop_session_id": session, "desktop_worker_generation": 1,
            "vision_observer": True},
        "vision_capture_modes": {attachment["attachment_id"]: "vision_only"},
        "activity_context": {"projection": {
            "surface": {"kind": "system_surface", "surface_id": "system:vision_control:active_poll",
                        "title": "视觉模块主动轮询"},
            "workspace": {"workspace_id": "workspace-01", "display_name": "Fixture workspace"},
            "fields": [{"key": f"vision_control.observation_{key}", "source": "system",
                        "committed_revision": None, "value": {"type": "integer", "value": offset}}
                       for key, offset in (("start", len(prefix)), ("end", len(prefix) + len(GOAL)))],
        }, "authorized_objects": []},
    }


def check_observation_frames(root, paths):
    hashes = [sha256(path.read_bytes()).hexdigest() for path in paths]
    assert len(paths) == len(set(hashes)) == 3
    results = {}
    for caption in (False, True):
        delivered = []
        for index, path in enumerate(paths, 1):
            session = f"observation-{index}"
            payload = _validate_conversation_payload(observation_payload(path, index, session),
                                                     allowed_root=root, allow_vision_capture_modes=True,
                                                     allow_vision_observer=True)
            assert not payload["attachments"]
            events = []

            def capture(event):
                events.append(event)
                return SimpleNamespace(model_dump=lambda **_: {})

            NativeInteractionConnector().submit_text(
                None, text=payload["context_text"], caption_focus_span=_native_caption_focus_span(payload),
                channel_id="chat", model_id="chat", session_id=session, workspace_id="workspace-01",
                actor_id="person-01", trusted_host_scope=payload["trusted_host_scope"], event_submitter=capture,
                attachments=payload["context_attachments"], external_event_id=f"vision-poll-{index:016x}",
            )
            event, = events
            adapter = CurrentContentAdapter()
            assert adapter.caption_observation_goal(event) == GOAL
            run, encoder = frozen_test_routes(root, event, vision=set() if caption else None, maximum=64 * 1024)
            witness = f"fixture caption {index}"
            gateway = _Gateway(text=witness)
            service = ImageCaptionService(role_settings=SimpleNamespace(), gateway=gateway)
            with capture_run_model_scope(run):
                message = service.caption_user_message(adapter.to_user_message(event), run_id=run.run_state.run_id,
                                                        invocation_id="inv-observation", observation_goal=GOAL)
            chat = invoke_primary(run, [message]).input.messages[0]
            wire = OpenAIAdapter._chat_completions_content(encoder, chat.content)
            if caption:
                assert isinstance(wire, str) and witness in wire
                (request, _, _), = gateway.calls
                parts = request.input.messages[0].content
                assert any(part.type == "text" and GOAL in part.text and "Passive observation." not in part.text
                           for part in parts)
                image, = (part for part in parts if part.type == "image")
                data = image.media.sources[0].value
            else:
                assert not gateway.calls
                data, = (item["image_url"]["url"].partition(",")[2] for item in wire if item["type"] == "image_url")
            delivered.append(sha256(base64.b64decode(data, validate=True)).hexdigest())
        assert delivered == hashes
        results["vision_role" if caption else "primary"] = delivered
    return results


def test_changing_observation_frames_reach_only_the_selected_model(tmp_path):
    paths = []
    for index, color in enumerate(("red", "green", "blue")):
        path = tmp_path / f"observation-{index}.png"
        with Image.new("RGB", (8, 8), color) as frame:
            frame.save(path)
        paths.append(path)
    check_observation_frames(tmp_path, paths)


def check_managed_observations(root, paths):
    roots = SidecarRoots.resolve(str(root / "data"), str(resource_fixture(root / "resources")))
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    try:
        uploads = roots.data_root / "uploads"
        uploads.mkdir(parents=True, exist_ok=True)
        run_ids = set()
        for index, path in enumerate(paths, 1):
            image = uploads / f"frame-{index}.png"
            image.write_bytes(path.read_bytes())
            origin = conversation_request(f"vision-poll-{index:016x}")
            session = f"vision-control-sentinel-0000000000000001-{origin.request_id}"
            request = SidecarRequest(origin.request_id, "conversation.submit", origin.trace,
                                     observation_payload(image, index, session), origin.max_output_bytes)
            accepted = CaptureResponder()
            sidecar.handle(request, accepted, threading.Event())
            assert accepted.failure is None, accepted.failure
            run_id = accepted.result["run_id"]
            poll = SidecarRequest(f"poll-readback-{index}", "conversation.poll", origin.trace,
                                  {"request_id": origin.request_id}, origin.max_output_bytes)
            deadline = time.monotonic() + 10
            while True:
                receipt = CaptureResponder()
                sidecar.handle(poll, receipt, threading.Event())
                assert receipt.failure is None, receipt.failure
                if receipt.result["status"] != "pending":
                    break
                assert time.monotonic() < deadline, "observation did not return a correlated terminal"
                time.sleep(0.025)
            assert receipt.result["status"] == "completed" and receipt.result["run_id"] == run_id
            assert run_id not in run_ids
            run_ids.add(run_id)
            assert sidecar.conversation_history.list_messages(workspace_id="workspace-01", actor_id="person-01",
                                                              session_id=session)["messages"] == []
        return {"distinct_completed_runs": len(run_ids), "visible_messages": 0, "provider": "local_placeholder"}
    finally:
        sidecar.stop()


def test_managed_observation_reaches_terminal_without_opening_a_user_conversation(tmp_path):
    source = tmp_path / "source.png"
    with Image.new("RGB", (8, 8), "green") as frame:
        frame.save(source)
    assert check_managed_observations(tmp_path, [source])["distinct_completed_runs"] == 1
