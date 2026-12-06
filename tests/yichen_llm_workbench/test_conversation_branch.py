from dataclasses import replace
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.conversation_framework.native_host import NATIVE_OPERATIONS
from core.conversation_framework.storage import AdditionalDirectoryGrant
from core.conversation_framework.wire import FRAMEWORK_OPERATIONS, SESSION_BRANCH


def uid():
    return uuid4().hex


@pytest.fixture
def host(tmp_path):
    actor = [FrameworkActor("owner", "workspace", core_admin=True)]
    owner = ConversationFramework(tmp_path, resolve_actor=lambda: actor[0], model_options=lambda: ())

    def call(operation, /, **payload):
        return owner.dispatch("conversation.framework." + operation, payload)

    try:
        yield owner, actor, call
    finally:
        owner.close()


def make_session(call, project_id=None):
    return call("session.create", mutation_id=uid(), project_id=project_id, title="Original",
                permission_mode="full")["session"]


def add_events(owner, source, *entries):
    cid = source["session"]["conversation_id"]
    sequence = owner._history.locate(cid)[0]
    for index, (kind, payload) in enumerate(entries, sequence):
        owner._history.append(cid, event_id=uid(), kind=kind, payload=payload, expected_sequence=index)


def message(turn, role, text, item_id=None, **extra):
    return "item.completed", {**turn, "item_id": item_id or uid(), "item_type": role + "_message", "text": text, **extra}


def make_turn():
    return {"turn_id": uid(), "turn_epoch": uid()}


def request_for(source, turn, final_item_id):
    return {"mutation_id": uid(), "project_id": None if source["logical_project"] else source["project_id"],
            "source": {"project_id": source["project_id"], "conversation_id": source["session"]["conversation_id"],
                       "owner_epoch": source["owner_epoch"], **turn, "final_item_id": final_item_id}}


def test_branch_copies_the_text_prefix_at_the_exact_completed_item_in_the_same_subproject(host):
    owner, _, call = host
    parent = call("project.create", mutation_id=uid(), title="Parent")["project"]["project_id"]
    subproject = call("project.create", mutation_id=uid(), title="Child", parent_project_id=parent)["project"]["project_id"]
    source = make_session(call, subproject)
    cid = source["session"]["conversation_id"]
    record = owner._catalog.state.sessions[cid]
    owner._catalog.commit(sessions={**owner._catalog.state.sessions, cid: record.model_copy(update={
        "grants": {"guest": ["read"]}, "additional_directories": {uid(): AdditionalDirectoryGrant(
            subject_id="owner", access="write", request_sha256="a" * 64)},
    })})

    prior, target, later = make_turn(), make_turn(), make_turn()
    first, interim, lead, final = uid(), uid(), uid(), uid()
    add_events(owner, source,
        message(prior, "user", "first question", attachment_ids=[uid()]),
        message(prior, "assistant", "first answer", first, channel="final_answer"),
        ("turn.state", {**prior, "state": "completed"}),  # Historical data without a final-item marker.
        message(target, "user", "second question"),
        message(target, "assistant", "progress text", channel="commentary"),
        message(target, "assistant", "interim answer", interim, channel="final_answer"),
        ("turn.command", {**target, "action": "steer", "request_id": uid(), "text": "adjust that", "disposition": "queued"}),
        message(target, "user", "adjust that"),
        ("effect.state", {**target, "effect_id": uid(), "state": "unknown", "private": "not copied"}),
        ("approval.requested", {**target, "approval_id": uid(), "private": "not copied"}),
        message(target, "assistant", "summary introduction", lead, channel="final_answer"),
        ("item.started", {**target, "item_type": "assistant_message", "item_id": final, "channel": "final_answer"}),
        message(target, "assistant", "last ", final, channel="final_answer", part_index=0, complete=False),
        message(target, "assistant", "summary", final, channel="final_answer", part_index=1, complete=True),
        ("message", {**target, "role": "assistant", "message_id": final, "item_id": final, "text": "legacy mirror",
                     "part_index": 0, "complete": True}),
        message(target, "user", "after the selected boundary"),
        ("turn.state", {**target, "state": "completed", "final_item_id": final, "final_item_ids": [lead, final], "working_ms": 4100}),
        ("turn.state", {**later, "state": "running"}),
        message(later, "user", "later running turn"))
    source_before = owner._history.read(cid)

    command = request_for(source, target, final)
    response = call("session.branch", **command)
    assert call("session.branch", **command) == response
    branch = response["session"]
    assert branch["project_id"] == subproject and branch["logical_project"] is False
    assert branch["permission_mode"] == "user_approval" and branch["title"].startswith(source["title"])
    dest = branch["session"]["conversation_id"]
    assert dest != cid
    assert call("mutation.receipt", operation="session.branch", request=command) == {
        "status": "committed", "project_id": subproject, "conversation_id": dest,
    }
    with pytest.raises(FrameworkError, match="mutation_conflict"):
        call("session.branch", **{**command, "source": {**command["source"], "final_item_id": interim}})
    saved = owner._catalog.state.sessions[dest]
    assert record.agent_uid != saved.agent_uid and not saved.grants and not saved.additional_directories
    assert owner._history.read(cid) == source_before
    events = owner._history.read(dest).events
    assert {event["kind"] for event in events} == {"item.completed", "turn.state"}
    assert all("attachment_ids" not in event["payload"] and "working_ms" not in event["payload"] for event in events)
    assert not owner._history.pending_effects(dest) and not owner._history.unresolved_turns(dest)
    assert owner._history.context_messages(dest, 4096) == (
        ("user", "first question"), ("assistant", "first answer"), ("user", "second question"),
        ("assistant", "progress text"), ("assistant", "interim answer"), ("user", "adjust that"),
        ("assistant", "summary introduction"), ("assistant", "last summary"),
    )
    assert events[-1]["payload"]["final_item_id"] == events[-2]["payload"]["item_id"] != final
    assert events[-1]["payload"]["final_item_ids"] == [events[-4]["payload"]["item_id"], events[-2]["payload"]["item_id"]]


