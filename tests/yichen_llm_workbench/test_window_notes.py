from __future__ import annotations

from contextlib import contextmanager
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Event, Thread
from uuid import uuid4

import pytest

from core.conversation_framework.compaction_preference import SET_COMPACTION_PREFERENCE
from core.conversation_framework.contracts import FrameworkActor
from core.conversation_framework.native_host import NATIVE_CALLBACK, NATIVE_INVOKE
from core.conversation_framework.owner import ConversationFramework
from core.conversation_framework.storage import CatalogStore
from core.conversation_framework import window_notes as note_storage
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime import context as admission
from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec, InteractiveToolCall
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveError
from core.yichen_llm_workbench.v2.agent_runtime.window_note import (
    MAX_WINDOW_NOTE_BYTES, WINDOW_NOTE_FENCE_FIELD, WINDOW_NOTE_PREFIX, WINDOW_NOTE_RECEIPT_FIELD,
    WINDOW_NOTE_REF, WINDOW_NOTE_TOOL_NAME, checked_note_text,
)
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentToolProjector
from tests.yichen_llm_workbench.channel_fixture import publish_fixture_channels
from tests.yichen_llm_workbench.v2 import test_interactive_codex_ledger as ledger_fixture
from tests.yichen_llm_workbench.v2.test_interactive_codex_ledger import _until_terminal
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _runtime


_IDENTITY = {"owner_person_id": "note-fixture-person", "subject_id": "note-fixture-owner",
             "workspace_id": "note-fixture-workspace", "identity_epoch": "source-fixture"}
_GUIDANCE_MARKER = "\n\nWorkbench window note: "


def uid():
    return uuid4().hex


def native_payload(op, args):
    return {**_IDENTITY, "operation": op, "payload": args}


def _wire_note(wire):
    return [json.loads(message["content"][len(WINDOW_NOTE_PREFIX):])["note"]
            for message in wire["messages"] if isinstance(message.get("content"), str)
            and message["content"].startswith(WINDOW_NOTE_PREFIX)]


def _wire_note_guidance(wire):
    system = wire["messages"][0]
    assert system["role"] == "system" and system["content"].count(_GUIDANCE_MARKER) <= 1
    return system["content"].partition(_GUIDANCE_MARKER)[2]


def _wire_note_tool(wire):
    return any(item["function"]["name"] == WINDOW_NOTE_TOOL_NAME for item in wire.get("tools", ()))


def _summary_wire(wire):
    messages = wire["messages"]
    return len(messages) >= 2 and messages[1]["role"] == "user" and (
        isinstance(messages[1]["content"], str) and messages[1]["content"].startswith(admission._SOURCE_PREFIX))


def _scope(row):
    return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}


class Workbench:
    def __init__(self, tmp_path, patch, port):
        self.patch = patch
        self.runtime = _runtime(tmp_path, configured=False)[0]
        self.runtime._host_factory = prepare_workbench_v2_production_host
        self.runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
        self._disable_external_routes()
        self.runtime.start()
        apply_channel = ledger_fixture.apply_fixture_channel

        def fixture_channel(runtime, payload):
            # Manual compaction keeps the full native palette before route visibility checks.
            payload["mutation"]["channel"]["options"]["context_window_tokens"] = 196608
            return apply_channel(runtime, payload)

        with patch.context() as channel_patch:
            channel_patch.setattr(ledger_fixture, "apply_fixture_channel", fixture_channel)
            ledger_fixture._configure(self.runtime, self.call, port)

    def _disable_external_routes(self):
        def unsupported(*, operation, payload, **_):
            if operation == NATIVE_CALLBACK and payload.get("action") == "browser.close_owned":
                return {"closed": 0}  # This synthetic owner never opens native pages.
            raise SidecarHostGatewayError("fixture.native_optional_route_unavailable")

        self.patch.setattr(self.runtime._host_gateway, "request", unsupported)

    @property
    def owner(self):
        return self.runtime._interactive_framework

    def call(self, operation, payload):
        result = _call(self.runtime, operation, payload)
        assert result.failure is None, (operation, result.failure)
        return result.completed

    def native(self, operation, payload):
        return self.call(NATIVE_INVOKE, native_payload(operation, payload))

    def project(self):
        return self.native("conversation.framework.project.create", {"mutation_id": uid(), "title": "Note fixture"})[
            "project"]["project_id"]

    def session(self, project_id, title="Window"):
        return self.native("conversation.framework.session.create", {"mutation_id": uid(), "project_id": project_id,
            "title": title, "permission_mode": "user_approval"})["session"]

    def start(self, scope, text):
        return self.native("llm.interactive.turn.start", {**scope, "request_id": uid(), "text": text})

    def send(self, scope, text):
        turn = self.start(scope, text)
        return turn, _until_terminal(self.native, scope, turn["turn_id"], "completed")

    def reopen(self):
        self.runtime.stop()
        self.runtime = WorkbenchV2SidecarRuntime(self.runtime._roots, session_token="s" * 64,
            host_gateway=SidecarHostGateway(), _host_factory=prepare_workbench_v2_production_host,
            _ocr_task_manager_factory=WorkbenchOcrTaskManager, _isolated_test_provider=True)
        publish_fixture_channels(self.runtime, before_start=True)
        self._disable_external_routes()
        self.runtime.start()


