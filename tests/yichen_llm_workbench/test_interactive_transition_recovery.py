from __future__ import annotations

import json
from concurrent.futures import Future
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.conversation_framework.agents import AGENT_DESCRIPTOR_REF
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveError, QueueStart, SendTurnRequest
from core.yichen_llm_workbench.v2.agent_runtime.effects import InteractiveEffectPort
from core.yichen_llm_workbench.v2.agent_runtime.runtime import InteractiveAgentRuntime
from core.yichen_llm_workbench.v2.conversations import agents as agent_store
from core.yichen_llm_workbench.v2.conversations.history import HistoryWriteUnknown


_MODEL = "fixture-model"


def _id():
    return uuid4().hex


class _Workers:
    """Drive the real turn generator at a deterministic completion boundary."""

    def __init__(self):
        self.pending = []

    def submit(self, operation, turn):
        future = Future()
        self.pending.append((operation, turn, future))
        return future

    def finish(self, conversation_id):
        index = next(i for i, (_, turn, _) in enumerate(self.pending)
                     if turn.binding.conversation_id == conversation_id)
        operation, turn, future = self.pending.pop(index)
        generator = operation(turn)
        try:
            with pytest.raises(StopIteration):
                next(generator)
        finally:
            generator.close()
        future.set_result(None)


class _Harness:
    def __init__(self, path, monkeypatch):
        self.path = path
        self.patch = monkeypatch
        self.local = self.actor = FrameworkActor("local-owner", "local-workspace", core_admin=True)
        self.effects = []
        self.before_complete = {}
        self._open()

    def _open(self):
        self.owner = ConversationFramework(self.path, resolve_actor=lambda: self.actor,
            model_options=lambda: (_MODEL,), tool_options=lambda: (AGENT_DESCRIPTOR_REF,))
        self.workers = _Workers()
        coordinator = SimpleNamespace(_main_workers=self.workers, registry=SimpleNamespace(owner_epoch=_id()),
                                      _release_abandoned_furnace_scope=lambda _, *, interactive: None)

        def materialize_without_attachments(spec, attachments):
            assert not attachments
            return spec

        kernel = SimpleNamespace(coordinator=coordinator,
            freeze_interactive_turn=lambda _, model, turn: SimpleNamespace(model_option_ref=model or _MODEL,
                execution_id=turn, furnace_snapshot=None, plugin_snapshot=None),
            materialize_admitted_interactive=materialize_without_attachments,
            discard_interactive_spec=lambda _: None, admit_interactive_effects=lambda _: None)
        self.runtime = InteractiveAgentRuntime(kernel=kernel, effects=InteractiveEffectPort(coordinator),
                                                validate_binding=self.owner.validate_binding)
        self.patch.setattr(self.runtime, "_drive", self._drive)

    def _drive(self, turn):
        self.runtime._state(turn, "running")
        attempt_id = "attempt-" + turn.turn_id
        self.runtime._record_effect(turn, "model_request", {"interactive_kind": "model"}, attempt_id=attempt_id)
        self.effects.append((turn.binding.project_id, turn.binding.conversation_id, turn.turn_id))
        self.runtime._record_effect(turn, "model_response", {}, attempt_id=attempt_id)
        if callback := self.before_complete.pop(turn.binding.conversation_id, None):
            callback(turn)
        yield from ()
        return "completed", None

    def close(self):
        # Drop execution memory, keeping only actual owner disk writes. The
        # fixture has no real threads/provider to stop or restore.
        self.owner.close()

    def reopen(self):
        self.close()
        self._open()

    def scope(self, project_id=None):
        row = self.owner.dispatch("conversation.framework.session.create", {
            "title": "Transition fixture", "mutation_id": _id(), "project_id": project_id,
            "permission_mode": "full",
        })["session"]
        return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}

    def send(self, scope, *, action="start", request_id=None, text="fixture request", binding=None):
        binding = self.owner.issue_binding(**scope) if binding is None else binding
        return self.runtime.dispatch(binding, action, SendTurnRequest(**scope,
            request_id=request_id or _id(), text=text, model_option_ref=_MODEL))

    def states(self, scope, receipt):
        return [event["payload"]["state"] for event in self.owner.read_events(**scope, limit=100)["events"]
                if event["kind"] == "turn.state" and event["payload"]["turn_id"] == receipt["turn_id"]]

    def fail_graph(self, binding, target_state, phase):
        real_write = agent_store._atomic_write_bytes
        hits = []

        def intercept(path, payload, *, stage, **kwargs):
            record = next((row for row in json.loads(payload)["agents"]
                           if row["uid"] == binding.agent_uid), None)
            if hits or record is None or record["state"] != target_state:
                return real_write(path, payload, stage=stage, **kwargs)

            def fault(point, _path):
                if point == f"{stage}.{phase}_replace":
                    hits.append(point)
                    raise OSError("injected agent directory publication failure")

            return real_write(path, payload, stage=stage, fault_injector=fault, **kwargs)

        self.patch.setattr(agent_store, "_atomic_write_bytes", intercept)
        return hits

    def fail_log(self, scope, *, phase, kind="turn.state", state=None):
        real_append = self.owner._history.append
        hits = []

        def intercept(conversation_id, *, event_id, kind: str, payload, expected_sequence):
            if (not hits and conversation_id == scope["conversation_id"] and kind == hit_kind
                    and (state is None or payload.get("state") == state)):
                hits.append(payload.copy())
                if phase == "before":
                    raise OSError("injected failure before history append")
                event = real_append(conversation_id, event_id=event_id, kind=kind, payload=payload,
                                    expected_sequence=expected_sequence)
                raise HistoryWriteUnknown(conversation_id, event["sequence"], event_id)
            return real_append(conversation_id, event_id=event_id, kind=kind, payload=payload,
                               expected_sequence=expected_sequence)

        hit_kind = kind
        self.patch.setattr(self.owner._history, "append", intercept)
        return hits


