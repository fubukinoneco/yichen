from __future__ import annotations

import json
from concurrent.futures import ThreadPoolExecutor
from threading import Event
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.yichen_llm_workbench.v2.agent_runtime import agent_context
from core.yichen_llm_workbench.v2.agent_runtime.agent_context import read_agent_context, validate_agent_context
from core.yichen_llm_workbench.v2.conversations.agents import (
    AgentActor, AgentDenied, AgentDirectory, AgentState, TransferAcceptance,
)
from core.yichen_llm_workbench.v2.identity_contracts import AgentNameCategory, AgentNameSnapshot


def _id():
    return uuid4().hex


def _acting(directory, record=None, *, subject="authenticated-operator"):
    return AgentActor(subject, directory.runtime_epoch, record.uid if record else None,
                      record.owner_epoch if record else None, record.turn_id if record else None)


def _root(directory, project):
    return directory.register_root(actor=_acting(directory), uid=_id(), project_id=project)


def _child(directory, manager):
    return directory.spawn(actor=_acting(directory, manager), uid=_id())


def _activate(directory, record, *, manager=None):
    return directory.begin_turn(actor=_acting(directory, manager or record), target_uid=record.uid,
                                turn_id=_id(), expected_epoch=record.owner_epoch,
                                expected_last_turn_id=record.last_turn_id)


def _advance(directory, record, state):
    return directory.advance_turn(uid=record.uid, turn_id=record.turn_id, state=state,
                                  runtime_epoch=directory.runtime_epoch, expected_epoch=record.owner_epoch)


def _data(context):
    assert context is not None and context.message["role"] == "user"
    return json.loads(context.message["content"].split("\n", 1)[1])


def _ids(rows):
    return {row["agent_uid"] for row in rows}


def _name(label):
    return AgentNameSnapshot(name_ref="name:fixture", english_name_key="fixture-name", zh_cn=label,
        en="Fixture name", category=AgentNameCategory.STAR, source_authority="fixture",
        source_version="1", catalog_revision="1")


@pytest.fixture
def directory(tmp_path):
    denied = set()
    value = AgentDirectory(tmp_path / "agents", access=lambda _actor, target, action:
                           action != "read" or target.uid not in denied)
    try:
        yield value, denied
    finally:
        value.close()


def test_dynamic_agent_map_uses_direct_management_active_peers_and_current_read_rights(directory):
    owner, denied = directory
    project = _id()
    source, peer, inactive, hidden = [_root(owner, project) for _ in range(4)]
    unrelated = _activate(owner, _root(owner, _id()))
    source, peer, hidden = [_activate(owner, record) for record in (source, peer, hidden)]
    direct_idle = _child(owner, source)
    direct_live = _activate(owner, _child(owner, source), manager=source)
    direct_terminal = _activate(owner, _child(owner, source), manager=source)
    direct_terminal = _advance(owner, direct_terminal, AgentState.COMPLETED)
    inaccessible = _child(owner, source)
    grandchild = _child(owner, direct_live)
    branch = _activate(owner, _child(owner, peer), manager=peer)
    denied.update({hidden.uid, inaccessible.uid})
    acting = _acting(owner, source)

    projected = read_agent_context(owner, acting)
    body = _data(projected)
    assert validate_agent_context(owner, acting, projected)
    denied.add(peer.uid)
    assert not validate_agent_context(owner, acting, projected)
    denied.remove(peer.uid)
    assert body["manager_uid"] is None and body["manager"] is None
    assert _ids(body["children"]) == {direct_idle.uid, direct_live.uid, direct_terminal.uid}
    assert _ids(body["active_peers"]) == {peer.uid} and "owner_epoch" not in body["active_peers"][0]
    assert body["self"]["display_name"] == source.display_name and body["self"]["owner_epoch"] == source.owner_epoch
    assert {row["state"] for row in body["children"]} == {"idle", "queued", "completed"}
    assert not any(record.uid in projected.content for record in (inactive, hidden, unrelated, inaccessible, grandchild, branch))
    assert "subject_id" not in projected.content and "creator_uid" not in projected.content

    own_child = _data(read_agent_context(owner, _acting(owner, direct_live)))
    assert own_child["manager"]["agent_uid"] == source.uid and own_child["manager"]["display_name"] == source.display_name
    assert _ids(own_child["children"]) == {grandchild.uid}
    assert not own_child["active_peers"]  # The same-level owned siblings are idle/terminal.
    denied.add(source.uid)
    restricted_child = _data(read_agent_context(owner, _acting(owner, direct_live)))
    assert restricted_child["manager"] is None and restricted_child["manager_uid"] is None
    with pytest.raises(AgentDenied):
        read_agent_context(owner, acting, previous=projected)


