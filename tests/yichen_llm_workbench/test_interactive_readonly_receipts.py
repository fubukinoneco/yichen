from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from threading import Event
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from .channel_fixture import beichen_roots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarRequest
from core.yichen_llm_workbench.v2.agent_runtime.contracts import CONTEXT_RECEIPT, QUEUE_RECEIPT, TurnRequest
from core.yichen_llm_workbench.v2.agent_runtime.queue import queue_event
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime


_NATIVE_IDENTITY = {"owner_person_id": "local-person", "subject_id": "local-principal",
                    "workspace_id": "receipt-workspace", "identity_epoch": "native-epoch"}
_SESSION_CREATE = "conversation.framework.session.create"
_CONTEXT_COMPACT = "llm.interactive.context.compact"


def _id():
    return uuid4().hex


class _Responder:
    result = None
    error = None

    def complete(self, payload):
        self.result = payload

    def fail(self, code, **_):
        self.error = code


def _call(sidecar, operation, payload, *, native=True, identity=None):
    responder = _Responder()
    if native:
        payload = {**(_NATIVE_IDENTITY if identity is None else identity), "operation": operation, "payload": payload}
        operation = NATIVE_INVOKE
    sidecar.handle(SidecarRequest(request_id=_id(), operation=operation, trace={},
                                 payload=payload, max_output_bytes=65536), responder, Event())
    return responder


def _scope(host):
    row = host.dispatch(_SESSION_CREATE, {"title": "Receipt fixture", "mutation_id": _id(), "project_id": None})["session"]
    return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}


def _seed(host, scope, subject):
    binding = host.issue_binding(**scope)
    entry = {"entry_id": _id(), "turn_id": _id(), "turn_epoch": _id(), "text": "Original queue request",
             "model_option_ref": None, "attachment_ids": [], "_owner": {"subject_id": subject,
                "owner_epoch": binding.owner_epoch, "revision": binding.authority_revision}}
    queue_id = _id()
    queued = {"request_id": queue_id, "request_sha256": canonical_sha256({"action": "queue", "request": {
        **scope, "request_id": queue_id, "text": entry["text"], "model_option_ref": None,
    }}), "action": "queue", "disposition": "queued", "revision": 1,
        **{key: entry[key] for key in ("entry_id", "turn_id", "turn_epoch", "text")}}
    binding.append_event(_id(), "queue.state", queue_event(binding.read_queue(), [entry], paused=False,
        receipt=queued, receipt_subject=subject, record=entry))

    context_id = _id()
    compacted = {"request_id": context_id, "request_sha256": canonical_sha256({"action": "context.compact", "request": {
        **scope, "request_id": context_id, "model_option_ref": "fixture-model",
    }}), "action": "context.compact", "disposition": "accepted", "model_option_ref": "fixture-model",
        "turn_id": _id(), "turn_epoch": _id()}
    binding.append_event(_id(), "turn.command", {**compacted, "_receipt_subject": subject})
    return queued, compacted


