from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from contextvars import ContextVar
from dataclasses import replace
from threading import Event
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from .channel_fixture import beichen_roots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarRequest
from core.yichen_llm_workbench.v2.agent_runtime.queue import queue_event
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime

from .test_conversation_framework import start


_AGENT_VIEW = "conversation.framework.agent.view"
_CREATE = "conversation.framework.session.create"
_DELETE = "conversation.framework.session.delete"
_NATIVE_IDENTITY = {"owner_person_id": "person", "subject_id": "principal",
                    "workspace_id": "local-workspace", "identity_epoch": "current-session"}


def _id():
    return uuid4().hex


class _Responder:
    payload = None
    error = None

    def complete(self, payload):
        self.payload = payload

    def fail(self, code, **_):
        self.error = code


def _invoke(sidecar, operation, payload, *, identity=_NATIVE_IDENTITY):
    if identity is not None:
        payload = {**identity, "operation": operation, "payload": payload}
        operation = NATIVE_INVOKE
    responder = _Responder()
    sidecar.handle(SidecarRequest(request_id=_id(), operation=operation, trace={},
                                 payload=payload, max_output_bytes=65536), responder, Event())
    return responder


def _create_payload(title):
    return {"title": title, "mutation_id": _id(), "project_id": None}


def _scope(session):
    return {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}


def _hold_work(owner, scope, phase):
    binding = owner.issue_binding(**scope)
    command = start(binding)
    exact = {key: command[key] for key in ("turn_id", "turn_epoch")}
    entry = {"entry_id": _id(), "turn_id": _id(), "turn_epoch": exact["turn_epoch"],
             "text": "Still waiting", "model_option_ref": None, "attachment_ids": [],
             "_owner": {"subject_id": binding.subject_id, "owner_epoch": binding.owner_epoch,
                        "revision": binding.authority_revision}}
    receipt = {"request_id": _id(), "request_sha256": "a" * 64, "action": "queue", "revision": 1,
               "disposition": "queued", **{key: entry[key] for key in ("entry_id", "turn_id", "turn_epoch", "text")}}
    binding.append_event(_id(), "queue.state", queue_event(binding.read_queue(), [entry], paused=False,
        receipt=receipt, receipt_subject=binding.subject_id, record=entry))
    binding.append_event(_id(), "effect.state", {**exact, "effect_id": "pending-fixture", "state": "dispatching"})
    if phase in {"cold-missing-terminal", "cold-completed"}:
        binding.append_event(_id(), "effect.state", {**exact, "effect_id": "pending-fixture", "state": "observed"})
        binding.transition(exact["turn_id"], "completed")
        if phase == "cold-completed":
            binding.append_event(_id(), "turn.state", {**exact, "state": "completed"})
    return exact