@pytest.fixture
def workbench(tmp_path, monkeypatch):
    fixture = _Harness(tmp_path / "framework", monkeypatch)
    try:
        yield fixture
    finally:
        fixture.close()


@pytest.mark.parametrize("store,phase", [("graph", "before"), ("graph", "after"), ("history", "before"), ("history", "after")])
def test_start_fault_reopens_without_dispatch_or_receipt_replay(workbench, store, phase):
    scope = workbench.scope()
    prior = workbench.owner.issue_binding(**scope)
    hits = (workbench.fail_graph(prior, "queued", phase) if store == "graph"
            else workbench.fail_log(scope, phase=phase, state="queued"))
    accepted = workbench.send(scope, binding=prior)
    assert hits and accepted["disposition"] == "accepted"  # Admission, not execution success.
    assert workbench.effects == [] and not workbench.workers.pending

    workbench.reopen()
    assert not workbench.owner.validate_binding(prior)
    assert workbench.send(scope, request_id=accepted["request_id"]) == accepted
    assert workbench.states(scope, accepted)[-1] in {"failed", "interrupted", "unknown"}
    assert workbench.effects == [] and not workbench.workers.pending
    with pytest.raises(InteractiveError, match="scope_denied"):
        workbench.send(scope, binding=prior)
    workbench.actor = FrameworkActor("foreign-owner", "foreign-workspace", core_admin=True)
    with pytest.raises(FrameworkError, match="session_denied"):
        workbench.owner.issue_binding(**scope)


@pytest.mark.parametrize("store,phase", [("graph", "before"), ("graph", "after"), ("history", "before"), ("history", "after")])
def test_terminal_fault_discards_pending_queue_without_dispatch_on_reopen(workbench, store, phase):
    scope = workbench.scope()
    prior = workbench.owner.issue_binding(**scope)
    active = workbench.send(scope, binding=prior)
    queued = workbench.send(scope, action="queue", text="queued before the fault")
    hits = (workbench.fail_graph(prior, "completed", phase) if store == "graph"
            else workbench.fail_log(scope, phase=phase, state="completed"))
    workbench.workers.finish(scope["conversation_id"])
    assert hits and len(workbench.effects) == 1 and not workbench.workers.pending
    assert not workbench.owner._history.pending_effects(scope["conversation_id"])

    workbench.reopen()
    binding = workbench.owner.issue_binding(**scope)
    assert not workbench.owner.validate_binding(prior)
    assert workbench.send(scope, request_id=active["request_id"]) == active
    assert workbench.send(scope, action="queue", request_id=queued["request_id"], text="queued before the fault") == queued
    final = workbench.states(scope, active)[-1]
    if store == "history" and phase == "after":
        assert final == "completed"  # Exact bytes are now verified, despite the lost ACK.
    else:
        assert final in {"unknown", "interrupted"}
    cleared = binding.read_queue()
    assert cleared["paused"] is False and cleared["entries"] == []
    with pytest.raises(InteractiveError, match="queue_entry_missing"):
        workbench.runtime.dispatch(binding, "queue.start", QueueStart(**scope, request_id=_id(),
            expected_revision=cleared["revision"], entry_id=queued["entry_id"]))
    assert binding.read_queue() == cleared
    assert [row[-1] for row in workbench.effects] == [active["turn_id"]] and not workbench.workers.pending


