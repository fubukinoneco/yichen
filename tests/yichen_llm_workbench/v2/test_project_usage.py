from __future__ import annotations

from dataclasses import replace
import json
import os
from threading import get_ident
from time import monotonic_ns
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.conversation_framework import project_usage
from core.conversation_framework.project_usage import ProjectUsageError, ProjectUsageStore, UsageSource, owner_scope
from core.yichen_llm_workbench.v2.agent_runtime.ledger import usage_fact
from core.yichen_llm_workbench.v2.agent_runtime.timeline import PhysicalTiming
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory, HistoryError


def uid():
    return uuid4().hex


def fact(step, *, kind="model", input_tokens=None, output_tokens=None, cached=None, reasoning=None, unknown=False):
    return {"turn_id": uid(), "turn_epoch": uid(), **usage_fact(step, kind=kind,
        usage={"input_tokens": input_tokens, "output_tokens": output_tokens, "provider_usage": {
            "input_tokens_details": {"cached_tokens": cached}, "output_tokens_details": {"reasoning_tokens": reasoning},
        }}, unknown=unknown, timings={})}


def append(history, source_id, kind, payload):
    sequence, _, _ = history.locate(source_id)
    return history.append(source_id, event_id=uid(), expected_sequence=sequence, kind=kind, payload=payload)


def source(*, project=None, session=None, history_id=None, owner="owner", missing_ok=False):
    project = uid() if project is None else project
    session = uid() if session is None else session
    return UsageSource(project, session, session if history_id is None else history_id,
                       owner_scope("workspace", project, session, owner), missing_ok)


@pytest.fixture
def journal(tmp_path):
    history = ConversationHistory(tmp_path / "history")
    try:
        yield history, ProjectUsageStore(tmp_path / "usage")
    finally:
        history.close()


def test_live_usage_is_incremental_deduped_nullable_and_counted_once(journal, monkeypatch):
    history, store = journal
    main = source()
    child = source(project=main.project_id, session=main.conversation_id, history_id=uid())
    history.create(main.history_id)
    history.create(child.history_id)
    first, second = uid(), uid()
    append(history, main.history_id, "message", {"role": "user", "text": "ordinary history body"})
    append(history, main.history_id, "model.usage", fact(first, input_tokens=21, output_tokens=8, cached=12, reasoning=3))
    updated = fact(first, input_tokens=19, output_tokens=8, cached=12, reasoning=3)
    append(history, main.history_id, "model.usage", updated)
    append(history, main.history_id, "model.usage", updated)
    append(history, main.history_id, "model.usage", fact(second, kind="compaction"))
    # The same step identifier in another authority is a different source key.
    append(history, child.history_id, "model.usage", fact(first, kind="approval_review", input_tokens=9, output_tokens=0))
    append(history, child.history_id, "model.usage", fact(uid(), unknown=True))
    calls = []
    reader = history.usage_events

    def observe(history_id, **kwargs):
        calls.append((history_id, kwargs.get("after_sequence", 0)))
        result = reader(history_id, **kwargs)
        assert all(event["kind"] == "model.usage" for event in result.events)
        return result

    monkeypatch.setattr(history, "usage_events", observe)
    result = store.read(main.project_id, [main, child], history, allow_retired=lambda *_: True)
    assert result["totals"] == {"input_tokens": 28, "output_tokens": 8, "total_tokens": 36,
                                "cached_input_tokens": 12, "reasoning_output_tokens": 3}
    assert result["coverage"] == {"input_tokens": 2, "output_tokens": 2, "total_tokens": 2,
                                  "cached_input_tokens": 1, "reasoning_output_tokens": 1}
    assert result["requests"] == {"total": 4, "reported": 2, "unreported": 1, "unknown": 1,
                                  "model": 2, "compaction": 1, "approval_review": 1}
    assert result["partial"] and result["sources"] == {"live": 2, "retired": 0, "incomplete": 0}
    calls.clear()
    append(history, main.history_id, "model.usage", fact(second, kind="compaction", input_tokens=0, output_tokens=0))
    final = store.read(main.project_id, [main, child], history, allow_retired=lambda *_: True)
    assert set(calls) == {(main.history_id, 5), (child.history_id, 2)}
    assert final["totals"] == result["totals"] and final["coverage"]["total_tokens"] == 3
    assert final["requests"]["unknown"] == 1 and final["requests"]["unreported"] == 0


