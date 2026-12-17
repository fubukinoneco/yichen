from contextlib import closing
from hashlib import sha256
import json
from time import monotonic_ns
from types import SimpleNamespace
from uuid import uuid4

import pytest
from pydantic import ValidationError

from core.conversation_framework.citations import LIST_CITATIONS, PRIVATE_CITATIONS
from core.conversation_framework.contracts import FrameworkError
from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from core.yichen_llm_workbench.sidecar_protocol import SidecarRequest
from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec, InteractiveToolCall, tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.timeline import PhysicalTiming, segment_event_id
from core.yichen_llm_workbench.v2.contracts import ToolAttemptState, ToolExecutionDisposition, _thaw_json_containers
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentToolProjector
from core.yichen_llm_workbench.v2.task_runtime_web_body import project_web_body_open, web_body_snapshot
from core.yichen_llm_workbench.v2.tools.web import (
    WEB_OPEN_DESCRIPTOR_REF, WEB_OPEN_PROJECTOR_REF, WEB_SEARCH_DESCRIPTOR_REF,
)


_URL = "https://example.test/report/article"
_BODY = "A distinct public body, not renderer data."
_OPEN = SimpleNamespace(descriptor_ref=WEB_OPEN_DESCRIPTOR_REF, output_projector_ref=WEB_OPEN_PROJECTOR_REF,
                        output_projector_revision=1)


def _uid():
    return uuid4().hex


def _sha(text):
    return sha256(text.encode("utf-8")).hexdigest()


def _ref(url):
    return "web-source:" + _sha(url)


def _marker(ref=None):
    return "[[cite:" + (ref or _ref(_URL)) + "]]"


def _packet(operation, payload, **identity):
    return {"owner_person_id": "person", "subject_id": "desktop-principal", "workspace_id": "workspace",
            "identity_epoch": "login", "operation": operation, "payload": payload, **identity}


def _call(host, operation, payload, **identity):
    with host.invocation(_packet(operation, payload, **identity)) as invocation:
        return host.dispatch(invocation.operation, invocation.payload)


def _session(host):
    return _call(host, "conversation.framework.session.create",
                 {"mutation_id": _uid(), "project_id": None, "title": "Citation fixture"})["session"]


def _scope(session):
    return {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}


@pytest.fixture
def owner(tmp_path):
    refs = [WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF]

    def no_external(**_args):
        raise AssertionError("Read-only citation projection must not request a native effect")

    def open_host():
        return closing(NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path / "private"),
            model_options=lambda: (), tool_options=lambda: tuple(refs),
            gateway=SimpleNamespace(request=no_external), enable_plugin_mcp=False))

    return open_host, refs


