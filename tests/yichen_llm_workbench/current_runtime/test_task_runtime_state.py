"""Focused contracts for the current in-memory task owner."""

from __future__ import annotations

import builtins
import gc
import hashlib
import json
from pathlib import Path
import threading
import weakref

import pytest

from core.yichen_llm_workbench.v2.task_runtime_state import (
    RuntimeAttemptKind,
    RuntimeAttemptStatus,
    RuntimeDataRef,
    RuntimeStateConflict,
    RuntimeTaskClosed,
    RuntimeTaskOwner,
    RuntimeTaskRegistry,
    RuntimeTaskStatus,
    RuntimeTaskUpdate,
    RuntimeValueRef,
)


def admitted(execution_id="task"):
    registry = RuntimeTaskRegistry()
    owner = registry.admit(execution_id=execution_id, command_id="admit",
                           admission=RuntimeValueRef("input", ("accepted",)))
    return registry, owner


def claim(owner, attempt_id="attempt", kind=RuntimeAttemptKind.MODEL, **kwargs):
    return owner.claim_attempt(expected=owner.snapshot().version,
                               command_id=f"claim:{attempt_id}", attempt_id=attempt_id,
                               kind=kind, request_ref=RuntimeDataRef(f"request:{attempt_id}"),
                               **kwargs)


def dispatch(owner, token):
    return owner.mark_dispatched(expected=owner.snapshot().version,
                                 command_id=f"dispatch:{token.attempt_id}", token=token)


def complete(owner, token, outcome=RuntimeAttemptStatus.COMPLETED, **kwargs):
    return owner.accept_result(command_id=f"result:{token.attempt_id}", token=token,
                               outcome=outcome, result_ref=RuntimeDataRef("result"),
                               usage_ref=RuntimeDataRef("actual-usage"), **kwargs)


def test_registry_is_empty_and_never_restores_or_reuses_owner():
    first, owner = admitted()
    second = RuntimeTaskRegistry()
    assert second.snapshots() == ()
    assert second.get("task") is None
    replacement = second.admit(execution_id="task", command_id="new-admit",
                               admission=RuntimeValueRef("new-input", ()))
    assert replacement.snapshot().version.owner_epoch != owner.snapshot().version.owner_epoch
    assert first.get("task") is owner
    with pytest.raises(RuntimeStateConflict):
        first.admit(execution_id="task", command_id="another-admit",
                    admission=RuntimeValueRef("another", ()))
    with pytest.raises(RuntimeStateConflict):
        RuntimeTaskOwner(execution_id="task", owner_epoch="invented",
                         admission=RuntimeValueRef("input", ()))


def test_admission_idempotency_uses_accepted_value_identity_not_reference_text():
    registry = RuntimeTaskRegistry()
    value = RuntimeValueRef("input", ())
    owner = registry.admit(execution_id="task", command_id="admit", admission=value)
    assert registry.admit(execution_id="task", command_id="admit", admission=value) is owner
    with pytest.raises(RuntimeStateConflict):
        registry.admit(execution_id="task", command_id="admit",
                       admission=RuntimeValueRef("input", ("changed",)))


def test_publish_is_atomic_reuses_values_and_replays_stale_command():
    _, owner = admitted()
    initial = owner.snapshot().version
    plan = RuntimeValueRef("plan", ("one", "two"))
    context = RuntimeValueRef("context", ("notes",))
    update = RuntimeTaskUpdate(plan=plan, context=context, active_item_id="one")
    result = owner.publish(expected=initial, command_id="publish", update=update)
    assert result.applied and result.version.revision == initial.revision + 1
    assert owner.snapshot().plan is plan
    assert owner.snapshot().context is context
    assert owner.publish(expected=initial, command_id="publish", update=update).applied is False
    with pytest.raises(RuntimeStateConflict):
        owner.publish(expected=result.version, command_id="publish",
                      update=RuntimeTaskUpdate(plan=RuntimeValueRef("plan", ("changed",))))
    with pytest.raises(RuntimeStateConflict):
        owner.publish(expected=initial, command_id="stale", update=RuntimeTaskUpdate(plan=None))
    assert owner.snapshot().plan is plan