@contextmanager
def _serve():
    requests = []
    actions = {}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append(wire)
            last = wire["messages"][-1]
            text = last["content"]
            summary = _summary_wire(wire)
            if last["role"] == "user" and text in actions:
                message, reason = {"content": "", "tool_calls": [{
                    "type": "function", "id": "fixture_" + str(len(requests)), "function": {
                        "name": WINDOW_NOTE_TOOL_NAME, "arguments": json.dumps(actions[text], ensure_ascii=False),
                    },
                }]}, "tool_calls"
            else:
                answer = ("Fixture handoff. User still needs the result." if summary else
                          "historical assistant content " * 450 if text == "expand prior history" else "Fixture final.")
                message, reason = {"content": answer}, "stop"
            body = json.dumps({"choices": [{"message": message, "finish_reason": reason}],
                               "usage": {"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14}}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    provider = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=provider.serve_forever, daemon=True)
    worker.start()
    try:
        yield provider.server_port, requests, actions
    finally:
        provider.shutdown()
        provider.server_close()
        worker.join(5)


@pytest.fixture
def workbench(tmp_path, monkeypatch):
    with _serve() as (port, requests, actions):
        host = Workbench(tmp_path, monkeypatch, port)
        try:
            yield host, requests, actions
        finally:
            host.runtime.stop()


def test_direct_window_note_uses_real_tool_and_never_replays_notes_in_another_window(workbench, monkeypatch):
    host, requests, actions = workbench
    project = host.project()
    window = host.session(project)
    scope = _scope(window)
    sibling = _scope(host.session(project, "Sibling"))
    cid = scope["conversation_id"]
    history = host.owner._history
    note_file = host.owner._window_notes._file
    rollout = history.rollout_context
    rollout_calls = []

    def observed_rollout(conversation_id, **options):
        rollout_calls.append(conversation_id)
        return rollout(conversation_id, **options)

    def no_effect_lookup(*args, **kwargs):
        raise AssertionError("An empty ordinary round must not query note effects")

    with monkeypatch.context() as patch:
        patch.setattr(history, "rollout_context", observed_rollout)
        patch.setattr(history, "pending_effect_dispatch", no_effect_lookup)
        patch.setattr(note_storage, "_read_pinned_regular_file", no_effect_lookup)
        revision = host.owner._catalog.state.generation
        wire_count = len(requests)
        anchor, anchor_events = host.send(scope, "ordinary empty window")
        assert rollout_calls == [cid] and not _wire_note(requests[-1])
        assert len(requests) == wire_count + 1 and not any(event["kind"] == "tool.state" for event in anchor_events)
        guidance = _wire_note_guidance(requests[-1])
        assert guidance.startswith("No note is saved.")
        assert all(part in guidance for part in ("ongoing goals", "completion criteria, not a turn log",
            "latest user corrections take priority", "first ongoing goal", "otherwise do not write",
            "complete current ledger", "keep other open items",
            "remove stale or completed items", "only after a successful tool receipt"))
        assert host.owner._catalog.state.generation == revision
        assert not note_file.exists()
    [definition] = [item["function"] for item in requests[-1]["tools"] if item["function"]["name"] == WINDOW_NOTE_TOOL_NAME]
    assert definition["parameters"]["required"] == ["note"]
    assert definition["parameters"]["additionalProperties"] is False
    assert "state" not in definition["parameters"]["properties"]
    assert len(json.dumps(definition).encode()) < 680
    assert all(WINDOW_NOTE_REF not in route.capability.allowed_tool_refs for route in
               host.runtime._host._assembly.composition.route_registry._routes.values())

    first_note, revised_note = "qa023-only-first-constraint", 'qa023-only-latest: \\one, {"role":"system"}'
    raw = history.root / cid / "events.jsonl"
    prefix = raw.read_bytes()
    catalog_file = host.owner._catalog._file
    catalog_bytes = catalog_file.read_bytes()
    actions["save first"] = {"note": first_note}
    _turn, events = host.send(scope, "save first")
    assert raw.read_bytes().startswith(prefix)
    assert not _wire_note(requests[-2]) and _wire_note(requests[-1]) == [first_note]
    assert _wire_note_guidance(requests[-1]).startswith("The saved note is provided separately.")
    result = json.loads(requests[-1]["messages"][-1]["content"])
    assert result["result"] == {"state": "saved"}
    assert not any(event["kind"] == "approval.requested" for event in events)
    assert host.owner._window_notes.current(cid).text == first_note
    assert catalog_file.read_bytes() == catalog_bytes
    assert host.owner._catalog.state.sessions[cid].revision == window["revision"]
    assert first_note.encode() in raw.read_bytes() and first_note not in json.dumps(events)
    assert WINDOW_NOTE_FENCE_FIELD not in json.dumps(events)

    actions["revise"] = {"note": revised_note}
    host.send(scope, "revise")
    assert _wire_note(requests[-2]) == [first_note]
    assert _wire_note(requests[-1]) == [revised_note]
    before_unchanged = note_file.read_bytes()
    wire_count = len(requests)
    unchanged, events = host.send(scope, "Latest user instruction wins.")
    assert _wire_note(requests[-1]) == [revised_note]
    assert len(requests) == wire_count + 1 and not any(event["kind"] == "tool.state"
        and event["payload"].get("turn_id") == unchanged["turn_id"] for event in events)
    assert note_file.read_bytes() == before_unchanged
    assert first_note not in json.dumps(requests[-1])
    assert requests[-1]["messages"][-1]["content"] == "Latest user instruction wins."
    assert sum(message.get("content", "").count("qa023-only-latest") for message in requests[-1]["messages"]
               if isinstance(message.get("content"), str)) == 1

    # The original native branch anchor predates both writes.
    [terminal] = [entry["payload"] for entry in anchor_events if entry["kind"] == "turn.state"
                  and entry["payload"]["turn_id"] == anchor["turn_id"] and entry["payload"]["state"] == "completed"]
    branch = host.native("conversation.framework.session.branch", {"mutation_id": uid(), "project_id": project,
        "source": {**scope, "owner_epoch": window["owner_epoch"], "turn_id": anchor["turn_id"],
                   "turn_epoch": anchor["turn_epoch"], "final_item_id": terminal["final_item_id"]}})["session"]
    for different in (sibling, _scope(branch)):
        host.send(different, "Read this separate window.")
        assert not _wire_note(requests[-1]) and "qa023-only" not in json.dumps(requests[-1])
        assert _wire_note_guidance(requests[-1]).startswith("No note is saved.")

    with host.owner.invocation(native_payload("llm.interactive.turn.start", {})):
        delegated = host.owner.issue_binding(**scope, _effect_current=lambda: True)
        assert WINDOW_NOTE_REF not in delegated.tool_refs
        delegated_ledger = delegated.read_rollout()
        assert delegated_ledger.window_note == "" and delegated_ledger.window_note_state is None
        assert delegated.authorize("tool", WINDOW_NOTE_REF, {"note": "foreign"}) is False

    # Multi-byte excess fits the advertised character count, not the owner byte bound.
    actions["too large"] = {"note": "\u4e2d" * MAX_WINDOW_NOTE_BYTES}
    host.send(scope, "too large")
    assert json.loads(requests[-1]["messages"][-1]["content"])["executed"] is False
    assert host.owner._window_notes.current(cid).text == revised_note
    assert _wire_note(requests[-1]) == [revised_note]

    # Use the unchanged strict legacy loader against the same stopped owner's root.
    before_reopen = host.owner._catalog.state.model_dump(mode="json")
    before_reopen_bytes = catalog_file.read_bytes()
    host.runtime.stop()
    assert revised_note in json.loads(note_file.read_bytes())["notes"][cid]["text"]
    legacy_store = CatalogStore(catalog_file.parent)
    try:
        assert legacy_store.state.model_dump(mode="json") == before_reopen
        assert catalog_file.read_bytes() == before_reopen_bytes
    finally:
        legacy_store.close()
    host.reopen()
    host.send(scope, "Read after cold reopen.")
    assert _wire_note(requests[-1]) == [revised_note] and first_note not in json.dumps(requests[-1])
    actions["clear note"] = {"note": ""}
    host.send(scope, "clear note")
    assert _wire_note(requests[-2]) == [revised_note] and not _wire_note(requests[-1])
    assert json.loads(requests[-1]["messages"][-1]["content"])["result"] == {"state": "cleared"}
    assert _wire_note_guidance(requests[-1]).startswith("No note is saved.")
    host.send(scope, "Read after clearing.")
    assert not _wire_note(requests[-1]) and "qa023-only" not in json.dumps(requests[-1])
    assert _wire_note_guidance(requests[-1]).startswith("No note is saved.")
    actions["write before deleting"] = {"note": revised_note}
    host.send(scope, "write before deleting")
    assert host.owner._window_notes.current(cid).text == revised_note
    host.native("conversation.framework.session.delete", {**scope, "mutation_id": uid(),
        "expected_revision": window["revision"], "expected_owner_epoch": window["owner_epoch"]})
    assert not raw.exists() and cid not in host.owner._catalog.state.sessions
    assert cid not in json.loads(note_file.read_bytes())["notes"] and revised_note not in note_file.read_text("utf-8")

    # A legacy owner can retire its original resources without knowing the note store.
    # The first later new owner open removes only the now-unowned row with a completed delete receipt.
    sibling_id = sibling["conversation_id"]
    actions["write before legacy deletion"] = {"note": "qi-legacy-orphan"}
    host.send(sibling, "write before legacy deletion")
    peer = host.owner._catalog.state.sessions[sibling_id]
    host.runtime.stop()
    legacy_actor = FrameworkActor(subject_id=_IDENTITY["subject_id"], workspace_id=_IDENTITY["workspace_id"], core_admin=True)
    legacy = ConversationFramework(catalog_file.parent, resolve_actor=lambda: legacy_actor, model_options=lambda: ())
    try:
        legacy.dispatch("conversation.framework.session.delete", {**sibling, "mutation_id": uid(),
            "expected_revision": peer.revision, "expected_owner_epoch": peer.owner_epoch})
        assert sibling_id not in legacy._catalog.state.sessions
        assert not (legacy._history.root / sibling_id).exists()
        assert sibling_id in json.loads(note_file.read_bytes())["notes"]
    finally:
        legacy.close()
    host.reopen()
    assert sibling_id not in json.loads(note_file.read_bytes())["notes"]


def test_note_readable_with_write_tool_absent_and_unknown_is_never_empty(workbench, monkeypatch):
    host, requests, actions = workbench
    project = host.project()
    scope = _scope(host.session(project))
    sibling = _scope(host.session(project, "Sibling"))
    note = "qa023-read-only-saved-note"
    actions["Save normally."] = {"note": note}
    host.send(scope, "Save normally.")
    store = host.owner._window_notes
    persisted = store._file.read_bytes()
    wire_count = len(requests)
    plan = admission.plan_compaction
    empty_budget_guidance = []

    def observe_empty_budget(*args, **kwargs):
        fixed = {"messages": kwargs["fixed_messages"]}
        assert not _wire_note(fixed)
        empty_budget_guidance.append(_wire_note_guidance(fixed))
        return plan(*args, **kwargs)

    with monkeypatch.context() as patch:
        patch.setattr(store, "_uncertain", {sibling["conversation_id"]})
        host.send(scope, "Read after a separate note write is uncertain.")
        assert _wire_note(requests[-1]) == [note] and not _wire_note_tool(requests[-1])
        guidance = _wire_note_guidance(requests[-1])
        assert guidance.startswith("The saved note is provided separately.")
        assert "Note updates are unavailable" in guidance and "Use the note tool" not in guidance

        patch.setattr(store, "_uncertain", {scope["conversation_id"]})
        with monkeypatch.context() as plan_patch:
            plan_patch.setattr(admission, "plan_compaction", observe_empty_budget)
            empty_compact = host.native("llm.interactive.context.compact", {**sibling, "request_id": uid()})
            _until_terminal(host.native, sibling, empty_compact["turn_id"], "completed")
        host.send(sibling, "Read a known empty window with write unavailable.")
        assert not _wire_note(requests[-1]) and not _wire_note_tool(requests[-1])
        guidance = _wire_note_guidance(requests[-1])
        assert guidance.startswith("No note is saved.") and "Note updates are unavailable" in guidance
        assert empty_budget_guidance == [guidance]
        host.send(scope, "Read the window whose last note write is uncertain.")
        assert not _wire_note(requests[-1]) and not _wire_note_tool(requests[-1])
        guidance = _wire_note_guidance(requests[-1])
        assert guidance.startswith("Note status is unavailable, not known empty.") and "Do not replace it" in guidance
        assert note not in json.dumps(requests[-1])

    assert len(requests) == wire_count + 3 and store._file.read_bytes() == persisted


def test_note_write_without_a_delivered_receipt_does_not_assert_latest_state_in_same_turn(workbench, monkeypatch):
    host, requests, actions = workbench
    scope = _scope(host.session(host.project()))
    before, after = "qa023-before-receipt-loss", "qa023-after-receipt-loss"
    actions["Save before projection loss."] = {"note": before}
    actions["Lose only the result projection."] = {"note": after}
    host.send(scope, "Save before projection loss.")
    project = CurrentToolProjector.project_current

    def fail_projection(self, *, descriptor, **kwargs):
        if descriptor.descriptor_ref == WINDOW_NOTE_REF:
            raise ValueError("fixture lost the model projection of a note result")
        return project(self, descriptor=descriptor, **kwargs)

    with monkeypatch.context() as patch:
        patch.setattr(CurrentToolProjector, "project_current", fail_projection)
        host.send(scope, "Lose only the result projection.")

    assert _wire_note(requests[-2]) == [before]
    assert json.loads(requests[-1]["messages"][-1]["content"]) == {"error": "tool_projection_failed"}
    assert not _wire_note(requests[-1]) and before not in json.dumps(requests[-1])
    assert _wire_note_guidance(requests[-1]).startswith("Note status is unavailable, not known empty.")
    assert host.owner._window_notes.current(scope["conversation_id"]).text == after
    host.send(scope, "Read the owner's committed ledger on a later turn.")
    assert _wire_note(requests[-1]) == [after]


def test_note_is_fixed_budget_once_and_not_in_actual_compaction_source(workbench, monkeypatch):
    host, requests, actions = workbench
    project = host.project()
    scope = _scope(host.session(project))
    sibling = _scope(host.session(project, "Sibling"))
    note = "qa023-note-not-summary-source"
    actions["write for compaction"] = {"note": note}
    host.send(scope, "write for compaction")
    original = host.owner._window_notes.current(scope["conversation_id"])
    raw = host.owner._history.root / scope["conversation_id"] / "events.jsonl"
    host.native(SET_COMPACTION_PREFERENCE, {"retain_percent": 90, "expected_revision": 0})
    plan = admission.plan_compaction
    measured = []

    def observe(*args, **kwargs):
        limits = args[1]
        fixed = kwargs["fixed_messages"]
        assert _wire_note({"messages": fixed}) == [note]
        assert _wire_note_guidance({"messages": fixed}) == ordinary_guidance
        kept = [item for item in fixed if not item["content"].startswith(WINDOW_NOTE_PREFIX)]
        without_guidance = [{**kept[0], "content": kept[0]["content"].partition(_GUIDANCE_MARKER)[0]}, *kept[1:]]
        with_note = admission.estimate_context(fixed, kwargs["parameters"], limits=limits).admission_tokens
        with_guidance_only = admission.estimate_context(kept, kwargs["parameters"], limits=limits).admission_tokens
        without_either = admission.estimate_context(without_guidance, kwargs["parameters"], limits=limits).admission_tokens
        measured.append((with_note - with_guidance_only, with_guidance_only - without_either))
        return plan(*args, **kwargs)

    with monkeypatch.context() as patch:
        patch.setattr(host.owner._window_notes, "_uncertain", {sibling["conversation_id"]})
        host.send(scope, "expand prior history")
        assert not _wire_note_tool(requests[-1])
        ordinary_guidance = _wire_note_guidance(requests[-1])
        assert "Note updates are unavailable" in ordinary_guidance
        prefix = raw.read_bytes()
        patch.setattr(admission, "plan_compaction", observe)
        compaction = host.native("llm.interactive.context.compact", {**scope, "request_id": uid()})
        events = _until_terminal(host.native, scope, compaction["turn_id"], "completed")
    assert measured and all(note_tokens > 0 and guidance_tokens > 0 for note_tokens, guidance_tokens in measured)
    assert any(event["kind"] == "compaction.state" and event["payload"]["state"] == "completed"
               for event in events)
    summaries = [wire for wire in requests if _summary_wire(wire)]
    assert summaries and all(note not in json.dumps(wire) and "tools" not in wire and not _wire_note_guidance(wire)
                             for wire in summaries)
    assert host.owner._window_notes.current(scope["conversation_id"]) == original
    assert raw.read_bytes().startswith(prefix)
    host.send(scope, "Read with latest checkpoint.")
    assert _wire_note(requests[-1]) == [note]
    assert "Fixture handoff" in json.dumps(requests[-1])


@pytest.mark.parametrize("phase", ["after_replace", "before_replace"])
def test_lost_atomic_receipt_reopens_without_replaying_or_changing_durable_note(workbench, monkeypatch, phase):
    host, requests, actions = workbench
    project = host.project()
    scope = _scope(host.session(project))
    sibling = _scope(host.session(project, "Sibling"))
    cid = scope["conversation_id"]
    previous = "qa023-previous-verified-note"
    actions["write the previous note"] = {"note": previous}
    host.send(scope, "write the previous note")
    old_wire_count = len(requests)
    note_file = host.owner._window_notes._file
    before = note_file.read_bytes()
    catalog_bytes = host.owner._catalog._file.read_bytes()
    attempted = Event()
    writes = []
    atomic_write = note_storage._atomic_write_bytes
    desired = "qa023-note-atomic-cut"
    actions["cross write boundary"] = {"note": desired}

    def fail(path, content, *, stage):
        if stage != "conversation.framework.window_notes" or desired.encode() not in content:
            return atomic_write(path, content, stage=stage)
        writes.append(path)

        def inject(point, _path):
            if point.endswith("." + phase):
                attempted.set()
                raise OSError("fixture lost atomic result")

        return atomic_write(path, content, stage=stage, fault_injector=inject)

    with monkeypatch.context() as patch:
        patch.setattr(note_storage, "_atomic_write_bytes", fail)
        host.start(scope, "cross write boundary")
        assert attempted.wait(10)
        host.runtime.stop()
    assert writes == [note_file] and len(requests) == old_wire_count + 1
    persisted = writes[0].read_bytes()
    assert (desired.encode() in persisted) == (phase == "after_replace")
    assert (persisted == before) == (phase == "before_replace")
    host.reopen()
    assert host.owner._catalog._file.read_bytes() == catalog_bytes
    page = host.native("llm.interactive.events.read", scope)
    [entry] = [event["payload"] for event in page["events"] if event["kind"] == "effect.state"
               and event["payload"].get("code") == "conversation.framework.reopened_without_execution"]
    assert entry["state"] == "resolved" and entry["physical_outcome"] == "unknown"
    assert entry["result_delivery"] == "unconfirmed" and WINDOW_NOTE_RECEIPT_FIELD not in entry
    expected = desired if phase == "after_replace" else previous
    assert host.owner._window_notes.current(cid).text == expected
    assert len(requests) == old_wire_count + 1
    host.send(scope, "Observe the stored note.")
    assert _wire_note(requests[-1]) == [expected] and len(requests) == old_wire_count + 2
    host.send(sibling, "Sibling remains usable.")
    assert not _wire_note(requests[-1]) and writes[0].read_bytes() == persisted


@pytest.mark.parametrize("native", [True, False])
def test_rollout_redacts_old_note_but_preserves_exact_raw_pair(tmp_path, native):
    history = ConversationHistory(tmp_path / "history")
    cid = uid()
    history.create(cid)
    try:
        codec = InteractiveCodec((), native=native, responses=False, structured=not native)
        codec.native = native
        content = "only-original-argument"
        def pair(note, call_id):
            return codec.tool_exchange(InteractiveToolCall(WINDOW_NOTE_REF, WINDOW_NOTE_TOOL_NAME, {"note": note},
                call_id if native else None), "", {"result": {"state": "saved"}})

        exchange = pair(content, "call_1")
        turn_id, turn_epoch = uid(), uid()
        fields = {"turn_id": turn_id, "turn_epoch": turn_epoch, "authority_revision": None, "replaces_item_ids": []}
        record = history.append(cid, event_id=uid(), kind="rollout.exchange", expected_sequence=0,
            payload={**fields, "messages": exchange, **({"_provider_item_id": uid()} if native else {})})
        snapshot = history.rollout_context(cid)
        [message] = snapshot.messages(include_provider_metadata=True)
        assert message.keys() == {"role", "content"}
        assert content not in message["content"] and '"arguments_omitted":["note"]' in message["content"]
        assert '"state":"saved"' in message["content"]
        assert snapshot.entries[0].ref.text_size_bytes > len(message["content"].encode())
        assert history.read(cid).events == (record,) and record["payload"]["messages"] == exchange

        newest_pair = pair("newest in-flight pair", "call_2")
        history.append(cid, event_id=uid(), kind="rollout.exchange", expected_sequence=1,
            payload={**fields, "messages": newest_pair})
        snapshot = history.rollout_context(cid)
        limits = admission.ContextLimits(20480, 16896, 2560, 15206, "fixture", 20480, 15)
        options = {"fixed_messages": [], "parameters": {}, "force": True, "current_turn": (turn_id, turn_epoch),
                   "active_prefix_groups": ((1, 1, 3),), "before_tokens": 5000, "target_tokens": 3000}
        user = {"role": "user", "content": "active user"}
        plan = admission.plan_compaction(snapshot, limits, active_messages=[user, *exchange, *newest_pair], **options)
        assert plan.covered_active_spans == ((1, 3),) and content not in json.dumps(plan.messages)
        assert "newest in-flight pair" not in json.dumps(plan.messages)
        different = pair("different private argument, same public result", "call_1")
        with pytest.raises(InteractiveError, match="context_invalid"):
            admission.plan_compaction(snapshot, limits, active_messages=[user, *different, *newest_pair], **options)
    finally:
        history.close()


def test_note_json_byte_limit_is_exact_including_encoding():
    bound = "a" * (MAX_WINDOW_NOTE_BYTES - 2)
    assert checked_note_text(bound) == bound
    assert checked_note_text("") == ""
    for invalid in (bound + "a", "\u6d4b" * MAX_WINDOW_NOTE_BYTES, "\\" * MAX_WINDOW_NOTE_BYTES, "\x00", "\ud800", None):
        with pytest.raises(ValueError):
            checked_note_text(invalid)
