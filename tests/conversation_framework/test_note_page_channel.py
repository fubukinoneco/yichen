"""Offline vendor-note ingress, page wire evidence, and Workbench artifact delivery."""

from base64 import b64decode
from hashlib import sha256
from io import BytesIO
import json
import os
from pathlib import Path, PurePosixPath
from shutil import copyfile
from traceback import format_exc
from types import SimpleNamespace
from uuid import uuid4
import xml.etree.ElementTree as ET
from zipfile import ZipFile

import httpx
import pytest
from PIL import Image

from core.conversation_framework.engineering_tools import EngineeringUnavailable
from core.conversation_framework.local_history import local_history_ref
from core.conversation_framework.native_host import NATIVE_CALLBACK, NATIVE_DIALOG_ROUTE
from core.conversation_framework.original_outputs import LIST_OUTPUTS
from core.shared.note_ooxml import NS
from core.shared.note_skill_contract import NOTE_SKILL_ID, NOTE_SKILL_VERSION
from core.shared.sequence_skill_wire import OfficialSkillMaterialPin
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveHardDenial
from core.yichen_llm_workbench.v2.browser_service_transport import BROWSER_SERVICE_HOST_OPERATION, CONVERSATION_BROWSER_HOST_ROUTE
from tests.conversation_framework.test_local_history import conversation
from tests.conversation_framework.test_note_tools import sample_notes
from tests.conversation_framework.test_user_image_attachment_furnace import image_bytes
from tests.yichen_llm_workbench.test_conversation_engineering import MODEL, REFS, _add_owned_attachment, native, start


_READ_PAGE = REFS["notes_read_page"]


def _response(message, reason):
    return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}]})


def _call_tool(wire, descriptor_ref, arguments, *, note_source=False):
    name = tool_function_name(descriptor_ref)
    functions = {tool["function"]["name"]: tool["function"] for tool in wire["tools"]}
    assert name in functions, (descriptor_ref, sorted(functions))
    if note_source:
        assert "material_ref=attachment:<id>" in functions[name]["description"]
    return _response({"content": "", "tool_calls": [{"id": uuid4().hex, "type": "function",
        "function": {"name": name, "arguments": json.dumps(arguments)}}]}, "tool_calls")


def _call_note(wire, operation, arguments):
    return _call_tool(wire, REFS["notes_" + operation], arguments, note_source=operation in {"inspect", "convert", "read_page"})


def _pngs(wire):
    prefix = "data:image/png;base64,"
    result = []
    for message in wire["messages"]:
        if isinstance(message.get("content"), list):
            for part in message["content"]:
                if part["type"] == "image_url":
                    url = part["image_url"]["url"]
                    assert url.startswith(prefix)
                    result.append(b64decode(url.removeprefix(prefix), validate=True))
    return result


def _vendor_fixture(kind):
    if kind == "samsung":
        archive = Path(__file__).resolve().parents[2] / "third_party/note-conversion/samsung/sdocx-cli-1.0.1-source.zip"
        with ZipFile(archive) as package:
            [name] = [value for value in package.namelist() if PurePosixPath(value).name == "native_body_table.sdocx"]
            return "samsung-upstream.sdocx", package.read(name), "sdocx-cli 1.0.1 native_body_table.sdocx"
    root = os.environ.get("YICHEN_NOTE_FORMAT_FIXTURES")
    filename = "huawei-real.hinote"
    if not root or not (path := Path(root) / filename).is_file():
        pytest.skip("No separately staged public Huawei format fixture.")
    data = path.read_bytes()
    assert sha256(data).hexdigest() == "e2b97eaac902997c0f3294abcbdd74190f62fb3c96760ff4ca5e85309c9e459e"
    return filename, data, "Huawei Notes Exporter public fixture 1c4c34142d40baefc1a11b96192912b6cd78f5fd"


def _record_evidence(kind, record, project, images):
    root = os.environ.get("YICHEN_NOTE_WORKBENCH_EVIDENCE")
    if not root:
        return
    directory = Path(root) / kind
    directory.mkdir(parents=True)
    for name, data in images.items():
        directory.joinpath(name).write_bytes(data)
    for name in ("album.docx", "clean.docx", "review.docx"):
        copyfile(project / name, directory / name)
    directory.joinpath("result.json").write_text(json.dumps(record, indent=2, ensure_ascii=False), encoding="utf-8")


