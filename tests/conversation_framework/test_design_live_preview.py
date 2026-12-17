"""Local-only presentation via the actual streamed provider and existing write path."""

import json
from threading import Event, RLock
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.contracts import FrameworkActor, FrameworkError
from core.conversation_framework.design_documents import DESIGN_REFS
from core.conversation_framework.session_history import READ_SESSION_HISTORY, SessionHistoryRequest
from core.yichen_llm_workbench.v2.agent_runtime.contracts import READ_EVENTS
from core.yichen_llm_workbench.v2.agent_runtime.runtime import InteractiveAgentRuntime
from tests.conversation_framework import test_local_history
from tests.conversation_framework.test_design_tools import _NAMES, _OPS, _result, _target, _tools
from tests.conversation_framework.test_local_history import _MODEL, conversation


_IDENTITY = dict(owner_person_id="person-id", subject_id="local-user", workspace_id="history-workspace", identity_epoch="1")
_BODY_PREFIX = "Ephemeral sample: partial document body"
_BODY = _BODY_PREFIX + " plus the terminal suffix."
_THOUGHT = "test-only provider thought never shown"


@pytest.fixture
def streaming_channel(monkeypatch):
    original = test_local_history._row

    def row(*args, **kwargs):
        channel = original(*args, **kwargs)
        channel.options["workbench_interactive_chat_sse"] = True
        return channel

    monkeypatch.setattr(test_local_history, "_row", row)


def _chunk(delta, finish=None):
    choice = {"index": 0, "delta": delta, "finish_reason": finish}
    return ("data: " + json.dumps({"choices": [choice]}) + "\n\n").encode()


def _call_delta(action, arguments, *, first):
    function = {"arguments": arguments}
    row = {"index": 0, "function": function}
    if first:
        function["name"] = _NAMES[action]
        row.update(id="design-" + uuid4().hex, type="function")
    return {"tool_calls": [row]}


def _response(*chunks):
    return httpx.Response(200, content=b"".join((*chunks, b"data: [DONE]\n\n")),
                          headers={"Content-Type": "text/event-stream"})


class _PausedBody(httpx.SyncByteStream):
    def __init__(self, initial, terminal, waiting, resume):
        self.initial, self.terminal, self.waiting, self.resume = initial, terminal, waiting, resume

    def __iter__(self):
        yield self.initial
        self.waiting.set()
        assert self.resume.wait(15), "live check did not release the provider"
        if self.terminal is None:
            raise httpx.ReadError("fixture provider disconnect")
        yield self.terminal


def _inspect_stream(wire):
    assert wire["stream"] is True and _NAMES["inspect"] in _tools(wire)
    return _response(_chunk(_call_delta("inspect", "{}", first=True), "tool_calls"))


def _wait_preview(c, scope):
    deadline = monotonic() + 6
    cursor, revision = 0, 0
    events = []
    while monotonic() < deadline:
        page = c.native(READ_EVENTS, **scope, after_sequence=cursor, after_live_revision=revision, wait_ms=500)
        cursor, revision = page["next_sequence"], page["live_revision"]
        events.extend(page["events"])
        if "design_preview" in page:
            return page, events
    pytest.fail(f"The active design call did not deliver its private preview: {c.relay.errors}")