@pytest.mark.parametrize("phase,expected", [
    ("cold-unsettled", "unknown"), ("cold-missing-terminal", "unknown"),
    ("cold-completed", "completed"), ("warm-running", "running"),
])
def test_native_agent_status_never_writes_or_drives_execution(tmp_path, monkeypatch, phase, expected):
    data, resources = tmp_path / "data", tmp_path / "resources"
    data.mkdir()
    resources.mkdir()
    roots = beichen_roots(tmp_path, data_root=data, resource_root=resources)
    gateway = SidecarHostGateway()

    def forbidden(*args, **kwargs):
        pytest.fail("status read attempted cleanup, recovery, binding, or execution")

    native_calls = []

    def pending_cleanup(**request):
        assert request["payload"]["action"] == "browser.close_owned"
        native_calls.append(request["payload"]["payload"])
        return {"closed": False}

    monkeypatch.setattr(gateway, "request", pending_cleanup)

    def open_owner():
        return NativeConversationHost(roots=roots, gateway=gateway, model_options=forbidden,
                                      tool_options=forbidden, enable_plugin_mcp=False)

    sidecar = WorkbenchV2SidecarRuntime(roots, session_token="status-fixture", host_gateway=gateway)
    owner = open_owner()
    sidecar._interactive_framework = owner
    try:
        session = _invoke(sidecar, _CREATE, _create_payload("Status fixture")).payload["session"]
        scope = _scope(session)
        pending = _invoke(sidecar, _CREATE, _create_payload("Pending removal")).payload["session"]
        pending_scope = _scope(pending)
        delete = _invoke(sidecar, _DELETE, {**pending_scope, "mutation_id": _id(),
            "expected_revision": pending["revision"], "expected_owner_epoch": pending["owner_epoch"]})
        assert delete.error == "conversation.framework.deletion_result_unknown"
        assert native_calls == [{**pending_scope, "owner_epoch": pending["owner_epoch"]}]
        assert owner._catalog.state.sessions[pending_scope["conversation_id"]].state == "deleting"
        with monkeypatch.context() as seed:
            seed.setattr(owner, "_model_options", lambda: ("model-chat",))
            seed.setattr(owner, "_tool_options", lambda: ())
            with owner.invocation({**_NATIVE_IDENTITY, "operation": _AGENT_VIEW, "payload": scope}):
                turn = _hold_work(owner, scope, phase)

        cold = phase != "warm-running"
        if cold:
            owner.close()
            owner = open_owner()
            sidecar._interactive_framework = owner
            sidecar._configuration_only = True
            sidecar._configuration_state = SimpleNamespace(chat_configured=True)
        else:
            sidecar._host = SimpleNamespace(dispatch_interactive=forbidden)
        monkeypatch.setattr(gateway, "request", forbidden)
        monkeypatch.setattr(sidecar, "_activate_configured_chat", forbidden)
        monkeypatch.setattr(owner, "recover_cleanup", forbidden)
        monkeypatch.setattr(owner, "_recover_history", forbidden)
        monkeypatch.setattr(owner, "_recover_history_id", forbidden)
        monkeypatch.setattr(owner, "issue_binding", forbidden)
        monkeypatch.setattr(owner._history, "append", forbidden)

        histories = [owner._history.root / item["conversation_id"] / "events.jsonl" for item in (scope, pending_scope)]
        files = [owner.root / "directory.json", *owner._agents._root.glob("agents-*.json"), *histories]
        before = {path: path.read_bytes() for path in files}
        before_cleanup = owner._native_cleanup_scanned
        before_recovered = owner._recovered.copy()
        before_issued = dict(owner._issued)
        assert before_cleanup == (not cold)
        if cold:
            assert not owner._history._offsets  # Real cold index, not the previous writer cache.
            assert not before_issued
        assert _invoke(sidecar, _AGENT_VIEW, scope, identity=None).error == "conversation.framework.actor_denied"
        for _ in range(2):
            view = _invoke(sidecar, _AGENT_VIEW, scope)
            assert view.error is None and view.payload["self"]["state"] == expected
            assert view.payload["self"]["turn_id"] == (turn["turn_id"] if not cold else None)
        if phase == "cold-missing-terminal":
            graph = owner._agents.owner_record(view.payload["self"]["agent_uid"])
            assert graph.state.value == "completed"  # Never treat an unconfirmed graph terminal as success.
        assert _invoke(sidecar, _AGENT_VIEW, {**scope, "project_id": _id()}).error == "conversation.framework.session_denied"
        assert _invoke(sidecar, _AGENT_VIEW, pending_scope).error == "conversation.framework.session_denied"
        for changed in ({"identity_epoch": "stale-session"}, {"subject_id": "another-person"}, {"workspace_id": "other-source"}):
            denied = _invoke(sidecar, _AGENT_VIEW, scope, identity={**_NATIVE_IDENTITY, **changed})
            assert denied.payload is None and denied.error == "conversation.framework.native_identity_changed"
        assert {path: path.read_bytes() for path in files} == before
        assert owner._native_cleanup_scanned == before_cleanup and owner._recovered == before_recovered
        assert owner._catalog.state.sessions[pending_scope["conversation_id"]].state == "deleting"
        queue = owner._history.queue_snapshot(scope["conversation_id"], preview=True)
        assert queue["revision"] == 1 and not queue["paused"] and len(queue["entries"]) == 1
        assert owner._history.pending_effects(scope["conversation_id"]) is (phase in {"cold-unsettled", "warm-running"})
        assert dict(owner._issued) == before_issued
    finally:
        owner.close()


def test_agent_status_checks_current_session_and_agent_read_after_history_read(tmp_path, monkeypatch):
    admin = FrameworkActor("owner", "workspace", core_admin=True)
    restricted = FrameworkActor("reader", "workspace", features=frozenset({"session.read"}))
    allowed = replace(restricted, features=frozenset({"session.read", "agent.read"}))
    actor = ContextVar("status_actor", default=admin)
    owner = ConversationFramework(tmp_path / "conversations", resolve_actor=actor.get, model_options=lambda: ())
    try:
        session = owner.dispatch(_CREATE, _create_payload("Exact read grant"))["session"]
        scope = _scope(session)
        _hold_work(owner, scope, "cold-completed")
        owner.set_grant(**scope, subject_id=allowed.subject_id, rights=frozenset({"read"}),
                        expected_revision=session["revision"], registered_actor=allowed)
        history = owner._history
        original = history.latest_terminal_turn
        entered, resume = Event(), Event()
        read = []

        def delayed(*args, **kwargs):
            read.append(args)
            proof = original(*args, **kwargs)
            entered.set()
            assert resume.wait(5)
            return proof

        monkeypatch.setattr(history, "latest_terminal_turn", delayed)
        token = actor.set(restricted)
        try:
            with pytest.raises(FrameworkError, match="agent_denied"):
                owner.dispatch(_AGENT_VIEW, scope)
        finally:
            actor.reset(token)
        assert read == []  # A session grant alone must not disclose agent state.

        def lookup():
            token = actor.set(allowed)
            try:
                return owner.dispatch(_AGENT_VIEW, scope)
            finally:
                actor.reset(token)

        with ThreadPoolExecutor(max_workers=2) as workers:
            pending = workers.submit(lookup)
            try:
                assert entered.wait(5), "authorized read did not reach original history"
                workers.submit(owner.set_grant, **scope, subject_id=allowed.subject_id, rights=frozenset(),
                               expected_revision=session["revision"] + 1).result(timeout=5)
            finally:
                resume.set()
            with pytest.raises(FrameworkError, match="session_denied"):
                pending.result(timeout=5)
        assert len(read) == 1 and read[0][0] == scope["conversation_id"]
    finally:
        owner.close()