def test_child_stage_recovery_and_source_retirement_never_double_count_or_keep_text(journal, tmp_path):
    history, store = journal
    main = source()
    child = source(project=main.project_id, session=main.conversation_id, history_id=uid())
    history.create(main.history_id)
    history.create(child.history_id)
    step = uid()
    append(history, child.history_id, "message", {"role": "user", "text": "private-body-not-retained"})
    append(history, child.history_id, "model.usage", fact(step, input_tokens=11, output_tokens=5))
    store.stage(child, history)
    assert store.read(main.project_id, [main, child], history, allow_retired=lambda *_: True)["totals"]["total_tokens"] == 16
    # A fresh owner can finalize a committed child tombstone using only its staged source proof.
    recovered = ProjectUsageStore(tmp_path / "usage")
    recovered.retain_child(main.project_id, child.history_id, history)
    overlapping = recovered.read(main.project_id, [main, child], history, allow_retired=lambda *_: True)
    assert overlapping["totals"]["total_tokens"] == 16 and overlapping["sources"]["retired"] == 0
    history.delete_records(child.history_id)
    recovered.retain_child(main.project_id, child.history_id, history)
    retired = recovered.read(main.project_id, [main], history, allow_retired=lambda *_: True)
    assert retired["totals"]["total_tokens"] == 16 and retired["sources"]["retired"] == 1
    path = tmp_path / "usage" / main.project_id / (child.history_id + ".usage.json")
    payload = path.read_text(encoding="utf-8")
    assert "private-body-not-retained" not in payload and step not in payload and '"owner"' not in payload
    assert "snapshot_sha256" in json.loads(payload)
    denied = recovered.read(main.project_id, [main], history, allow_retired=lambda *_: False)
    assert denied["requests"]["total"] == 0 and all(value is None for value in denied["totals"].values())
    recovered.delete(main.project_id)
    recovered.delete(main.project_id)
    assert not path.exists()


def _atomic_orphan(path):
    return path.with_name(f".{path.name}.{os.getpid()}.{get_ident()}.{uid()}.tmp")


def test_project_delete_recovers_exact_stage_and_archive_orphans(journal, tmp_path):
    history, store = journal
    main = source()
    child = source(project=main.project_id, session=main.conversation_id, history_id=uid())
    for row in (main, child):
        history.create(row.history_id)
    append(history, main.history_id, "model.usage", fact(uid(), input_tokens=10, output_tokens=7))
    store.retain(main, history)
    store.stage(child, history)
    directory = tmp_path / "usage" / main.project_id
    for target in (directory / (main.history_id + ".usage.json"), directory / (child.history_id + ".stage.json")):
        _atomic_orphan(target).write_bytes(b"partial replacement bytes")
    reopened = ProjectUsageStore(directory.parent)
    result = reopened.read(main.project_id, [], history, allow_retired=lambda *_: True)
    assert result["totals"]["total_tokens"] == 17 and not result["partial"]
    reopened.delete(main.project_id)
    assert not directory.exists()