@pytest.fixture
def workbench_notes(conversation, tmp_path, monkeypatch):
    c = conversation
    project = tmp_path / "approved-note-project"
    project.mkdir()
    framework = c.runtime._interactive_framework
    native_gateway = framework._native_gateway
    previous = native_gateway.request
    failures = []

    execute = framework._engineering.execute

    def execute_with_fixture_diagnostic(*args, **kwargs):
        try:
            return execute(*args, **kwargs)
        except EngineeringUnavailable:
            failures.append(format_exc())
            raise

    def request(*, operation, parent_request_id, payload, timeout_seconds):
        if operation == BROWSER_SERVICE_HOST_OPERATION and parent_request_id == CONVERSATION_BROWSER_HOST_ROUTE:
            if payload.get("kind") == "sequence_visibility" and payload.get("kind_group") == "engineering":
                return {"state": "current", "availability_revision": 1}
            if payload.get("kind") == "sequence_engineering_observation":
                return {"state": "observed"}
        if operation == NATIVE_CALLBACK and payload.get("action") == "directory.select":
            assert parent_request_id == NATIVE_DIALOG_ROUTE
            return {"path": str(project)}
        return previous(operation=operation, parent_request_id=parent_request_id, payload=payload,
                        timeout_seconds=timeout_seconds)

    monkeypatch.setattr(native_gateway, "request", request)
    monkeypatch.setattr(framework._engineering, "execute", execute_with_fixture_diagnostic)
    selection = c.native("conversation.framework.project.directory.select", request_id=uuid4().hex)
    row = c.native("conversation.framework.project.create", mutation_id=uuid4().hex, title="Offline note project",
                   directory_selection_ref=selection["directory_selection_ref"])["project"]
    scope, _ = c.session("Offline vendor notes", mode="full", project=row["project_id"])
    return c, scope, project, failures