def test_claim_and_dispatch_have_one_physical_permission():
    _, owner = admitted()
    before = owner.snapshot().version
    claimed = claim(owner)
    token = claimed.attempt
    replay = owner.claim_attempt(expected=before, command_id="claim:attempt",
                                 attempt_id="attempt", kind=RuntimeAttemptKind.MODEL,
                                 request_ref=RuntimeDataRef("request:attempt"))
    assert replay.attempt == token and not replay.applied
    sent = dispatch(owner, token)
    assert sent.applied
    assert not owner.mark_dispatched(expected=claimed.version, command_id="dispatch:attempt",
                                     token=token).applied
    with pytest.raises(RuntimeStateConflict):
        owner.mark_dispatched(expected=sent.version, command_id="second-dispatch", token=token)
    assert owner.snapshot().open_attempt_count == 1


@pytest.mark.parametrize("kind", list(RuntimeAttemptKind))
def test_cancel_before_dispatch_forbids_successor_but_preserves_preprocessing_usage(kind):
    _, owner = admitted()
    budget = RuntimeValueRef("preprocessing-budget", ("measured-before-dispatch",))
    claimed = claim(owner, kind=kind, budget=budget)
    owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("cancel-reason"))
    assert owner.attempt(claimed.attempt).status is RuntimeAttemptStatus.NOT_EXECUTED
    assert owner.snapshot().budget is budget
    assert owner.snapshot().open_attempt_count == 0
    with pytest.raises(RuntimeTaskClosed):
        dispatch(owner, claimed.attempt)
    with pytest.raises(RuntimeTaskClosed):
        claim(owner, attempt_id="successor")
    complete(owner, claimed.attempt, RuntimeAttemptStatus.NOT_EXECUTED)
    assert owner.attempt(claimed.attempt).usage_ref == RuntimeDataRef("actual-usage")
    assert owner.snapshot().open_attempt_count == 0
    assert owner.snapshot().budget is budget


def test_late_result_after_cancel_settles_without_reviving_task():
    _, owner = admitted()
    token = claim(owner).attempt
    dispatch(owner, token)
    owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("reason"))
    assert owner.snapshot().open_attempt_count == 1
    result = complete(owner, token)
    assert result.applied
    assert owner.snapshot().status is RuntimeTaskStatus.CANCELLING
    assert owner.snapshot().open_attempt_count == 0
    assert not complete(owner, token).applied
    assert not owner.accept_result(command_id="same-result-new-command", token=token,
                                   outcome=RuntimeAttemptStatus.COMPLETED,
                                   result_ref=RuntimeDataRef("result"),
                                   usage_ref=RuntimeDataRef("actual-usage")).applied
    with pytest.raises(RuntimeStateConflict):
        owner.accept_result(command_id="conflicting-result", token=token,
                            outcome=RuntimeAttemptStatus.FAILED,
                            result_ref=RuntimeDataRef("other-result"),
                            usage_ref=RuntimeDataRef("actual-usage"))
    with pytest.raises(RuntimeTaskClosed):
        claim(owner, attempt_id="successor")


def test_unknown_responsibility_blocks_retirement_until_explicit_resolution():
    _, owner = admitted()
    token = claim(owner).attempt
    dispatch(owner, token)
    complete(owner, token, RuntimeAttemptStatus.UNKNOWN)
    owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("reason"))
    terminal = owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                                      terminal_ref=RuntimeDataRef("task-terminal"))
    assert owner.snapshot().unknown_attempt_count == 1
    assert owner.snapshot().open_attempt_count == 1
    assert not owner.snapshot().release_ready
    with pytest.raises(RuntimeStateConflict):
        owner.retire(expected=terminal.version, command_id="retire")
    with pytest.raises(RuntimeStateConflict):
        owner.accept_result(command_id="ordinary-late-result", token=token,
                            outcome=RuntimeAttemptStatus.COMPLETED,
                            result_ref=RuntimeDataRef("known"), usage_ref=RuntimeDataRef("usage"))
    settled = owner.resolve_unknown(command_id="resolution", token=token,
                                    outcome=RuntimeAttemptStatus.COMPLETED,
                                    result_ref=RuntimeDataRef("known"),
                                    usage_ref=RuntimeDataRef("usage"))
    assert settled.applied
    assert owner.snapshot().unknown_attempt_count == 0
    assert owner.snapshot().release_ready
    retired = owner.retire(expected=settled.version, command_id="retire")
    assert retired.applied and owner.snapshot().status is RuntimeTaskStatus.RETIRED
    assert not owner.retire(expected=settled.version, command_id="retire").applied