@pytest.mark.parametrize("conversation", [("tool_calling", "streaming")], indirect=True)
@pytest.mark.parametrize("ending", ["confirmed-write", "interrupt-before-tool", "revoke-before-tool", "provider-disconnect"])
def test_live_design_preview_is_not_a_transcript_or_document_write(streaming_channel, conversation, ending):
    c = conversation
    host = c.runtime._interactive_framework
    exact = _target(c.native(_OPS + "create", title="First fixture", mutation_id=uuid4().hex)["entry"])
    other = _target(c.native(_OPS + "create", title="Other fixture", mutation_id=uuid4().hex)["entry"])
    scope = {key: exact[key] for key in ("project_id", "conversation_id")}
    other_scope = {key: other[key] for key in scope}
    ordinary, _ = c.session("Ordinary fixture")
    display_only = ending != "confirmed-write"
    delegate = FrameworkActor("read-only-fixture", _IDENTITY["workspace_id"])
    if ending == "revoke-before-tool":
        with host.invocation({**_IDENTITY, "operation": READ_EVENTS, "payload": scope}):
            session = host._catalog.state.sessions[scope["conversation_id"]]
            host.set_grant(**scope, subject_id=delegate.subject_id, rights=frozenset({"read"}),
                           expected_revision=session.revision, registered_actor=delegate)
    waiting, resume, final_entered, final_release = Event(), Event(), Event(), Event()
    selection = []
    projection = {"format": "docx", "title": "Streaming fixture", "page_number": 1,
                  "page_title": "Section 1", "body": _BODY_PREFIX}

    def generate(wire):
        assert wire["stream"] is True and _NAMES["create_file"] in _tools(wire)
        selection.append(_result(wire)["selection_ref"])
        args = json.dumps({"selection_ref": selection[0], "format": "docx", "title": projection["title"],
                           "pages": [{"title": projection["page_title"], "body": _BODY}]})
        offset = args.index(_BODY_PREFIX) + len(_BODY_PREFIX)
        initial = _chunk({**_call_delta("create_file", args[:offset], first=True), "reasoning_content": _THOUGHT})
        terminal = (None if ending == "provider-disconnect" else
                    _chunk(_call_delta("create_file", args[offset:], first=False), "tool_calls") + b"data: [DONE]\n\n")
        return httpx.Response(200, stream=_PausedBody(initial, terminal, waiting, resume),
                              headers={"Content-Type": "text/event-stream"})

    def finish(wire):
        assert _result(wire, effect=True)["file"]["revision"] == 1
        final_entered.set()
        assert final_release.wait(15), "final-state check did not release the provider"
        return _response(_chunk({"content": "Finished only after the original tool wrote its revision."}, "stop"))

    c.scripts.extend([_inspect_stream, generate, *([] if display_only else [finish])])
    try:
        turn = c.native("llm.interactive.turn.start", **scope, request_id=uuid4().hex, text="Write a Word document",
                        model_option_ref=_MODEL)
        assert waiting.wait(10), "the test provider did not reach the open tool-argument string"
        page, events = _wait_preview(c, scope)
        assert page["design_preview"] == projection
        assert page["live_items"] == [] and c.native(_OPS + "view", **exact)["file"] is None
        for value in (selection[0], _THOUGHT, _BODY_PREFIX):
            assert value not in json.dumps(events)
        assert selection[0] not in json.dumps(page["design_preview"]) and _THOUGHT not in json.dumps(page["design_preview"])
        assert all("design_preview" not in c.native(READ_EVENTS, **target) for target in (other_scope, ordinary))

        current = c.native(READ_SESSION_HISTORY, **exact, mode="current")
        assert current["design_preview"] == projection
        followed = c.native(READ_SESSION_HISTORY, **exact, mode="follow", sequence=current["next_sequence"])
        assert followed["design_preview"] == projection and followed["events"] == []
        with host.invocation({**_IDENTITY, "operation": READ_EVENTS, "payload": scope}, _control_only=True):
            assert "design_preview" not in host.read_events(**scope)
        with host.invocation({**_IDENTITY, "operation": READ_SESSION_HISTORY, "payload": exact}):
            with pytest.raises(FrameworkError, match="session_denied"):
                host._session_history.read(SessionHistoryRequest(**{**exact, "owner_epoch": exact["owner_epoch"] + 1},
                                                                        mode="current"))
        with pytest.raises(FrameworkError, match="native_identity_changed"):
            with host.invocation({**_IDENTITY, "identity_epoch": "2", "operation": READ_EVENTS, "payload": scope}):
                pytest.fail("another identity generation entered the original native host")

        if ending == "revoke-before-tool":
            with host.invocation({**_IDENTITY, "operation": READ_EVENTS, "payload": scope}):
                session = host._catalog.state.sessions[scope["conversation_id"]]
                host.set_grant(**scope, subject_id=delegate.subject_id, rights=frozenset(), expected_revision=session.revision)
            assert "design_preview" not in c.native(READ_EVENTS, **scope)  # Provider is still paused, not terminal.
        if ending in {"revoke-before-tool", "interrupt-before-tool"}:
            c.native("llm.interactive.turn.interrupt", **scope, request_id=uuid4().hex,
                     expected_turn_id=turn["turn_id"], expected_turn_epoch=turn["turn_epoch"])
        elif not display_only:
            resume.set()
            assert final_entered.wait(10), "the original create tool did not settle"
            assert c.native(_OPS + "view", **exact)["file"]["pages"] == [{"title": "Section 1", "body": _BODY}]
        if ending != "provider-disconnect":
            cleared = c.native(READ_SESSION_HISTORY, **exact, mode="current")
            assert "design_preview" not in cleared and cleared["live_revision"] > page["live_revision"]
    finally:
        resume.set()
        final_release.set()

    result, events = c.events(scope, turn["turn_id"], "turn.state")
    assert result["state"] in {"confirmed-write": {"completed"}, "interrupt-before-tool": {"interrupted", "unknown"},
                               "revoke-before-tool": {"interrupted", "unknown"}, "provider-disconnect": {"failed", "unknown"}}[ending]
    cleared = c.native(READ_EVENTS, **scope)
    assert "design_preview" not in cleared and cleared["live_revision"] > page["live_revision"]
    assert _BODY_PREFIX not in json.dumps(events) and _THOUGHT not in json.dumps(events)
    if display_only:
        assert c.native(_OPS + "view", **exact)["file"] is None


def test_preview_observer_requires_the_current_attempt_and_exact_compiled_alias():
    ref = next(ref for ref, action in DESIGN_REFS.items() if action == "write_pages")
    name = _NAMES["write_pages"]

    def declared(alias):
        return {"tools": [{"type": "function", "function": {"name": alias}}]}

    published = []
    binding = SimpleNamespace(child=None, tool_refs=(ref,), _publish_design_preview=lambda *args: published.append(args))
    spec = SimpleNamespace(parent_execution_id=None, furnace_snapshot=object(), cli_harness=False,
                           codec=SimpleNamespace(tools={name: SimpleNamespace(descriptor_ref=ref)}))
    runtime = SimpleNamespace(model_authorized=lambda _: True)
    token = object()
    turn = SimpleNamespace(binding=binding, spec=spec, current_model_token=token, changed=RLock(),
                           turn_id="turn", turn_epoch="epoch", state="waiting_model", history_failed=False,
                           shutdown_requested=False, sealed=False)
    sink = InteractiveAgentRuntime._design_preview_sink
    assert sink(runtime, turn, token, declared("write_pages")) is None
    binding.child = object()
    assert sink(runtime, turn, token, declared(name)) is None
    binding.child = None
    current = sink(runtime, turn, token, declared(name))
    content = {"format": None, "title": "", "page_number": 2, "page_title": "", "body": "One active page"}
    current(content)
    assert published == [("turn", "epoch", (ref,), content)]
    turn.current_model_token = object()
    current(content)
    current(None)
    assert len(published) == 1