def test_truncated_map_preserves_existing_tool_paging_without_allocating_a_cursor(directory):
    owner, denied = directory
    source = _activate(owner, _root(owner, _id()))
    children = [_child(owner, source) for _ in range(13)]
    denied.add(children[-1].uid)
    acting = _acting(owner, source)
    cursors = dict(owner._cursors)
    projected = read_agent_context(owner, acting)
    body = _data(projected)
    assert owner._cursors == cursors
    assert body["truncated"] and body["remaining"] == 4 and "next_cursor" not in body
    assert len(body["children"]) == 8 and len(projected.content.encode("utf-8")) <= 4096
    first = owner.view(actor=acting, limit=8)
    assert first.next_cursor and _ids(body["children"]) == {record.uid for record in first.children}
    second = owner.view(actor=acting, limit=8, cursor=first.next_cursor)
    assert {record.uid for record in (*first.children, *second.children)} == {record.uid for record in children[:-1]}
    assert second.remaining == 0


def test_unchanged_agent_map_is_not_rendered_again_and_name_state_changes_replace_it(directory, monkeypatch):
    owner, _ = directory
    source = _activate(owner, _root(owner, _id()))
    peer = _activate(owner, _root(owner, source.project_id))
    acting = _acting(owner, source)
    before = read_agent_context(owner, acting)
    with monkeypatch.context() as temporary:
        def no_render(*_args, **_kwargs):
            pytest.fail("unchanged map should not be serialized again")
        temporary.setattr(agent_context.json, "dumps", no_render)
        assert read_agent_context(owner, acting, previous=before) is before
    # Update the authoritative immutable record, not a second name lookup or
    # synthetic public rename operation (the current directory has no rename API).
    from dataclasses import replace

    with owner._lock:
        owner._put(replace(peer, name=_name("New authoritative name")))
    renamed = read_agent_context(owner, acting, previous=before)
    assert renamed is not before and _data(renamed)["active_peers"][0]["display_name"] == "New authoritative name"
    finished = _advance(owner, peer, AgentState.COMPLETED)
    assert finished.uid == peer.uid and read_agent_context(owner, acting, previous=renamed) is None


def test_framework_binding_does_not_write_history_or_reuse_stale_agent_metadata(tmp_path):
    caller = FrameworkActor("workspace-owner", "workspace", core_admin=True)
    listed = [AGENT_DESCRIPTOR_REF]
    owner = ConversationFramework(tmp_path / "framework", resolve_actor=lambda: caller,
        model_options=lambda: ("fixture-model",), tool_options=lambda: tuple(listed))

    def invoke(name, **payload):
        return owner.dispatch("conversation.framework." + name, payload)

    def start(project, title):
        row = invoke("session.create", mutation_id=_id(), project_id=project, title=title,
                     permission_mode="full")["session"]
        scope = {"project_id": project, "conversation_id": row["session"]["conversation_id"]}
        binding = owner.issue_binding(**scope)
        turn = _id()
        binding.transition(turn, "queued")
        binding.transition(turn, "running")
        return binding, turn

    try:
        project = invoke("project.create", mutation_id=_id(), title="Same project")["project"]["project_id"]
        source, turn = start(project, "Origin")
        peer, _ = start(project, "Peer")
        _, incomplete, _ = owner._history.locate(source.conversation_id)
        assert not incomplete
        before = owner._history.locate(source.conversation_id)[0]
        projection = source.read_agent_context(turn, None)
        assert _ids(_data(projection)["active_peers"]) == {peer.agent_uid}
        assert source.read_agent_context(turn, projection) is projection
        assert source.verify_agent_context(turn, projection)
        assert source.read_agent_context(_id(), projection) is None
        assert not source.verify_agent_context(_id(), projection)
        listed.clear()
        assert source.read_agent_context(turn, projection) is None
        assert not source.verify_agent_context(turn, projection)
        assert owner._history.locate(source.conversation_id)[0] == before
        assert owner._history.pending_approval_events(source.conversation_id) == ()
    finally:
        owner.close()


def _turn_keys():
    return {"turn_id": _id(), "turn_epoch": _id()}


def _admit(binding, keys, request_id=None):
    receipt = {**keys, "action": "start", "disposition": "accepted", "request_id": request_id or _id(),
               "request_sha256": "a" * 64, "model_option_ref": "fixture-model", "text": "Fixture input"}
    binding.append_event(_id(), "turn.command", receipt)
    binding.transition(keys["turn_id"], "queued")
    binding.append_event(_id(), "turn.state", {**keys, "state": "queued"})
    return receipt