class _Turn:
    def __init__(self, host, session, *, direct=True):
        self.scope = _scope(session)
        self.turn = {"turn_id": _uid(), "turn_epoch": _uid()}
        with host.invocation(_packet("conversation.framework.agent.view", {})):
            self.binding = host.issue_binding(**self.scope, **({} if direct else {"_effect_current": lambda: True}))
        self._append("turn.command", {"action": "start", "request_id": _uid(), "disposition": "accepted"})

    def _append(self, kind, payload, event_id=None):
        uid = _uid() if event_id is None else event_id
        self.binding.append_event(uid, kind, {**self.turn, **payload})
        return uid

    def open(self, *, native=True, requested=_URL, final=_URL, body=_BODY, physical="succeeded",
             descriptor=WEB_OPEN_DESCRIPTOR_REF, attach_exchange=True):
        call_id = _uid()
        timing = PhysicalTiming.tool(call_id, _uid(), self.turn["turn_id"], self.turn["turn_epoch"])
        dispatch = timing.marker
        self._append("effect.state", {"effect_id": "attempt-" + dispatch["tool_attempt_id"],
            "state": "dispatching", "timing": [dispatch]}, event_id=segment_event_id(dispatch))
        timing.observe(monotonic_ns(), monotonic_ns())
        fact = timing.settle(physical)
        self._append("effect.state", {"effect_id": "attempt-" + dispatch["tool_attempt_id"],
            "state": "observed", "timing": [fact]}, event_id=segment_event_id(fact))
        self._append("tool.state", {"effect_id": call_id, "call_id": call_id, "descriptor_ref": descriptor,
                                    "state": "completed"})
        self._append("item.completed", {"item_type": "tool_result", "item_id": _uid(), "call_id": call_id,
                                        "descriptor_ref": descriptor, "status": "completed"})
        if not attach_exchange:
            return
        payload = {"disposition": "succeeded", "final_url": final, "source_identity_ref": _ref(final),
                   "content_sha256": _sha(body), "normalized_text": body, "direct_read_baseline": True,
                   "parser_input_truncated": False, "body_coverage": 1.0}
        source, model_text, _ = web_body_snapshot(payload)
        output = CurrentToolProjector().project_current(descriptor=_OPEN, outcome=SimpleNamespace(
            result_ref="current-web-result:" + "a" * 64, state=ToolAttemptState.SUCCEEDED,
            disposition=ToolExecutionDisposition.EXECUTED_NO_EFFECT, executed=True, effect=False, outcome_known=True,
            error=None, payload=project_web_body_open(payload, source, model_text, artifact=None, storage_status="saved")))
        arguments = {"url": requested} if descriptor == WEB_OPEN_DESCRIPTOR_REF else {"query": "citation"}
        call = InteractiveToolCall(descriptor, tool_function_name(descriptor), arguments, _uid() if native else None)
        codec = InteractiveCodec((_OPEN,), native=native, responses=False, structured=False)
        self._append("rollout.exchange", {"messages": codec.tool_exchange(call, "", _thaw_json_containers(output)),
                                          "replaces_item_ids": [],
                                          "authority_revision": self.binding.authority_revision})

    def finish(self, text, *, state="completed", channel="final_answer", seal=True, split=False):
        item_id = _uid()
        parts = (text[:len(text) // 2], text[len(text) // 2:]) if split else (text,)
        for index, part in enumerate(parts):
            self._append("item.completed", {"item_id": item_id, "item_type": "assistant_message", "channel": channel,
                "text": part, "part_index": index, "complete": index == len(parts) - 1})
        terminal = _uid()
        if seal:
            self._append("turn.state", {"state": state, "final_item_id": item_id}, event_id=terminal)
        return {**self.turn, "item_id": item_id, "terminal_event_id": terminal, "text_sha256": _sha(text)}


@pytest.mark.parametrize("native", (True, False))
def test_private_native_citation_projects_only_the_exact_final_anchor_and_cold_reopens(owner, native):
    open_host, _ = owner
    with open_host() as host:
        session = _session(host)
        turn = _Turn(host, session)
        turn.open(native=native)
        anchor = turn.finish("Actual paragraph. " + _marker(), split=True)
        request = {**turn.scope, "anchors": [{**anchor, "text_sha256": "0" * 64}, anchor]}
        hits = {"citations": [{"anchor": 1, "source_ref": _ref(_URL), "url": _URL}]}
        runtime = WorkbenchV2SidecarRuntime.__new__(WorkbenchV2SidecarRuntime)
        runtime._interactive_framework = host
        results, failures = [], []
        responder = SimpleNamespace(complete=results.append, fail=failures.append)
        runtime.handle(SidecarRequest(_uid(), NATIVE_INVOKE, {}, _packet(LIST_CITATIONS, request), 1024 * 1024),
                       responder, None)
        assert (results, failures) == ([hits], [])
        with host.invocation(_packet(LIST_CITATIONS, request)):
            public = json.dumps(host.read_events(**turn.scope))
        assert PRIVATE_CITATIONS not in public and _BODY not in public and _URL not in public
        terminal, = host._history.events_by_id(turn.scope["conversation_id"], (anchor["terminal_event_id"],))
        private = terminal["payload"][PRIVATE_CITATIONS]
        assert set(private) == {"scope", "text_sha256", "sources"}
        assert _URL not in json.dumps(private) and _BODY not in json.dumps(private)
        with pytest.raises(FrameworkError, match="native_operation_denied"):
            host.dispatch(LIST_CITATIONS, request)
        with pytest.raises(FrameworkError, match="native_operation_denied"):
            with host.invocation(_packet(LIST_CITATIONS, request), _control_only=True):
                pytest.fail("This projection is not a control operation")
        with pytest.raises(FrameworkError, match="native_identity_changed"):
            _call(host, LIST_CITATIONS, request, identity_epoch="not-current")
        with pytest.raises(ValidationError):
            _call(host, LIST_CITATIONS, {**request, "anchors": [{**anchor, "url": _URL}]})

    with open_host() as reopened:
        assert _call(reopened, LIST_CITATIONS, request, identity_epoch="new-login") == hits
        assert not reopened._native_cleanup_scanned
    with open_host() as different_person:
        assert _call(different_person, LIST_CITATIONS, request, owner_person_id="different") == {"citations": []}


@pytest.mark.parametrize("case", (
    "search", "redirect", "query", "fragment", "private", "no_body", "unknown_tool", "missing_exchange", "ambiguous",
    "commentary", "unfinished", "cancelled", "scripted", "code", "escaped", "old_turn",
))
def test_unsupported_or_unconfirmed_sources_never_get_a_citation(owner, case):
    open_host, _ = owner
    with open_host() as host:
        session = _session(host)
        turn = _Turn(host, session, direct=case != "scripted")
        url = {"query": _URL + "?", "fragment": _URL + "#heading", "private": "https://127.0.0.1/article"}.get(case, _URL)
        turn.open(requested=url, final=url if case != "redirect" else "https://example.test/other",
                  descriptor=WEB_SEARCH_DESCRIPTOR_REF if case == "search" else WEB_OPEN_DESCRIPTOR_REF,
                  body=" \n" if case == "no_body" else _BODY, physical="unknown" if case == "unknown_tool" else "succeeded",
                  attach_exchange=case != "missing_exchange")
        if case == "ambiguous":
            turn.open(body="A second version of the same URL.")
        if case == "old_turn":
            turn.finish("The earlier source read carried no marker.")
            turn = _Turn(host, session)
        text = _marker(_ref(url if case != "redirect" else "https://example.test/other"))
        if case == "code":
            text = " `" + text + "`\n\n```text\n" + text + "\n```"
        if case == "escaped":
            text = "\\" + text
        anchor = turn.finish(text, state="interrupted" if case == "cancelled" else "completed",
                             channel="commentary" if case == "commentary" else "final_answer", seal=case != "unfinished")
        assert _call(host, LIST_CITATIONS, {**turn.scope, "anchors": [anchor]}) == {"citations": []}


def test_branch_and_revocation_cannot_reuse_a_prior_citation(owner):
    open_host, refs = owner
    with open_host() as host:
        session = _session(host)
        turn = _Turn(host, session)
        turn.open()
        anchor = turn.finish("Supported paragraph " + _marker())
        request = {**turn.scope, "anchors": [anchor]}
        assert _call(host, LIST_CITATIONS, request)["citations"]
        branch = _call(host, "conversation.framework.session.branch", {
            "mutation_id": _uid(), "project_id": None, "source": {**turn.scope, **turn.turn,
            "owner_epoch": session["owner_epoch"], "final_item_id": anchor["item_id"]},
        })["session"]
        assert _call(host, LIST_CITATIONS, {**_scope(branch), "anchors": [anchor]}) == {"citations": []}
        refs.remove(WEB_OPEN_DESCRIPTOR_REF)
        assert _call(host, LIST_CITATIONS, request) == {"citations": []}
        refs.append(WEB_OPEN_DESCRIPTOR_REF)
        _call(host, "conversation.framework.session.policy.update", {**turn.scope, "mutation_id": _uid(),
            "expected_revision": session["revision"], "expected_owner_epoch": session["owner_epoch"],
            "permission_mode": "full"})
        assert _call(host, LIST_CITATIONS, request) == {"citations": []}