def test_lost_start_receipt_is_read_only_across_reopen(workbench):
    scope = workbench.scope()
    request_id = _id()
    hits = workbench.fail_log(scope, phase="after", kind="turn.command")
    with pytest.raises(InteractiveError, match="result_unknown"):
        workbench.send(scope, request_id=request_id)
    assert len(hits) == 1 and workbench.effects == [] and not workbench.workers.pending

    workbench.reopen()
    assert workbench.send(scope, request_id=request_id) == hits[0]
    assert workbench.states(scope, hits[0])[-1] in {"interrupted", "unknown"}
    assert workbench.effects == [] and not workbench.workers.pending


def _prepared_offer(workbench, *, terminal_fault=None):
    project = workbench.owner.dispatch("conversation.framework.project.create", {
        "title": "Transfer fixture", "mutation_id": _id(),
    })["project"]["project_id"]
    sender, receiver, outsider = workbench.scope(project), workbench.scope(project), workbench.scope()
    receiving_binding = workbench.owner.issue_binding(**receiver)
    receiving = workbench.send(receiver, binding=receiving_binding)
    # Park the actual receiver before settlement, under its same issued turn.
    receiving_turn = workbench.workers.pending[0][1]
    workbench.runtime._state(receiving_turn, "running")
    other = workbench.send(outsider)
    other_turn = workbench.workers.pending[1][1]
    workbench.runtime._state(other_turn, "running")
    offer_id = _id()
    child = {}

    def offer(turn):
        def admit_without_running(binding, request):
            turn_id, epoch = _id(), _id()
            receipt = {"action": "start", "disposition": "accepted", "request_id": request.request_id,
                       "request_sha256": "a" * 64, "turn_id": turn_id, "turn_epoch": epoch,
                       "model_option_ref": _MODEL, "text": request.text}
            binding.append_event(_id(), "turn.command", receipt)
            binding.transition(turn_id, "queued")
            binding.append_event(_id(), "turn.state", {"turn_id": turn_id, "turn_epoch": epoch, "state": "queued"})
            binding.transition(turn_id, "completed")
            binding.append_event(_id(), "turn.state", {"turn_id": turn_id, "turn_epoch": epoch, "state": "completed"})
            return receipt

        spawned = workbench.owner.execute_agent_effect(turn.binding, turn.turn_id, _id(),
            {"action": "spawn", "text": "child fixture"}, launch=admit_without_running).payload["agent"]
        child.update(spawned)
        intent = {"action": "offer_transfer", "agent_uid": child["agent_uid"], "expected_owner_epoch": child["owner_epoch"]}
        with pytest.raises(FrameworkError, match="agent_denied"):
            workbench.owner.execute_agent_effect(turn.binding, turn.turn_id, _id(), {
                **intent, "receiver_uid": other_turn.binding.agent_uid, "expected_receiver_turn_id": other["turn_id"],
            }, launch=admit_without_running)
        workbench.owner.execute_agent_effect(turn.binding, turn.turn_id, offer_id, {
            **intent, "receiver_uid": receiving_binding.agent_uid, "expected_receiver_turn_id": receiving["turn_id"],
        }, launch=admit_without_running)

    workbench.before_complete[sender["conversation_id"]] = offer
    sent = workbench.send(sender)
    if terminal_fault == "live":
        sender_turn = workbench.workers.pending[-1][1]
        workbench.runtime._state(sender_turn, "running")
        offer(sender_turn)
    else:
        hits = (workbench.fail_log(sender, phase=terminal_fault, state="completed")
                if terminal_fault is not None else None)
        workbench.workers.finish(sender["conversation_id"])
        assert hits is None or hits
        assert (workbench.states(sender, sent)[-1] == "completed") is (terminal_fault != "before")

    def accept():
        return workbench.owner.execute_agent_effect(receiving_binding, receiving["turn_id"], _id(),
            {"action": "accept_transfer", "offer_id": offer_id}, launch=lambda *_: pytest.fail("not a launch"))

    return sent, sender, receiving_binding, child, accept