def _finish(binding, keys, *, graph="completed", terminal="completed", reply=None, terminal_keys=None):
    if reply is not None:
        binding.append_event(_id(), "message", {**keys, "role": "assistant", "text": reply})
    binding.transition(keys["turn_id"], graph)
    if terminal is not None:
        binding.append_event(_id(), "turn.state", {**(terminal_keys or keys), "state": terminal})


class _ProjectionFixture:
    def __init__(self, path):
        self.path = path
        self.local = self.actor = FrameworkActor("workspace-owner", "workspace", core_admin=True)
        self.open()

    def open(self):
        self.owner = ConversationFramework(self.path, resolve_actor=lambda: self.actor,
            model_options=lambda: ("fixture-model",), tool_options=lambda: (AGENT_DESCRIPTOR_REF,))

    def call(self, operation, **payload):
        return self.owner.dispatch("conversation.framework." + operation, payload)

    def session(self, project=None):
        result = self.call("session.create", mutation_id=_id(), project_id=project, title="Projection",
                           permission_mode="full")["session"]
        return {"project_id": result["project_id"], "conversation_id": result["session"]["conversation_id"]}

    def root(self, scope):
        binding, keys = self.owner.issue_binding(**scope), _turn_keys()
        _admit(binding, keys)
        return binding, keys

    def tool(self, binding, keys, *, launch=None, **command):
        if launch is None:
            def launch(*_args):
                pytest.fail("An agent view cannot launch execution")
        return self.owner.execute_agent_effect(binding, keys["turn_id"], _id(), command, launch=launch).payload

    def child(self, root, root_keys, *, existing=None, new_keys=None, settle=None):
        keys = new_keys or _turn_keys()

        def launch(binding, request):
            receipt = _admit(binding, keys, request.request_id)
            if settle is not None:
                _finish(binding, keys, **settle)
            return receipt

        return self.tool(root, root_keys, launch=launch, text="Child input", **(
            {"action": "spawn"} if existing is None else {"action": "continue", "agent_uid": existing["agent_uid"],
                                                         "expected_owner_epoch": existing["owner_epoch"]}))["agent"]


@pytest.fixture
def projected_framework(tmp_path):
    value = _ProjectionFixture(tmp_path / "framework")
    try:
        yield value
    finally:
        value.owner.close()


def test_directory_model_map_and_tool_share_exact_terminal_state_and_reply(projected_framework):
    workbench = projected_framework
    scope = workbench.session()
    source, keys = workbench.root(scope)
    missing = workbench.child(source, keys, settle={"terminal": None, "reply": "Unconfirmed"})
    admitted = _turn_keys()
    mismatch = workbench.child(source, keys, new_keys=admitted, settle={"terminal_keys": {
        **admitted, "turn_epoch": _id()}, "reply": "Unmatched"})
    unknown = workbench.child(source, keys, settle={"graph": "unknown", "terminal": "unknown"})
    completed = workbench.child(source, keys, settle={"reply": "This turn's confirmed reply"})
    failed = workbench.child(source, keys, settle={"graph": "failed", "terminal": "failed"})
    interrupted = workbench.child(source, keys, settle={"graph": "interrupted", "terminal": "interrupted"})
    child_states = {item["agent_uid"]: state for item, state in (
        (missing, "unknown"), (mismatch, "unknown"), (unknown, "unknown"), (completed, "completed"),
        (failed, "failed"), (interrupted, "interrupted"))}
    sources = (source.conversation_id, *child_states)
    before = {uid: workbench.owner._history.locate(uid) for uid in sources}

    def states(page):
        return {row["agent_uid"]: row["state"] for row in page["children"]}

    assert states(workbench.call("agent.view", **scope)) == child_states
    assert states(_data(source.read_agent_context(keys["turn_id"], None))) == child_states
    assert states(workbench.tool(source, keys, action="view")) == child_states
    for child_uid, expected in child_states.items():
        targeted = workbench.tool(source, keys, action="view", agent_uid=child_uid)
        assert targeted["agent"]["state"] == expected
        assert targeted.get("last_reply_excerpt") == (
            "This turn's confirmed reply" if child_uid == completed["agent_uid"] else None)
    assert {uid: workbench.owner._history.locate(uid) for uid in sources} == before

    new = _turn_keys()
    workbench.child(source, keys, existing=completed, new_keys=new)
    targeted = workbench.tool(source, keys, action="view", agent_uid=completed["agent_uid"])
    assert targeted["agent"]["state"] == "queued" and targeted["agent"]["turn_id"] == new["turn_id"]
    assert "last_reply_excerpt" not in targeted