@pytest.mark.parametrize("kind", ("foreign", "hardlink", "symlink"))
def test_project_delete_never_purges_unowned_or_linked_entries(journal, tmp_path, kind, monkeypatch):
    history, store = journal
    main = source()
    history.create(main.history_id)
    store.retain(main, history)
    directory = tmp_path / "usage" / main.project_id
    archive = directory / (main.history_id + ".usage.json")
    orphan = _atomic_orphan(archive)
    outside = tmp_path / "outside"
    outside.write_bytes(b"foreign data")
    if kind == "foreign":
        foreign = orphan.with_suffix(".tmp.foreign")
        foreign.write_bytes(outside.read_bytes())
        expected = ProjectUsageError
        error_code = "unrecognized_file"
    else:
        foreign = orphan
        try:
            if kind == "hardlink":
                os.link(outside, foreign)
            else:
                foreign.symlink_to(outside)
        except OSError:
            # Windows test sandboxes may prohibit creating links. Simulate the
            # OS metadata at the regular-file check, not the check itself.
            foreign.write_bytes(outside.read_bytes())
            if kind == "hardlink":
                from types import SimpleNamespace

                real_lstat = type(foreign).lstat

                def lstat(path, *args, **kwargs):
                    info = real_lstat(path, *args, **kwargs)
                    return SimpleNamespace(st_mode=info.st_mode, st_nlink=2) if path == foreign else info

                monkeypatch.setattr(type(foreign), "lstat", lstat)
            else:
                from core.yichen_llm_workbench.v2.store.store import TaskExecutionStore

                real_redirected = TaskExecutionStore._is_redirected_path
                monkeypatch.setattr(TaskExecutionStore, "_is_redirected_path", staticmethod(
                    lambda path: path == foreign or real_redirected(path)))
        expected = HistoryError
        error_code = "storage_unavailable" if kind == "hardlink" else "link_rejected"
    with pytest.raises(expected, match=error_code):
        store.delete(main.project_id)
    assert archive.is_file() and foreign.read_bytes() == outside.read_bytes() == b"foreign data"


def test_project_delete_refuses_a_regular_entry_replaced_after_preflight(journal, tmp_path, monkeypatch):
    history, store = journal
    main = source()
    history.create(main.history_id)
    store.retain(main, history)
    directory = tmp_path / "usage" / main.project_id
    orphan = _atomic_orphan(directory / (main.history_id + ".usage.json"))
    orphan.write_bytes(b"original writer bytes")
    replacement = tmp_path / "replacement"
    replacement.write_bytes(b"unrelated new object")
    real_verify = project_usage._PinnedDirectoryAuthority.verify_live_epoch_hold
    replaced = []

    def replace_before_removal(authority):
        real_verify(authority)
        if not replaced:
            os.replace(replacement, orphan)
            replaced.append(True)

    monkeypatch.setattr(project_usage._PinnedDirectoryAuthority, "verify_live_epoch_hold", replace_before_removal)
    with pytest.raises(ProjectUsageError, match="archive_unknown"):
        store.delete(main.project_id)
    assert replaced and orphan.read_bytes() == b"unrelated new object"


def test_missing_legacy_and_physical_pending_are_not_fabricated_as_zero(journal):
    history, store = journal
    main = source()
    history.create(main.history_id)
    pending = PhysicalTiming.model("model", uid(), uid(), uid())
    append(history, main.history_id, "timing.segment", pending.marker)
    append(history, main.history_id, "turn.state", {"turn_id": uid(), "turn_epoch": uid(), "state": "waiting_model"})
    missing = source(project=main.project_id)
    result = store.read(main.project_id, [main, missing], history, allow_retired=lambda *_: True)
    assert result["sources"]["incomplete"] == 2 and result["partial"]
    assert result["requests"]["total"] == result["requests"]["unknown"] == 0
    assert all(value is None for value in result["totals"].values())
    store.retain(missing, history)
    assert store.read(main.project_id, [], history, allow_retired=lambda *_: True)["sources"]["incomplete"] == 1


