import json
import os
from concurrent.futures import ThreadPoolExecutor
from uuid import uuid4

import pytest

from core.yichen_llm_workbench.v2.conversations.agents import (
    AgentActor, AgentConflict, AgentDenied, AgentDirectory, AgentState, TransferAcceptance,
)
from core.yichen_llm_workbench.v2.conversations.history import (
    ConversationHistory, HistoryError, HistoryWriteUnknown,
)
from core.yichen_llm_workbench.v2.store.store import StoreUnavailableError


@pytest.fixture
def directory(tmp_path):
    value = AgentDirectory(tmp_path / "agents", access=lambda *args: True)
    yield value
    value.close()


def actor(directory, record=None, *, subject=None):
    if record is None:
        return AgentActor(subject or "local-user", directory.runtime_epoch)
    return AgentActor(subject or record.subject_id, directory.runtime_epoch,
                      record.uid, record.owner_epoch, record.turn_id)


def root(directory, project=None, *, subject="local-user"):
    return directory.register_root(actor=actor(directory, subject=subject),
                                   uid=uuid4().hex, project_id=project)


def child(directory, parent):
    return directory.spawn(actor=actor(directory, parent), uid=uuid4().hex)


def start(directory, record, *, manager=None):
    return directory.begin_turn(actor=actor(directory, manager or record), target_uid=record.uid,
                                turn_id=uuid4().hex, expected_epoch=record.owner_epoch,
                                expected_last_turn_id=record.last_turn_id)


def advance(directory, record, state):
    return directory.advance_turn(uid=record.uid, turn_id=record.turn_id, state=state,
                                  runtime_epoch=directory.runtime_epoch, expected_epoch=record.owner_epoch)


def mail(directory, caller, target, enqueue=lambda admitted: admitted):
    return directory.enqueue_message(actor=actor(directory, caller), target_uid=target.uid,
                                     expected_turn_id=target.turn_id or uuid4().hex, enqueue=enqueue)


def accept(directory, receiver, target):
    return TransferAcceptance(actor(directory, receiver), target.uid, target.owner_epoch)


def append(history, uid, expected_sequence, *, kind="message", payload=None, event_id=None):
    return history.append(uid, kind=kind, payload=payload or {}, expected_sequence=expected_sequence,
                          event_id=event_id or uuid4().hex)


@pytest.mark.parametrize("factory", [ConversationHistory, lambda path: AgentDirectory(path, access=lambda *args: True)])
def test_one_writer_and_cross_thread_close(tmp_path, factory):
    value = factory(tmp_path)
    try:
        with pytest.raises(StoreUnavailableError):
            factory(tmp_path)
    finally:
        with ThreadPoolExecutor(max_workers=1) as pool:
            pool.submit(value.close).result(timeout=10)
    restored = factory(tmp_path)
    restored.close()


def test_relationships_are_not_read_permissions(directory):
    project = uuid4().hex
    a, b, other = [start(directory, item) for item in
                   (root(directory, project), root(directory, project), root(directory))]
    ac, sibling, bc = (start(directory, child(directory, manager), manager=manager)
                       for manager in (a, a, b))
    assert mail(directory, a, b) == b
    assert mail(directory, ac, sibling) == sibling
    assert mail(directory, ac, a) == a
    assert directory.authorize_read(actor=actor(directory, ac), target_uid=bc.uid) == bc
    for caller, target in ((ac, bc), (b, ac), (a, other)):
        with pytest.raises(AgentDenied, match="cross_branch"):
            mail(directory, caller, target)


def test_no_project_roots_are_distinct_scopes(directory):
    a, b = root(directory), root(directory)
    assert a.project_id == a.uid and b.project_id == b.uid
    with pytest.raises(AgentDenied, match="cross_branch"):
        mail(directory, start(directory, a), start(directory, b))
    with pytest.raises(AgentConflict, match="project_scope_conflict"):
        root(directory, a.uid)