@pytest.mark.parametrize("dormant", [True, False], ids=["dormant", "running"])
def test_cold_native_receipt_is_read_only_and_never_dispatches(tmp_path, monkeypatch, dormant):
    data, resources = tmp_path / "data", tmp_path / "resources"
    data.mkdir()
    resources.mkdir()
    roots = beichen_roots(tmp_path, data_root=data, resource_root=resources)
    gateway = SidecarHostGateway()

    def unexpected(*args, **kwargs):
        pytest.fail("receipt lookup called recovery, effect admission, or native callback")

    monkeypatch.setattr(gateway, "request", unexpected)

    def open_host():
        return NativeConversationHost(roots=roots, gateway=gateway, model_options=lambda: ("fixture-model",),
                                      tool_options=lambda: (), enable_plugin_mcp=False)

    seed_owner = open_host()
    try:
        with seed_owner.invocation({**_NATIVE_IDENTITY, "operation": _SESSION_CREATE, "payload": {}}):
            scope = _scope(seed_owner)
            queued, compacted = _seed(seed_owner, scope, _NATIVE_IDENTITY["subject_id"])
    finally:
        seed_owner.close()

    host = open_host()
    try:
        sidecar = WorkbenchV2SidecarRuntime(roots, session_token="receipt-fixture", host_gateway=gateway)
        sidecar._interactive_framework = host
        sidecar._configuration_only = dormant
        sidecar._configuration_state = SimpleNamespace(chat_configured=True)
        if not dormant:
            sidecar._host = SimpleNamespace(dispatch_interactive=unexpected)
        monkeypatch.setattr(sidecar, "_activate_configured_chat", unexpected)
        monkeypatch.setattr(host, "recover_cleanup", unexpected)
        monkeypatch.setattr(host, "_recover_history", unexpected)
        monkeypatch.setattr(host, "issue_binding", unexpected)
        monkeypatch.setattr(host._history, "append", unexpected)

        events = host._history.root / scope["conversation_id"] / "events.jsonl"
        before = events.read_bytes()
        first = _call(sidecar, QUEUE_RECEIPT, {**scope, "request_id": queued["request_id"]}, native=False)
        assert first.error == "conversation.framework.actor_denied" and first.result is None
        for operation, receipt in ((QUEUE_RECEIPT, queued), (CONTEXT_RECEIPT, compacted)):
            result = _call(sidecar, operation, {**scope, "request_id": receipt["request_id"]})
            assert result.result == {"receipt": receipt} and result.error is None
        mismatch = _call(sidecar, CONTEXT_RECEIPT, {**scope, "request_id": queued["request_id"]})
        assert mismatch.result == {"receipt": None} and mismatch.error is None
        absent = _call(sidecar, QUEUE_RECEIPT, {**scope, "request_id": _id()})
        assert absent.result == {"receipt": None} and absent.error is None
        foreign_scope = _call(sidecar, QUEUE_RECEIPT, {**scope, "project_id": _id(), "request_id": queued["request_id"]})
        assert foreign_scope.error == "conversation.framework.session_denied" and foreign_scope.result is None
        malformed = _call(sidecar, QUEUE_RECEIPT, {**scope, "request_id": queued["request_id"], "action": "start"})
        assert malformed.error == "llm.interactive.request_invalid" and malformed.result is None
        wrong_epoch = _call(sidecar, CONTEXT_RECEIPT, {**scope, "request_id": compacted["request_id"]},
                            identity={**_NATIVE_IDENTITY, "identity_epoch": "stale-epoch"})
        assert wrong_epoch.error == "conversation.framework.native_identity_changed" and wrong_epoch.result is None
        assert events.read_bytes() == before
        assert not host._native_cleanup_recovered and not host._recovered and not host._issued
        assert not host._history.queue_snapshot(scope["conversation_id"], preview=True)["paused"]
        assert host._history.unresolved_turns(scope["conversation_id"]) == ((compacted["turn_id"], compacted["turn_epoch"], "queued"),)

        host._unknown_history.add(scope["conversation_id"])
        result = _call(sidecar, QUEUE_RECEIPT, {**scope, "request_id": queued["request_id"]})
        assert result.result == {"receipt": None} and result.error is None
        host._unknown_history.clear()

        with events.open("ab") as stream:
            stream.write(b'{"unconfirmed_tail":')
        uncertain = events.read_bytes()
        result = _call(sidecar, CONTEXT_RECEIPT, {**scope, "request_id": compacted["request_id"]})
        assert result.result == {"receipt": None} and result.error is None
        assert events.read_bytes() == uncertain
    finally:
        host.close()


def test_receipt_scope_subject_and_live_registration_are_rechecked_without_holding_owner_lock(tmp_path, monkeypatch):
    actor = FrameworkActor("receipt-owner", "workspace", core_admin=True)
    roster = {actor.subject_id: actor}
    owner = ConversationFramework(tmp_path / "conversations", resolve_actor=lambda: actor,
        resolve_bound_actor=lambda subject, _: roster.get(subject), model_options=lambda: ())
    try:
        scope = _scope(owner)
        queued, compacted = _seed(owner, scope, actor.subject_id)
        request = TurnRequest(**scope, request_id=queued["request_id"])
        assert owner.read_operation_receipt(QUEUE_RECEIPT, request) == queued

        original_actor = actor
        actor = FrameworkActor("other-admin", "workspace", core_admin=True)
        roster[actor.subject_id] = actor
        assert owner.read_operation_receipt(QUEUE_RECEIPT, request) is None
        assert owner.read_operation_receipt(CONTEXT_RECEIPT, TurnRequest(**scope, request_id=compacted["request_id"])) is None
        actor = replace(original_actor, workspace_id="different-workspace")
        roster[actor.subject_id] = actor
        with pytest.raises(FrameworkError, match="session_denied"):
            owner.read_operation_receipt(QUEUE_RECEIPT, request)
        actor = roster[original_actor.subject_id] = original_actor

        reading, release = Event(), Event()
        locate = owner._history.locate

        def park_read(*args, **kwargs):
            if kwargs.get("request_id") == request.request_id:
                reading.set()
                assert release.wait(5)
            return locate(*args, **kwargs)

        monkeypatch.setattr(owner._history, "locate", park_read)
        with ThreadPoolExecutor(max_workers=2) as workers:
            receipt = workers.submit(owner.read_operation_receipt, QUEUE_RECEIPT, request)
            try:
                assert reading.wait(5)
                # An unrelated owner operation can proceed before the cold index returns.
                assert workers.submit(_scope, owner).result(timeout=5) != scope
                roster[actor.subject_id] = replace(actor, permission_revision=1)
            finally:
                release.set()
            with pytest.raises(FrameworkError, match="actor_denied"):
                receipt.result(timeout=5)
    finally:
        owner.close()