def test_child_final_result_has_one_delivery_and_ack():
    _, owner = admitted()
    token = claim(owner, kind=RuntimeAttemptKind.CHILD).attempt
    dispatch(owner, token)
    complete(owner, token)
    deliveries = owner.pending_child_deliveries()
    assert len(deliveries) == 1 and deliveries[0].token == token
    complete(owner, token)
    assert owner.pending_child_deliveries() == deliveries
    owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                           terminal_ref=RuntimeDataRef("terminal"))
    assert not owner.snapshot().release_ready
    assert owner.ack_child_delivery(command_id="ack", token=token).applied
    assert not owner.ack_child_delivery(command_id="ack", token=token).applied
    assert owner.pending_child_deliveries() == ()
    assert owner.snapshot().release_ready


def test_cancel_during_finalization_records_intent_without_reversing_phase():
    _, owner = admitted()
    owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                           terminal_ref=RuntimeDataRef("terminal"))
    cancelled = owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("reason"))
    assert cancelled.applied
    assert owner.snapshot().status is RuntimeTaskStatus.FINALIZING
    assert owner.snapshot().cancel_ref == RuntimeDataRef("reason")
    assert not owner.request_cancel(command_id="another-cancel",
                                    reason_ref=RuntimeDataRef("reason-two")).applied


def test_foreign_owner_and_epoch_cannot_publish_dispatch_or_result():
    _, first = admitted("task")
    _, restarted = admitted("task")
    _, other = admitted("other")
    token = claim(first).attempt
    for owner in (restarted, other):
        with pytest.raises(RuntimeStateConflict):
            owner.publish(expected=first.snapshot().version, command_id="foreign-publish",
                          update=RuntimeTaskUpdate(active_item_id="wrong"))
        with pytest.raises(RuntimeStateConflict):
            dispatch(owner, token)
        with pytest.raises(RuntimeStateConflict):
            complete(owner, token)
        assert owner.snapshot().version.revision == 0


def test_budget_and_attempt_publish_together_and_stale_candidate_changes_neither():
    _, owner = admitted()
    reserved = RuntimeValueRef("budget-reserved", ("reserved",))
    token = claim(owner, budget=reserved).attempt
    assert owner.snapshot().budget is reserved
    dispatch(owner, token)
    stale = owner.snapshot().version
    owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("cancel"))
    settled = RuntimeValueRef("budget-settled", ("actual",))
    with pytest.raises(RuntimeStateConflict):
        complete(owner, token, expected=stale, budget=settled)
    assert owner.attempt(token).status is RuntimeAttemptStatus.DISPATCHED
    assert owner.snapshot().budget is reserved
    complete(owner, token, expected=owner.snapshot().version, budget=settled)
    assert owner.attempt(token).status is RuntimeAttemptStatus.COMPLETED
    assert owner.snapshot().budget is settled
    alternative = RuntimeValueRef("double-settlement", ("incorrect",))
    duplicate = owner.accept_result(command_id="duplicate", token=token,
                                    outcome=RuntimeAttemptStatus.COMPLETED,
                                    result_ref=RuntimeDataRef("result"),
                                    usage_ref=RuntimeDataRef("actual-usage"),
                                    expected=owner.snapshot().version, budget=alternative)
    assert not duplicate.applied and owner.snapshot().budget is settled


def test_dispatch_and_budget_candidate_are_atomic_and_accounting_cannot_be_discarded():
    _, owner = admitted()
    reserved = RuntimeValueRef("reserved", ("opaque-test-budget",))
    token = claim(owner, budget=reserved).attempt
    dispatched = RuntimeValueRef("dispatched", ("opaque-test-budget-dispatched",))
    stale = owner.snapshot().version
    owner.publish(expected=stale, command_id="progress", update=RuntimeTaskUpdate())
    with pytest.raises(RuntimeStateConflict):
        owner.mark_dispatched(expected=stale, command_id="dispatch", token=token,
                              budget=dispatched)
    assert owner.snapshot().budget is reserved
    assert owner.attempt(token).status is RuntimeAttemptStatus.CLAIMED
    owner.mark_dispatched(expected=owner.snapshot().version, command_id="dispatch", token=token,
                          budget=dispatched)
    assert owner.snapshot().budget is dispatched
    assert owner.attempt(token).status is RuntimeAttemptStatus.DISPATCHED
    with pytest.raises(RuntimeStateConflict):
        owner.publish(expected=owner.snapshot().version, command_id="drop-budget",
                      update=RuntimeTaskUpdate(budget=None))
    complete(owner, token)
    owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                           terminal_ref=RuntimeDataRef("terminal"))
    assert not owner.snapshot().budget_release_ready
    assert not owner.snapshot().release_ready
    with pytest.raises(RuntimeStateConflict):
        owner.retire(expected=owner.snapshot().version, command_id="retire")