def test_persistent_names_use_separate_pools_expand_and_keep_legacy_identity(tmp_path):
    from core.yichen_llm_workbench.v2.name_catalog import NameCatalog

    class OneNamePerPool:
        def snapshots_for_allocator(self, *, pool):
            return NameCatalog.load_managed().snapshots_for_allocator(pool=pool)[:1]

    catalog = OneNamePerPool()
    path = tmp_path / "agents"
    directory = AgentDirectory(path, access=lambda *args: True, name_catalog=catalog)
    project = uuid4().hex
    try:
        first, second = root(directory, project), root(directory, project)
        child_a, child_b = child(directory, first), child(directory, first)
        assert first.name.category.value == "constellation" and child_a.name.category.value != "constellation"
        assert second.name.en == first.name.en + " (1)" and child_b.name.en == child_a.name.en + " (1)"
        assert len({item.display_name for item in (first, second, child_a, child_b)}) == 4
    finally:
        directory.close()
    records = path / f"agents-{project}.json"
    legacy = json.loads(records.read_text(encoding="utf-8"))
    next(row for row in legacy["agents"] if row["uid"] == first.uid).pop("name")
    records.write_text(json.dumps(legacy), encoding="utf-8")
    with_owner = AgentDirectory(path, access=lambda *args: True, name_catalog=catalog)
    try:
        old = with_owner.owner_record(first.uid)
        assert old.uid == first.uid and old.name is None and old.display_name == f"Agent {first.uid}"
        assert with_owner.owner_record(second.uid).name == second.name
        assert with_owner.owner_record(child_b.uid).name == child_b.name
        new = root(with_owner, project)
        assert new.name == first.name  # An unassigned display slot can be reused without changing identities.
        assert with_owner.owner_record(first.uid).display_name == old.display_name
    finally:
        with_owner.close()


def test_mail_admission_binds_active_target_turn_and_rejects_late_delivery(directory):
    project = uuid4().hex
    a, b = [start(directory, root(directory, project)) for _ in range(2)]
    delivered = []
    mail(directory, a, b, delivered.append)
    assert delivered == [b]
    completed = advance(directory, b, AgentState.COMPLETED)
    with pytest.raises(AgentConflict, match="turn_changed"):
        mail(directory, a, b, delivered.append)
    resumed = start(directory, completed)
    with pytest.raises(AgentConflict, match="turn_changed"):
        mail(directory, a, b, delivered.append)
    assert mail(directory, a, resumed) == resumed
    stopping = advance(directory, a, AgentState.CANCELLING)
    with pytest.raises(AgentConflict, match="turn_changed"):
        mail(directory, stopping, resumed, delivered.append)
    assert delivered == [b]


def test_view_has_all_owned_children_but_only_active_peers(directory):
    project = uuid4().hex
    a, b = root(directory, project), root(directory, project)
    owned = child(directory, a)
    assert directory.view(actor=actor(directory, a)).children == (owned,)
    assert not directory.view(actor=actor(directory, a)).peers
    active = advance(directory, start(directory, b), AgentState.WAITING)
    assert directory.view(actor=actor(directory, a)).peers == (active,)
    advance(directory, active, AgentState.COMPLETED)
    assert not directory.view(actor=actor(directory, a)).peers


def test_model_projection_never_contains_subject_or_original_creation_metadata(directory):
    a = root(directory)
    owned = child(directory, a)
    data = directory.view(actor=actor(directory, a)).model_data()
    assert data["self"]["agent_uid"] == a.uid
    assert "subject_id" not in repr(data) and "creator_uid" not in repr(data)
    assert directory.view(actor=actor(directory, owned)).model_data()["manager_uid"] == a.uid


def test_transfer_requires_exact_acceptance_and_invalidates_old_subtree_actors(directory):
    project = uuid4().hex
    a, b = root(directory, project), root(directory, project)
    original = child(directory, a)
    descendant = child(directory, original)
    accepted = accept(directory, b, original)
    with pytest.raises(AgentDenied, match="transfer_acceptance_required"):
        directory.transfer(actor=actor(directory, a), target_uid=original.uid, expected_epoch=0,
                           acceptance=accept(directory, b, descendant))
    moved = directory.transfer(actor=actor(directory, a), target_uid=original.uid, expected_epoch=0,
                               acceptance=accepted)
    assert moved.creator_uid == a.uid and moved.manager_uid == b.uid and moved.owner_epoch == 1
    assert directory.view(actor=actor(directory, a)).children == ()
    assert directory.view(actor=actor(directory, b)).children == (moved,)
    with pytest.raises(AgentDenied, match="actor_epoch_changed"):
        directory.view(actor=actor(directory, descendant))
    with pytest.raises(AgentDenied, match="management_changed"):
        directory.close_child(actor=actor(directory, a), target_uid=moved.uid, expected_epoch=0)