def test_late_history_cannot_escape_old_manager_and_does_not_hold_owner_lock(projected_framework, monkeypatch):
    workbench = projected_framework
    project = workbench.call("project.create", mutation_id=_id(), title="Shared")["project"]["project_id"]
    old_scope, new_scope = workbench.session(project), workbench.session(project)
    original, keys = workbench.root(old_scope)
    receiver, _ = workbench.root(new_scope)
    child = workbench.child(original, keys, settle={"reply": "Only to its actual manager"})
    child_uid = child["agent_uid"]
    workbench.owner.close()
    workbench.open()
    owner = workbench.owner
    history = owner._history
    assert child_uid not in history._offsets
    entered, release = Event(), Event()
    real_index = history._index

    def park_cold(conversation_id, stream):
        if conversation_id == child_uid and not entered.is_set():
            entered.set()
            assert release.wait(10), "Cold history fixture not released"
        return real_index(conversation_id, stream)

    monkeypatch.setattr(history, "_index", park_cold)

    def change_manager():
        # A separate owner metadata operation must not wait on the cold index.
        assert workbench.call("session.list")["sessions"]
        with owner._guard:
            old = owner._agents.owner_record(original.agent_uid)
            new = owner._agents.owner_record(receiver.agent_uid)
            with owner._agent_actor(workbench.local, old) as sponsor, owner._agent_actor(workbench.local, new) as accepting:
                return owner._agents.transfer(actor=sponsor, target_uid=child_uid, expected_epoch=child["owner_epoch"],
                    acceptance=TransferAcceptance(accepting, child_uid, child["owner_epoch"]))

    with ThreadPoolExecutor(max_workers=2) as threads:
        pending = threads.submit(workbench.call, "agent.view", **old_scope)
        try:
            assert entered.wait(5), "Expected authorized cold child lookup"
            changed = threads.submit(change_manager).result(timeout=5)
            assert changed.owner_epoch == child["owner_epoch"] + 1
        finally:
            release.set()
        assert pending.result(timeout=5)["children"] == []
    [current] = workbench.call("agent.view", **new_scope)["children"]
    assert current["agent_uid"] == child_uid and current["state"] == "completed"
    assert current["owner_epoch"] == changed.owner_epoch


def test_agent_page_reads_only_authorized_selected_sources_and_issues_one_cursor(projected_framework, monkeypatch):
    workbench = projected_framework
    project = workbench.call("project.create", mutation_id=_id(), title="Shared")["project"]["project_id"]
    scope, hidden = workbench.session(project), workbench.session(project)
    source, keys = workbench.root(scope)
    hidden_source, hidden_keys = workbench.root(hidden)
    _finish(hidden_source, hidden_keys)
    children = [workbench.child(source, keys, settle={}) for _ in range(3)]
    reader = FrameworkActor("limited", "workspace", features=frozenset({"session.read", "agent.read"}))
    current = next(row for row in workbench.call("session.list", project_id=project)["sessions"]
                   if row["session"]["conversation_id"] == scope["conversation_id"])
    workbench.owner.set_grant(**scope, subject_id=reader.subject_id, rights=frozenset({"read"}),
                              expected_revision=current["revision"], registered_actor=reader)
    workbench.actor = reader
    history = workbench.owner._history
    reads = []
    real_terminal = history.latest_terminal_turn

    def collect(conversation_id, *args, **kwargs):
        reads.append(conversation_id)
        return real_terminal(conversation_id, *args, **kwargs)

    monkeypatch.setattr(history, "latest_terminal_turn", collect)
    directory = workbench.owner._agents
    before = len(directory._cursors)
    first = workbench.call("agent.view", **scope, limit=1)
    assert first["remaining"] == 2 and len(directory._cursors) == before + 1
    second = workbench.call("agent.view", **scope, limit=1, cursor=first["next_cursor"])
    assert second["remaining"] == 1 and len(directory._cursors) == before + 2
    third = workbench.call("agent.view", **scope, limit=1, cursor=second["next_cursor"])
    assert third["remaining"] == 0 and len(directory._cursors) == before + 2
    assert reads == [page["children"][0]["agent_uid"] for page in (first, second, third)]
    assert set(reads) == {child["agent_uid"] for child in children}
    with pytest.raises(FrameworkError, match="session_denied"):
        workbench.call("agent.view", **hidden)
    assert hidden["conversation_id"] not in reads