@pytest.mark.parametrize(("kind", "count"), [("samsung", 1), ("huawei", 2)])
def test_workbench_vendor_note_from_attachment_to_pixels_and_two_originals(workbench_notes, kind, count):
    c, scope, project, failures = workbench_notes
    filename, data, fixture = _vendor_fixture(kind)
    attachment_id = c.add(scope, filename, data)
    from_attachment = {"attachment_id": attachment_id}
    from_album = {"path": "album.docx"}
    body = {**sample_notes(), "output_path": "clean.docx"}
    review = {"title": "Fixture review list", "output_path": "review.docx",
              "review_items": [{"kind": "unclear", "location": "Page 1", "text": "Check the selected region."}]}
    box = [5, 5, 75, 45]
    images, observations, history_cursors = {}, [], []
    answer = "[Clean copy](clean.docx)\n[Review list](review.docx)"
    request = "Organize the attached vendor note and save both editable documents."

    def observe(wire, status, *, image_name=None, page_args=None):
        message = wire["messages"][-1 if image_name is None else -2]
        assert message["role"] == "tool", message
        envelope = json.loads(message["content"])
        assert envelope["executed"] is True and envelope["outcome_known"] is True, (status, envelope, "\n".join(failures))
        result = envelope["result"]
        assert result["status"] == status, result
        assert envelope["effect"] is (status in {"converted", "exported"}), envelope
        pngs = _pngs(wire)
        if image_name is None:
            assert not pngs
        else:
            assert result["page"] == page_args["page"] and result["page_count"] == count
            assert result.get("box") == page_args.get("box")
            [pixels] = pngs
            [entry] = result["workbench_canonical_artifacts"]
            assert result["inline_attachment_refs"] == [entry["attachment_ref"]]
            assert entry["artifact"]["sha256"] == sha256(pixels).hexdigest()
            assert entry["artifact"]["size_bytes"] == len(pixels)
            with Image.open(BytesIO(pixels), formats=["PNG"]) as image:
                assert image.size == (result["width"], result["height"])
                assert any(minimum != maximum for minimum, maximum in image.convert("RGB").getextrema())
            images[image_name] = pixels
        observations.append({"provider_request": len(c.wires), "received_png": image_name, "receipt": result})
        return result

    def first(wire):
        assert not _pngs(wire)  # The vendor container is local input, never an image or raw provider asset.
        text = json.dumps(wire["messages"][-1], ensure_ascii=False)
        assert "attachment:" + attachment_id in text and filename in text
        return _call_note(wire, "inspect", {"sources": [from_attachment]})

    def convert(wire):
        result = observe(wire, "inspected")
        assert result["supported"] and result["kind"] == kind and result["inputs"][0]["name"] == filename
        return _call_note(wire, "convert", {"sources": [from_attachment], "output_path": "album.docx"})

    page_requests = [(f"page-{number:02}.png", {"source": from_album, "page": number}) for number in range(1, count + 1)]
    page_requests.append(("detail.png", {"source": from_album, "page": 1, "box": box}))

    def page_steps(index):
        def step(wire):
            if index == 0:
                result = observe(wire, "converted")
                assert result["kind"] == kind and result["page_count"] == count
            else:
                name, args = page_requests[index - 1]
                observe(wire, "page_rendered", image_name=name, page_args=args)
            if index == len(page_requests):
                return _call_note(wire, "export", body)
            return _call_note(wire, "read_page", page_requests[index][1])

        return step

    def review_step(wire):
        clean = observe(wire, "exported")
        assert clean["edition"] == "final_notes"
        return _call_note(wire, "export", review)

    def finish(wire):
        assert observe(wire, "exported")["edition"] == "review_checklist"
        return _response({"content": answer}, "stop")

    c.scripts.extend([first, convert, *(page_steps(index) for index in range(len(page_requests) + 1)), review_step, finish])
    turn = c.start(scope, request, [attachment_id])
    terminal, events = c.events(scope, turn, "turn.state")
    assert terminal["state"] == "completed" and not c.scripts, (terminal, events[-8:])
    [final] = [row["payload"] for row in events if row["kind"] == "item.completed" and row["payload"].get("text") == answer]
    output_cards = c.native(LIST_OUTPUTS, **scope, anchors=[{**{k: final[k] for k in ("turn_id", "turn_epoch", "item_id")},
                                                           "kind": "message"}])["outputs"]
    if os.name == "nt":
        assert {entry["display_name"] for entry in output_cards if entry["delivery"]} == {"clean.docx", "review.docx"}
        for entry in output_cards:
            proof = c.native("conversation.framework.attachment.visual_preview", **scope,
                             attachment_id=entry["output_ref"], original=True, offset=0)
            assert b64decode(proof["bytes_base64"], validate=True) == (project / entry["display_name"]).read_bytes()
            entry["original_readback_sha256"] = proof["sha256"]
    else:
        assert output_cards == []

    def later(wire):
        assert not _pngs(wire)
        return _call_tool(wire, local_history_ref(), {"action": "history"})

    def history_result(wire):
        assert not _pngs(wire)
        message = wire["messages"][-1]
        assert message["role"] == "tool"
        history = json.loads(message["content"])["result"]
        matches = [row for row in history["messages"] if row["text"] == request]
        if not matches:
            before = history.get("previous_before_sequence")
            assert type(before) is int and len(history_cursors) < 4
            assert not history_cursors or before < history_cursors[-1]
            history_cursors.append(before)
            c.scripts.insert(0, history_result)
            return _call_tool(wire, local_history_ref(), {"action": "history", "before_sequence": before})
        [entry] = matches
        [attachment] = entry["attachments"]
        assert attachment["filename"] == filename and attachment["attachment_id"] == attachment_id
        observations.append({"provider_request": len(c.wires), "history_message_sequence": entry["sequence"],
                             "discovered_attachment": attachment, "history_cursors": history_cursors})
        return _call_note(wire, "read_page", {"source": {"attachment_id": attachment["attachment_id"]}, "page": 1})

    def later_answer(wire):
        observe(wire, "page_rendered", image_name="no-reattach-page-01.png", page_args={"page": 1})
        return _response({"content": "Prior attachment read without reattaching."}, "stop")

    c.scripts.extend([later, history_result, later_answer])
    follow = c.start(scope, "Read page one from my earlier note without a new upload.")
    resumed, _ = c.events(scope, follow, "turn.state", cursor=events[-1]["sequence"])
    assert resumed["state"] == "completed" and not c.scripts, resumed
    assert images["detail.png"] != images["page-01.png"]
    readback = {}
    for filename_out, details in (("album.docx", None), ("clean.docx", body), ("review.docx", review)):
        path = project / filename_out
        with ZipFile(path) as archive:
            assert archive.testzip() is None
            doc = ET.fromstring(archive.read("word/document.xml"))
        words = [node.text for node in doc.findall(".//w:t", NS)]
        if details is None:
            assert len(doc.findall(".//w:drawing", NS)) == count
        else:
            assert details["title"] in words
            if "blocks" in details:
                assert doc.find(".//w:tbl", NS) is not None and doc.find(".//w:vertAlign", NS) is not None
            else:
                assert any(details["review_items"][0]["text"] in word for word in words if word)
        readback[filename_out] = {"sha256": sha256(path.read_bytes()).hexdigest(), "body_text": words}
    assert (project.parent / filename).read_bytes() == data
    upload_headers = [row["header"] for action, row in c.relay.requests
                      if action == "asset" and row["direction"] == "upload" and row["offset"] == 0]
    assert [header["sha256"] for header in upload_headers] == [sha256(image).hexdigest() for image in images.values()]
    _record_evidence(kind, {"host": "isolated Workbench sidecar, native picker callback fixture",
        "version": "0.2.3 source; no installed candidate", "model": "local HTTP response fixture; no semantic vision inference",
        "fixture": fixture, "source_filename": filename, "source_sha256": sha256(data).hexdigest(),
        "attachment_id": attachment_id, "scope": scope, "turn_ids": [turn, follow],
        "observations": observations, "project_originals": output_cards, "readback_via_zip_and_xml": readback}, project, images)