def test_active_transfer_requires_safe_boundary_and_cross_subject_fails_closed(directory):
    project = uuid4().hex
    a, b = root(directory, project), root(directory, project)
    c = root(directory, project, subject="other-user")
    owned = child(directory, a)
    with pytest.raises(AgentDenied, match="cross_subject_transfer_unavailable"):
        directory.transfer(actor=actor(directory, a), target_uid=owned.uid, expected_epoch=0,
                           acceptance=accept(directory, c, owned))
    start(directory, owned, manager=a)
    with pytest.raises(AgentConflict, match="safe_boundary"):
        directory.transfer(actor=actor(directory, a), target_uid=owned.uid, expected_epoch=0,
                           acceptance=accept(directory, b, owned))


def test_close_tracks_cleanup_across_reopen_and_preserves_handed_off_agent(tmp_path):
    agents_path, histories_path = tmp_path / "agents", tmp_path / "history"
    project = uuid4().hex
    directory = AgentDirectory(agents_path, access=lambda *args: True)
    history = ConversationHistory(histories_path)
    a, b = root(directory, project), root(directory, project)
    owned = child(directory, a)
    retired = child(directory, owned)
    moved = child(directory, owned)
    for item in (owned, retired, moved):
        history.create(item.uid)
        append(history, item.uid, 0)
    directory.transfer(actor=actor(directory, owned), target_uid=moved.uid, expected_epoch=0,
                       acceptance=accept(directory, b, moved))
    assert set(directory.close_child(actor=actor(directory, a), target_uid=owned.uid, expected_epoch=0)) == {
        owned.uid, retired.uid,
    }
    assert set(directory.pending_cleanup(project_id=project)) == {owned.uid, retired.uid}
    with pytest.raises(AgentDenied):
        directory.authorize_read(actor=actor(directory, a), target_uid=owned.uid)
    history.delete_records(owned.uid)
    directory.close()
    history.close()

    directory = AgentDirectory(agents_path, access=lambda *args: True)
    history = ConversationHistory(histories_path)
    try:
        for uid in directory.pending_cleanup(project_id=project):
            history.delete_records(uid)
            directory.confirm_cleanup(project_id=project, uid=uid)
            directory.confirm_cleanup(project_id=project, uid=uid)
        assert directory.pending_cleanup(project_id=project) == ()
        assert history.read(moved.uid).events[0]["sequence"] == 1
        with pytest.raises(AgentConflict, match="identity_conflict"):
            directory.spawn(actor=actor(directory, a), uid=owned.uid)
        tombstones = json.loads((agents_path / f"agents-{project}.json").read_text(encoding="utf-8"))["retired"]
        assert tombstones == {owned.uid: False, retired.uid: False}
    finally:
        history.close()
        directory.close()


def test_cursors_expire_on_visible_changes_or_different_actor_not_other_projects(directory):
    a = root(directory)
    child(directory, a)
    child(directory, a)
    page = directory.view(actor=actor(directory, a), limit=1)
    assert page.remaining == 1 and page.next_cursor
    root(directory)
    assert len(directory.view(actor=actor(directory, a), limit=1, cursor=page.next_cursor).children) == 1
    with pytest.raises(AgentConflict, match="cursor_expired"):
        directory.view(actor=actor(directory, a, subject="another-user"), cursor=page.next_cursor)
    child(directory, a)
    with pytest.raises(AgentConflict, match="cursor_expired"):
        directory.view(actor=actor(directory, a), cursor=page.next_cursor)


def test_policy_uses_authenticated_actor_and_actual_project_not_persistent_owner(tmp_path):
    denied = set()
    checks = []

    def policy(bound_actor, target, op):
        checks.append((bound_actor.subject_id, bound_actor.agent_uid, target.uid, target.project_id, op))
        return (bound_actor.subject_id, target.uid, op) not in denied

    project = uuid4().hex
    directory = AgentDirectory(tmp_path, access=policy)
    try:
        a = root(directory, project)
        assert checks[-1] == ("local-user", None, a.uid, project, "create")
        owned = child(directory, a)
        denied.add(("visitor", owned.uid, "read"))
        visitor = actor(directory, a, subject="visitor")
        assert directory.view(actor=visitor).children == ()
        with pytest.raises(AgentDenied, match="unavailable"):
            directory.authorize_read(actor=visitor, target_uid=owned.uid)
        assert checks[-1][0] == "visitor"
        denied.add(("visitor", owned.uid, "manage"))
        with pytest.raises(AgentDenied, match="unavailable"):
            directory.close_child(actor=visitor, target_uid=owned.uid, expected_epoch=0)
    finally:
        directory.close()