def test_not_executed_timing_does_not_count_and_real_usage_closes_gap(journal):
    history, store = journal
    main = source()
    history.create(main.history_id)
    step, turn, epoch = uid(), uid(), uid()
    pending = PhysicalTiming.model("model", step, turn, epoch)
    append(history, main.history_id, "turn.state", {"turn_id": turn, "turn_epoch": epoch, "state": "waiting_model"})
    append(history, main.history_id, "timing.segment", pending.marker)
    result = store.read(main.project_id, [main], history, allow_retired=lambda *_: True)
    assert result["partial"] and result["requests"]["total"] == 0
    append(history, main.history_id, "timing.segment", pending.settle("not_executed"))
    result = store.read(main.project_id, [main], history, allow_retired=lambda *_: True)
    assert not result["partial"] and result["requests"]["total"] == 0
    step, turn, epoch = uid(), uid(), uid()
    actual = PhysicalTiming.model("model", step, turn, epoch)
    append(history, main.history_id, "timing.segment", actual.marker)
    now = monotonic_ns()
    actual.observe(now, now)
    append(history, main.history_id, "timing.segment", actual.settle("succeeded"))
    result = store.read(main.project_id, [main], history, allow_retired=lambda *_: True)
    assert result["partial"] and result["requests"]["total"] == 0
    append(history, main.history_id, "model.usage", {**fact(step, input_tokens=8, output_tokens=2),
                                                    "turn_id": turn, "turn_epoch": epoch})
    result = store.read(main.project_id, [main], history, allow_retired=lambda *_: True)
    assert not result["partial"] and result["requests"]["total"] == 1 and result["totals"]["total_tokens"] == 10


def test_project_usage_authorizes_each_source_and_survives_session_and_child_deletion(tmp_path):
    admin = FrameworkActor("core-person", "workspace", core_admin=True)
    visitor = FrameworkActor("visitor", "workspace", features=frozenset({"project.read", "session.read"}))
    active = [admin]
    owner = ConversationFramework(tmp_path / "framework", resolve_actor=lambda: active[0], model_options=lambda: ())

    def call(op, **payload):
        return owner.dispatch("conversation.framework." + op, payload)

    def create_session(title):
        return call("session.create", mutation_id=uid(), project_id=project, title=title)["session"]["session"]["conversation_id"]

    try:
        project = call("project.create", mutation_id=uid(), title="Usage fixture")["project"]["project_id"]
        visible, hidden = create_session("Visible"), create_session("Hidden")
        sessions = owner._catalog.state.sessions
        first = sessions[visible]
        append(owner._history, visible, "model.usage", fact(uid(), input_tokens=4, output_tokens=2))
        append(owner._history, hidden, "model.usage", fact(uid(), input_tokens=40, output_tokens=20))
        with owner._guard, owner._agent_actor(admin, owner._agents.owner_record(first.agent_uid)) as acting:
            child = owner._agents.spawn(actor=acting, uid=uid())
        owner._history.create(child.uid)
        append(owner._history, child.uid, "model.usage", fact(uid(), input_tokens=3, output_tokens=1))
        binding = owner.issue_binding(project, visible)
        with owner._guard:
            context = owner._issued[binding]
            owner._stage_child_usage(context, (child.uid,))
            with owner._agent_actor(admin, owner._agents.owner_record(first.agent_uid)) as acting:
                assert owner._agents.close_child(actor=acting, target_uid=child.uid, expected_epoch=0) == (child.uid,)
        owner._finish_child_cleanup(project, (child.uid,))
        assert call("project.usage", project_id=project)["totals"]["total_tokens"] == 70
        owner.set_grant(project_id=project, subject_id=visitor.subject_id, rights=frozenset({"read"}),
                        expected_revision=owner._catalog.state.projects[project].revision, registered_actor=visitor)
        owner.set_grant(project_id=project, conversation_id=visible, subject_id=visitor.subject_id,
                        rights=frozenset({"read"}), expected_revision=owner._catalog.state.sessions[visible].revision,
                        registered_actor=visitor)
        active[0] = visitor
        assert call("project.usage", project_id=project)["totals"]["total_tokens"] == 6
        assert call("project.usage", project_id=project)["sources"] == {"live": 1, "retired": 0, "incomplete": 0}
        active[0] = replace(visitor, features=visitor.features | {"agent.read"}, permission_revision=1)
        assert call("project.usage", project_id=project)["totals"]["total_tokens"] == 10
        active[0] = admin
        call("session.delete", mutation_id=uid(), project_id=project, conversation_id=visible,
             expected_revision=owner._catalog.state.sessions[visible].revision, expected_owner_epoch=0)
        assert call("project.usage", project_id=project)["totals"]["total_tokens"] == 70
        active[0] = visitor
        assert call("project.usage", project_id=project)["totals"]["total_tokens"] is None
        active[0] = admin
        call("project.delete", mutation_id=uid(), project_id=project,
             expected_revision=owner._catalog.state.projects[project].revision, confirm_internal_only=True)
        assert not (owner.root / "project-usage" / project).exists()
        with pytest.raises(FrameworkError, match="project_denied"):
            call("project.usage", project_id=project)
    finally:
        owner.close()