def test_vendor_render_failure_does_not_publish_or_mask_its_receipt(workbench_notes, monkeypatch):
    from core.shared.note_conversion import _svg
    from core.shared.note_conversion.inkimage.lib.core import ConversionError

    c, scope, project, failures = workbench_notes
    filename, data, _ = _vendor_fixture("samsung")
    attachment_id = c.add(scope, filename, data)
    renderer_requested = []

    def renderer_unavailable(module):
        renderer_requested.append(module)
        raise ConversionError("SVG renderer missing in the fixture", code="runtime_unavailable")

    monkeypatch.setattr(_svg, "require", renderer_unavailable)

    def convert(wire):
        return _call_note(wire, "convert", {"sources": [{"attachment_id": attachment_id}], "output_path": "album.docx"})

    def rejected(wire):
        assert not _pngs(wire)
        message = wire["messages"][-1]
        assert message["role"] == "tool"
        receipt = json.loads(message["content"])
        assert receipt["error"]["code"] == "conversation.framework.runtime_unavailable", (receipt, failures)
        assert not receipt["executed"] and not receipt["effect"] and receipt["outcome_known"]
        return _response({"content": "The renderer was unavailable, so no file was created."}, "stop")

    c.scripts.extend([convert, rejected])
    turn = c.start(scope, "Convert my attached note.", [attachment_id])
    terminal, _ = c.events(scope, turn, "turn.state")
    assert terminal["state"] == "completed" and not c.scripts, terminal
    assert renderer_requested == ["resvg_py"]
    assert not list(project.iterdir())
    backups = c.runtime._interactive_framework._engineering.backups.root
    assert not list(backups.glob(".notes-*"))
    assert (project.parent / filename).read_bytes() == data