def test_cancel_claim_race_never_leaves_dispatchable_work():
    for _ in range(8):
        _, owner = admitted()
        barrier = threading.Barrier(2)
        outcomes = []

        def submit():
            barrier.wait()
            try:
                outcomes.append(claim(owner))
            except (RuntimeTaskClosed, RuntimeStateConflict):
                outcomes.append(None)

        worker = threading.Thread(target=submit)
        worker.start()
        barrier.wait()
        owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("reason"))
        worker.join(timeout=5)
        assert not worker.is_alive() and len(outcomes) == 1
        assert owner.snapshot().open_attempt_count == 0
        if outcomes[0] is not None:
            assert owner.attempt(outcomes[0].attempt).status is RuntimeAttemptStatus.NOT_EXECUTED


def test_cancel_dispatch_race_preserves_exactly_the_authorized_responsibility():
    for _ in range(8):
        _, owner = admitted()
        token = claim(owner).attempt
        barrier = threading.Barrier(2)
        dispatched = []

        def start():
            barrier.wait()
            try:
                dispatched.append(dispatch(owner, token).applied)
            except (RuntimeTaskClosed, RuntimeStateConflict):
                dispatched.append(False)

        worker = threading.Thread(target=start)
        worker.start()
        barrier.wait()
        owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("reason"))
        worker.join(timeout=5)
        assert not worker.is_alive() and len(dispatched) == 1
        assert owner.snapshot().open_attempt_count == int(dispatched[0])
        if dispatched[0]:
            complete(owner, token)
        assert owner.snapshot().open_attempt_count == 0


class AcceptedPayload:
    def __eq__(self, other):
        raise AssertionError("owner must not invoke payload equality")

    def __deepcopy__(self, memo):
        raise AssertionError("owner must not copy accepted payloads")


def test_command_indexes_do_not_retain_replaced_payloads_and_retire_releases_values():
    registry = RuntimeTaskRegistry()
    admission_payload = AcceptedPayload()
    admission_weak = weakref.ref(admission_payload)
    owner = registry.admit(execution_id="task", command_id="admit",
                           admission=RuntimeValueRef("input", admission_payload))
    payload = AcceptedPayload()
    old = weakref.ref(payload)
    value = RuntimeValueRef("plan", payload)
    owner.publish(expected=owner.snapshot().version, command_id="plan",
                  update=RuntimeTaskUpdate(plan=value))
    owner.publish(expected=owner.snapshot().version, command_id="clear-plan",
                  update=RuntimeTaskUpdate(plan=None))
    del payload, value
    gc.collect()
    assert old() is None
    owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                           terminal_ref=RuntimeDataRef("terminal"))
    owner.retire(expected=owner.snapshot().version, command_id="retire")
    del admission_payload
    gc.collect()
    assert admission_weak() is None
    assert owner.snapshot().admission is None
    assert owner.snapshot().budget is None


def test_internal_operations_do_not_call_json_hash_or_path_io(monkeypatch):
    _, owner = admitted()

    def forbidden(*args, **kwargs):
        raise AssertionError("internal state operation crossed a serialization/IO boundary")

    with monkeypatch.context() as patch:
        for name in ("dumps", "loads", "dump", "load"):
            patch.setattr(json, name, forbidden)
        for name in ("sha256", "sha1", "md5", "new"):
            patch.setattr(hashlib, name, forbidden)
        for name in ("open", "read_text", "read_bytes", "write_text", "write_bytes", "resolve"):
            patch.setattr(Path, name, forbidden)
        patch.setattr(builtins, "open", forbidden)
        plan = RuntimeValueRef("plan", AcceptedPayload())
        owner.publish(expected=owner.snapshot().version, command_id="publish",
                      update=RuntimeTaskUpdate(plan=plan))
        token = claim(owner, kind=RuntimeAttemptKind.TOOL).attempt
        dispatch(owner, token)
        owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("reason"))
        complete(owner, token)
        owner.request_terminal(expected=owner.snapshot().version, command_id="terminal",
                               terminal_ref=RuntimeDataRef("terminal"))
        owner.retire(expected=owner.snapshot().version, command_id="retire")