@pytest.mark.parametrize("terminal_fault", [None, "live"], ids=["completed", "live"])
def test_exact_same_project_offer_survives_while_live_or_verified_complete(workbench, terminal_fault):
    _, _, receiver, child, accept = _prepared_offer(workbench, terminal_fault=terminal_fault)
    transferred = accept().payload
    assert transferred["manager_uid"] == receiver.agent_uid
    assert transferred["agent"]["agent_uid"] == child["agent_uid"]
    assert transferred["agent"]["owner_epoch"] == child["owner_epoch"] + 1


@pytest.mark.parametrize("phase", ["before", "after"])
def test_unconfirmed_terminal_commit_cannot_authorize_transfer(workbench, phase):
    sent, sender, receiver, child, accept = _prepared_offer(workbench, terminal_fault=phase)
    before = workbench.owner._agents.owner_record(child["agent_uid"])
    assert before.manager_uid != receiver.agent_uid
    with pytest.raises(FrameworkError, match="agent_offer_unavailable|binding_denied"):
        accept()
    after = workbench.owner._agents.owner_record(child["agent_uid"])
    assert after.manager_uid == before.manager_uid and after.owner_epoch == before.owner_epoch
    workbench.reopen()
    final = workbench.states(sender, sent)[-1]
    assert final == ("unknown" if phase == "before" else "completed")
    assert workbench.owner._agents.owner_record(child["agent_uid"]) == before
    assert len(workbench.effects) == 1 and not workbench.workers.pending


def test_terminal_proof_is_exact_to_admission_epoch_and_latest_terminal(workbench):
    scope = workbench.scope()
    binding = workbench.owner.issue_binding(**scope)
    accepted = workbench.send(scope, binding=binding)
    workbench.workers.finish(scope["conversation_id"])
    history = workbench.owner._history
    conversation_id, turn_id, epoch = scope["conversation_id"], accepted["turn_id"], accepted["turn_epoch"]
    assert history.confirms_completed_turn(conversation_id, turn_id, epoch)
    assert not history.confirms_completed_turn(conversation_id, turn_id, _id())
    assert not history.confirms_completed_turn(conversation_id, _id(), epoch)

    # A newer terminal with no matching admission cannot become a proof.
    binding.append_event(_id(), "turn.state", {"turn_id": turn_id, "turn_epoch": _id(), "state": "completed"})
    assert not history.confirms_completed_turn(conversation_id, turn_id, epoch)


def test_agent_terminal_projection_does_not_recover_or_block_explicit_continue(workbench):
    scope = workbench.scope()
    receipt = workbench.send(scope)
    failures = workbench.fail_log(scope, phase="before", state="completed")
    workbench.workers.finish(scope["conversation_id"])
    assert failures and len(workbench.effects) == 1
    workbench.reopen()
    before = workbench.owner._history.locate(scope["conversation_id"])
    view = workbench.owner.agent_view(**scope)["self"]
    assert workbench.owner._agents.owner_record(view["agent_uid"]).state.value == "completed"
    assert view["state"] == "unknown" and view["turn_id"] is None
    assert workbench.owner._history.locate(scope["conversation_id"]) == before
    assert workbench.states(scope, receipt)[-1] == "unknown"
    assert workbench.owner.agent_view(**scope)["self"]["state"] == "unknown"

    resumed = workbench.send(scope, text="Explicit next turn")
    assert resumed["turn_id"] != receipt["turn_id"] and resumed["turn_epoch"] != receipt["turn_epoch"]
    active = workbench.owner.agent_view(**scope)["self"]
    assert active["state"] == "queued" and active["turn_id"] == resumed["turn_id"]
    workbench.workers.finish(scope["conversation_id"])
    assert workbench.owner.agent_view(**scope)["self"]["state"] == "completed"
    assert [effect[-1] for effect in workbench.effects] == [receipt["turn_id"], resumed["turn_id"]]