def test_page_plan_is_same_conversation_and_explicit_for_a_note_child(native, tmp_path, monkeypatch):
    from core.conversation_framework.tools import create_agent_tool_bundle
    from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec, _ToolArgumentsRejected

    host, gateway, invoke, session = native
    scope, binding = session(None)
    _, other = session(None)
    original = tmp_path / "accepted.png"
    original.write_bytes(image_bytes("PNG", "red"))
    attachment_id, copied = _add_owned_attachment(host, gateway, invoke, scope, original)
    args = {"source": {"attachment_id": attachment_id}, "page": 1}
    alias = {"source": {"path": str(copied)}, "page": 1}
    assert binding.authorize("tool", _READ_PAGE, args) is True
    assert not other.authorize("tool", _READ_PAGE, args)
    blocked = binding.authorize("tool", REFS["notes_export"], {**sample_notes(), "output_path": str(copied.with_suffix(".docx"))})
    assert blocked == InteractiveHardDenial("protected_path")
    pin = OfficialSkillMaterialPin(package_id=NOTE_SKILL_ID, version=NOTE_SKILL_VERSION, content_pin="a" * 64)
    monkeypatch.setattr(host, "_select_agent_skill", lambda *_: SimpleNamespace(pin=pin, revision=0))
    turn = start(binding)
    admitted = []

    def launch(child, request):
        keys = {"turn_id": uuid4().hex, "turn_epoch": uuid4().hex}
        receipt = {**keys, "request_id": request.request_id, "request_sha256": "a" * 64, "action": "start",
                   "disposition": "accepted", "model_option_ref": MODEL, "text": request.text,
                   "attachment_ids": request.attachment_ids}
        child.append_event(uuid4().hex, "turn.command", receipt)
        child.transition(keys["turn_id"], "queued")
        child.append_event(uuid4().hex, "turn.state", {**keys, "state": "queued"})
        admitted.append(child)
        return receipt

    agent, = create_agent_tool_bundle(checked_at_unix_ms=1, execute_effect=None).descriptors
    codec = InteractiveCodec([agent, SimpleNamespace(descriptor_ref=_READ_PAGE)],
                             native=True, responses=False, structured=False)
    agent_name, page_name = map(tool_function_name, (agent.descriptor_ref, _READ_PAGE))

    def spawn(**options):
        proposal = {"action": "spawn", "text": "One note page", **options}
        call = codec._tool(agent_name, json.dumps(proposal), "call_1")
        if "tool_refs" in options:
            assert call.arguments["tool_refs"] == ([_READ_PAGE] if options["tool_refs"] else [])
        transcript = codec.tool_exchange(call, "", {})[0]["tool_calls"][0]["function"]
        assert json.loads(transcript["arguments"]) == proposal
        host.execute_agent_effect(binding, turn["turn_id"], uuid4().hex, call.arguments, launch=launch)
        return admitted[-1]

    for withdrawn in ([tool_function_name(REFS["notes_export"])], [page_name, _READ_PAGE]):
        with pytest.raises(_ToolArgumentsRejected):
            spawn(tool_refs=withdrawn)
    assert not admitted
    unlisted = spawn(skill_ref=pin.content_pin)
    assert all(unlisted.authorize("tool", _READ_PAGE, target) is not True for target in (args, alias))
    explicit = spawn(tool_refs=[page_name], attachment_ids=[attachment_id])
    assert explicit.authorize("tool", _READ_PAGE, args) is True
    no_skill = spawn(attachment_ids=[attachment_id])
    assert _READ_PAGE in no_skill.tool_refs and no_skill.authorize("tool", _READ_PAGE, args) is True
    assert REFS["notes_set_default"] not in no_skill.tool_refs
    denied = spawn(tool_refs=[], attachment_ids=[attachment_id])
    assert _READ_PAGE not in denied.tool_refs and denied.authorize("tool", _READ_PAGE, args) is False


def test_rendered_page_authority_is_rechecked_before_attachment_ack(native, tmp_path):
    host, gateway, invoke, session = native
    scope, binding = session(None)
    original = tmp_path / "approved.png"
    original.write_bytes(image_bytes("PNG", "blue"))
    attachment_id, _ = _add_owned_attachment(host, gateway, invoke, scope, original)
    args = {"source": {"attachment_id": attachment_id}, "page": 1}
    turn = start(binding)
    context = host._issued[binding]
    plan = host._engineering.plan(context, _READ_PAGE, args)
    policy, _ = host._tool_policy(context, _READ_PAGE, args)
    page = host.execute_engineering_effect(binding, turn_id=turn["turn_id"], ref=_READ_PAGE, arguments=args,
        plan=plan, approved_mode="allow", effect_id="page-test", is_cancelled=lambda: False,
        approval_revision=host._effect_approval_revision(policy), risk_revision=policy.review_risk_revision,
        sequence_revision=gateway.sequence_revision)
    assert page.payload["status"] == "page_rendered" and page.png.startswith(b"\x89PNG")
    page.assert_current()
    invoke("conversation.framework.attachment.remove", **scope, request_id=uuid4().hex, attachment_id=attachment_id)
    with pytest.raises(EngineeringUnavailable, match="engineering_path_changed"):
        page.assert_current()
    assert original.is_file() and not list(host._engineering.backups.root.glob(".notes-*"))