def test_begin_and_advance_cannot_bypass_manager_or_reopen_cancelled_turn(directory):
    a = root(directory)
    owned = child(directory, a)
    with pytest.raises(AgentDenied, match="management_changed"):
        start(directory, owned)
    active = start(directory, owned, manager=a)
    cancelling = advance(directory, active, AgentState.CANCELLING)
    with pytest.raises(AgentConflict, match="state_invalid"):
        advance(directory, cancelling, AgentState.RUNNING)
    stopped = advance(directory, cancelling, AgentState.INTERRUPTED)
    later = start(directory, stopped, manager=a)
    advance(directory, later, AgentState.COMPLETED)
    with pytest.raises(AgentConflict, match="turn_changed"):
        directory.begin_turn(actor=actor(directory, a), target_uid=owned.uid,
                             turn_id=active.turn_id, expected_epoch=owned.owner_epoch,
                             expected_last_turn_id=owned.last_turn_id)


def test_restart_preserves_identity_but_never_restores_execution(tmp_path):
    directory = AgentDirectory(tmp_path, access=lambda *args: True)
    a = advance(directory, start(directory, root(directory)), AgentState.RUNNING)
    stale = actor(directory, a)
    directory.close()
    restored = AgentDirectory(tmp_path, access=lambda *args: True)
    try:
        with pytest.raises(AgentDenied, match="actor_epoch_changed"):
            restored.view(actor=stale)
        with pytest.raises(AgentConflict, match="turn_changed"):
            restored.advance_turn(uid=a.uid, turn_id=a.turn_id, state=AgentState.COMPLETED,
                                  runtime_epoch=stale.runtime_epoch, expected_epoch=a.owner_epoch)
        actor_now = AgentActor(a.subject_id, restored.runtime_epoch, a.uid, a.owner_epoch)
        record = restored.view(actor=actor_now).self_agent
        assert record.state is AgentState.INTERRUPTED and record.turn_id is None
        with pytest.raises(AgentConflict, match="turn_changed"):
            restored.begin_turn(actor=actor_now, target_uid=a.uid,
                                turn_id=a.turn_id, expected_epoch=a.owner_epoch,
                                expected_last_turn_id=a.last_turn_id)
        assert start(restored, record).turn_id != a.turn_id
    finally:
        restored.close()


def test_history_is_durable_paged_and_has_no_automatic_task_cleanup(tmp_path):
    uid = uuid4().hex
    history = ConversationHistory(tmp_path)
    history.create(uid)
    append(history, uid, 0, payload={"text": "first"})
    append(history, uid, 1, payload={"text": "second"})
    with pytest.raises(HistoryError, match="sequence_conflict"):
        append(history, uid, 1)
    history.close()
    restored = ConversationHistory(tmp_path)
    try:
        first = restored.read(uid, limit=1)
        assert first.has_more and first.next_sequence == 1 and not first.tail_incomplete
        assert restored.read(uid, after_sequence=1).events[0]["payload"]["text"] == "second"
    finally:
        restored.close()


def test_unknown_append_receipt_reconciles_same_id_and_sequence_without_rewriting(tmp_path, monkeypatch):
    uid, event_id = uuid4().hex, uuid4().hex
    history = ConversationHistory(tmp_path)
    history.create(uid)
    fsync = os.fsync
    attempts = 0

    def fail_first_sync(descriptor):
        nonlocal attempts
        attempts += 1
        if attempts == 1:
            raise OSError("simulated ambiguous flush")
        return fsync(descriptor)

    monkeypatch.setattr(os, "fsync", fail_first_sync)
    try:
        payload = {"text": "same event"}
        with pytest.raises(HistoryWriteUnknown) as caught:
            append(history, uid, 0, payload=payload, event_id=event_id)
        receipt = caught.value
        assert (receipt.conversation_id, receipt.sequence, receipt.event_id) == (uid, 1, event_id)
        existing = history.read(uid).events
        assert len(existing) == 1
        assert append(history, uid, 0, payload=payload, event_id=event_id) == existing[0]
        assert history.read(uid).events == existing and attempts == 2
        with pytest.raises(HistoryError, match="event_id_conflict"):
            append(history, uid, 0, payload={"text": "changed"}, event_id=event_id)
    finally:
        history.close()