def test_failed_archive_keeps_journal_and_resumes_existing_delete_intent(tmp_path, monkeypatch):
    actor = FrameworkActor("local-owner", "workspace", core_admin=True)
    root = tmp_path / "framework"

    def opened():
        return ConversationFramework(root, resolve_actor=lambda: actor, model_options=lambda: ())

    owner = opened()
    try:
        project = owner.dispatch("conversation.framework.project.create", {
            "mutation_id": uid(), "title": "Archive gate",
        })["project"]["project_id"]
        session = owner.dispatch("conversation.framework.session.create", {
            "mutation_id": uid(), "project_id": project, "title": "Source",
        })["session"]
        history_id = session["session"]["conversation_id"]
        journal = root / "history" / history_id / "events.jsonl"
        append(owner._history, history_id, "model.usage", fact(uid(), input_tokens=7, output_tokens=6))
        original = journal.read_bytes()
        request = {"mutation_id": uid(), "project_id": project, "conversation_id": history_id,
                   "expected_revision": session["revision"], "expected_owner_epoch": 0}
        with monkeypatch.context() as temporary:
            def fail_archive(*_args, **_kwargs):
                raise OSError("fixture archive interruption")

            temporary.setattr(ProjectUsageStore, "_write_archive", staticmethod(fail_archive))
            with pytest.raises(FrameworkError, match="deletion_result_unknown"):
                owner.dispatch("conversation.framework.session.delete", request)
        assert journal.read_bytes() == original
        assert owner._catalog.state.sessions[history_id].state == "deleting"
        owner.close()
        owner = opened()
        owner.recover_cleanup()
        assert not journal.exists()
        result = owner.dispatch("conversation.framework.project.usage", {"project_id": project})
        assert result["totals"]["total_tokens"] == 13 and result["sources"] == {"live": 0, "retired": 1, "incomplete": 0}
        assert owner.dispatch("conversation.framework.session.delete", request)["session"]["state"] == "closed"
    finally:
        owner.close()


def test_live_read_budget_resumes_cursor_and_corrupt_archive_is_not_disclosed(journal, tmp_path, monkeypatch):
    history, store = journal
    main = source()
    history.create(main.history_id)
    for _ in range(265):
        append(history, main.history_id, "model.usage", fact(uid(), input_tokens=1, output_tokens=1))
    monkeypatch.setattr(project_usage, "_READ_EVENT_BUDGET", 256)
    partial = store.read(main.project_id, [main], history, allow_retired=lambda *_: True)
    assert partial["requests"]["total"] == 256 and partial["partial"]
    full = store.read(main.project_id, [main], history, allow_retired=lambda *_: True)
    assert full["requests"]["total"] == 265 and not full["partial"]
    store.retain(main, history)
    history.delete_records(main.history_id)
    directory = tmp_path / "usage" / main.project_id
    (directory / "unexpected.name").write_bytes(b"opaque")
    (directory / (uid() + ".usage.json")).write_bytes(b"not valid JSON")
    ordinary = store.read(main.project_id, [], history, allow_retired=lambda _, scope, owner: scope == main.conversation_id
                          and owner == main.owner_scope_sha256)
    assert ordinary["requests"]["total"] == 265 and not ordinary["partial"]
    core = store.read(main.project_id, [], history, allow_retired=lambda *_: True)
    assert core["requests"]["total"] == 265 and core["partial"] and core["sources"]["incomplete"] == 2