def test_projectless_branch_and_prepared_seed_recovery_use_the_same_original_mutation(host, monkeypatch):
    owner, _, call = host
    source = make_session(call)
    turn, final = make_turn(), uid()
    add_events(owner, source, message(turn, "assistant", "historical reply", final),
               ("turn.state", {**turn, "state": "completed", "final_item_id": final}))
    command = request_for(source, turn, final)
    ensure_seeded = owner._history.ensure_seeded
    targets = []

    def interrupt(conversation_id, encoded):
        targets.append(conversation_id)
        owner._history.ensure_empty(conversation_id)
        with (owner._history.root / conversation_id / "events.jsonl").open("ab") as stream:
            stream.write(encoded[:len(encoded) // 2])
        raise OSError("injected write interruption")

    monkeypatch.setattr(owner._history, "ensure_seeded", interrupt)
    with pytest.raises(FrameworkError, match="branch_result_unknown"):
        call("session.branch", **command)
    assert call("session.list")["sessions"] == [source]
    assert call("mutation.receipt", operation="session.branch", request=command) == {"status": "unknown"}
    monkeypatch.setattr(owner._history, "ensure_seeded", ensure_seeded)
    branch = call("session.branch", **command)["session"]
    dest = branch["session"]["conversation_id"]
    assert targets == [dest] and branch["logical_project"] is True and source["project_id"] != branch["project_id"]
    assert call("project.list")["projects"] == []
    assert owner._history.context_messages(dest, 4096) == (("assistant", "historical reply"),)


def test_branch_rejects_interim_or_failed_boundaries_stale_scope_and_non_native_actor(host):
    owner, actor, call = host
    source = make_session(call)
    first, failed, old = make_turn(), make_turn(), make_turn()
    earlier, final, partial, old_final = uid(), uid(), uid(), uid()
    add_events(owner, source, message(first, "assistant", "earlier non-final", earlier, channel="final_answer"),
        message(first, "assistant", "actual final", final), ("turn.state", {**first, "state": "completed", "final_item_id": final}),
        message(failed, "assistant", "not a successful summary", partial, channel="final_answer"),
        ("turn.state", {**failed, "state": "failed"}),
        message(old, "assistant", "historical unmarked text", old_final), ("turn.state", {**old, "state": "completed"}))
    for turn, item in ((first, earlier), (failed, partial), (make_turn(), final), (old, old_final)):
        with pytest.raises(FrameworkError, match="branch_boundary_invalid"):
            call("session.branch", **request_for(source, turn, item))
    command = request_for(source, first, final)
    with pytest.raises(FrameworkError, match="branch_denied"):
        call("session.branch", **{**command, "project_id": uid()})
    with pytest.raises(FrameworkError, match="branch_denied"):
        call("session.branch", **{**command, "source": {**command["source"], "owner_epoch": 1}})
    actor[0] = replace(actor[0], core_admin=False, features=frozenset({"session.read", "session.create"}))
    with pytest.raises(FrameworkError, match="branch_denied"):
        call("session.branch", **command)
    with pytest.raises(FrameworkError, match="branch_denied"):
        call("mutation.receipt", operation="session.branch", request=command)
    assert len(call("session.list")["sessions"]) == 1
    assert SESSION_BRANCH in NATIVE_OPERATIONS and SESSION_BRANCH not in FRAMEWORK_OPERATIONS