def test_delete_refuses_unknown_files_and_never_follows_attachment_paths(tmp_path):
    uid = uuid4().hex
    history = ConversationHistory(tmp_path / "internal")
    original = tmp_path / "user-original.txt"
    original.write_text("keep")
    try:
        history.create(uid)
        append(history, uid, 0, kind="attachment.reference", payload={"path": str(original)})
        unknown = history.root / uid / "unknown.txt"
        unknown.write_text("owned by someone else")
        with pytest.raises(HistoryError, match="unrecognized"):
            history.delete_records(uid)
        unknown.unlink()
        history.delete_records(uid)
        history.delete_records(uid)
        assert original.read_text() == "keep"
    finally:
        history.close()


def test_hardlinked_journal_is_not_owned_and_cannot_be_appended_or_deleted(tmp_path):
    uid = uuid4().hex
    history = ConversationHistory(tmp_path / "internal")
    source = tmp_path / "outside.txt"
    source.write_bytes(b"outside")
    try:
        history.create(uid)
        path = history.root / uid / "events.jsonl"
        path.unlink()
        try:
            os.link(source, path)
        except OSError:
            pytest.skip("test filesystem does not support hard links")
        with pytest.raises(HistoryError, match="storage_unavailable"):
            append(history, uid, 0)
        with pytest.raises(HistoryError, match="storage_unavailable"):
            history.delete_records(uid)
        assert source.read_bytes() == b"outside"
    finally:
        history.close()


def test_torn_tail_preserves_verified_prefix_and_blocks_append_without_repair(tmp_path):
    uid = uuid4().hex
    history = ConversationHistory(tmp_path)
    history.create(uid)
    first = append(history, uid, 0)
    history.close()
    path = tmp_path / uid / "events.jsonl"
    corrupt = path.read_bytes() + b'{"sequence":2'
    path.write_bytes(corrupt)
    restored = ConversationHistory(tmp_path)
    try:
        page = restored.read(uid)
        assert page.events == (first,) and page.tail_incomplete and not page.has_more
        with pytest.raises(HistoryError, match="history_incomplete"):
            append(restored, uid, 1)
        assert path.read_bytes() == corrupt
    finally:
        restored.close()


@pytest.mark.parametrize("invalid", [
    {"sequence": True}, {"version": 1.0}, {"payload": []}, {"event_id": "not-an-id"}, {"unknown": 1},
])
def test_cold_history_rejects_noncanonical_envelope(tmp_path, invalid):
    uid = uuid4().hex
    history = ConversationHistory(tmp_path)
    history.create(uid)
    history.close()
    event = {"version": 1, "sequence": 1, "event_id": uuid4().hex, "kind": "message", "payload": {}}
    event.update(invalid)
    (tmp_path / uid / "events.jsonl").write_bytes((json.dumps(event) + "\n").encode("utf-8"))
    restored = ConversationHistory(tmp_path)
    try:
        with pytest.raises(HistoryError, match="history_invalid"):
            restored.read(uid)
    finally:
        restored.close()


def test_sparse_history_index_pages_across_block_boundary(tmp_path):
    uid = uuid4().hex
    history = ConversationHistory(tmp_path)
    history.create(uid)
    history.close()
    path = tmp_path / uid / "events.jsonl"
    with path.open("w", encoding="utf-8") as stream:
        for index in range(260):
            stream.write(json.dumps({
                "version": 1, "sequence": index + 1, "event_id": uuid4().hex,
                "kind": "message", "payload": {},
            }) + "\n")
    restored = ConversationHistory(tmp_path)
    try:
        page = restored.read(uid, after_sequence=126, limit=5)
        assert [event["sequence"] for event in page.events] == [127, 128, 129, 130, 131]
        assert len(restored._offsets[uid].offsets) == 3
        append(restored, uid, 260)
        assert restored.read(uid, after_sequence=260).events[0]["sequence"] == 261
    finally:
        restored.close()


def test_agent_mutation_writes_only_its_project_and_unknown_does_not_rewrite(directory, monkeypatch):
    a, b = root(directory), root(directory)
    writes = []
    original = os.replace
    created = uuid4().hex

    def replace_then_fail(source, target):
        writes.append(target.name)
        original(source, target)
        raise OSError("simulated failure after replace")

    monkeypatch.setattr(os, "replace", replace_then_fail)
    with pytest.raises(AgentConflict, match="persistence_unknown"):
        directory.spawn(actor=actor(directory, a), uid=created)
    with pytest.raises(AgentConflict, match="persistence_unknown"):
        child(directory, a)
    with pytest.raises(AgentConflict, match="identity_conflict"):
        directory.spawn(actor=actor(directory, b), uid=created)
    assert directory.view(actor=actor(directory, b)).self_agent == b
    assert writes == [f"agents-{a.project_id}.json"]
