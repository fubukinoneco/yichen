from __future__ import annotations

from datetime import datetime, timedelta, timezone
from types import SimpleNamespace

import pytest

from core.beichen_hub.xingshi_graph.notebook_v3 import (
    EMOTION_EXPRESSION_SCOPE,
    LEDGER_COMPLETION_SUMMARY_HINT,
    LEDGER_SYSTEM_FOOTER,
    TEMPORARY_MEMO_GUIDE,
    ActiveStatusSnapshot,
    NotebookIncrementalBackupService,
    NotebookIncrementalRestoreService,
    SQLiteNotebookV3Repository,
    ThreadLedgerRef,
)
from core.beichen_hub.contracts import (
    ContextQuery,
    LedgerLifecycleOperation,
    LedgerLifecycleOutbox,
    LogicalWorkThreadRef,
    LogicalWorkThreadTerminalKind,
    new_event_id,
    new_invocation_id,
    new_run_id,
)
from core.beichen_hub.xingshi_graph.context_provider import (
    SQLiteNotebookV3ContextProvider,
)
from core.beichen_hub.xingshi_graph.notebook_capabilities import (
    NotebookV3CapabilityProvider,
)
from core.beichen_hub.prompting.context import CompositeContextProvider
from core.beichen_hub.prompting.modules.memory_context import render_memory_context
from core.beichen_hub.errors import HUB_CAPABILITY_ARGUMENTS_INVALID, HubRuntimeError
from core.beichen_hub.xingshi_graph.thread_ledger_adapter import (
    NotebookThreadLedgerAdapter,
)


def _repository(tmp_path):
    repository = SQLiteNotebookV3Repository(tmp_path / "notebook.sqlite3")
    repository.start()
    return repository


def test_active_note_tool_explains_field_specific_reason_before_writing(tmp_path) -> None:
    repository = _repository(tmp_path)
    try:
        registration = next(
            item for item in NotebookV3CapabilityProvider(repository).load()
            if item.definition.llm_name == "xsy_active_note_set"
        )
        arguments = {
            "field_key": "self_reflection_reference",
            "content": "Distinguish acceptance from a verified outcome.",
            "reason": "This is not an emotion field.",
        }
        with pytest.raises(HubRuntimeError) as caught:
            registration.handler.execute(arguments, None)
        assert caught.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert "Omit reason" in str(caught.value)
        assert all(field.revision == 0 for field in repository.read_active_notes())
        arguments.pop("reason")
        result = registration.handler.execute(arguments, None)
        assert result["disposition"] == "updated"
        assert "revision" not in result["field"]
        assert set(result["field"]) == {"field_key", "modified_at"}
        assert result["field"]["field_key"] == arguments["field_key"]
        assert result["field"]["modified_at"] is not None
        assert "expected_revision" not in registration.definition.input_schema["properties"]
        assert "省略" in registration.definition.input_schema["properties"]["reason"]["description"]

        registrations = NotebookV3CapabilityProvider(repository).load()
        assert all(
            "revision" not in str(item.definition.input_schema).lower()
            for item in registrations
        )
        read_registration = next(
            item for item in registrations
            if item.definition.llm_name == "xsy_active_note_read"
        )
        read_result = read_registration.handler.execute({}, None)
        assert all("revision" not in field for field in read_result["fields"])
        assert all("expression_scope" not in field for field in read_result["fields"])
        assert next(
            field for field in read_result["fields"]
            if field["field_key"] == arguments["field_key"]
        )["content"] == arguments["content"]
        history_registration = next(
            item for item in registrations
            if item.definition.llm_name == "xsy_active_note_history"
        )
        history = history_registration.handler.execute(
            {"field_key": "self_reflection_reference"}, None
        )["history"]
        assert len(history) == 1
        assert not ({"revision", "revision_id", "content_sha256", "expression_scope"} & set(history[0]))
        assert history[0]["content"] == arguments["content"]

        emotion_content = "Calm and ready to continue."
        emotion_reason = "The previous work is complete."
        emotion_arguments = {
            "field_key": "emotion_calibration",
            "content": emotion_content,
            "reason": emotion_reason,
        }
        emotion_set = registration.handler.execute(emotion_arguments, None)
        assert emotion_set["disposition"] == "updated"
        unchanged = registration.handler.execute(emotion_arguments, None)
        assert unchanged["disposition"] == "unchanged"
        assert unchanged["field"] == emotion_set["field"]
        assert "无需为此原样重发或额外查询" in unchanged["guidance"]
        assert emotion_content not in str(unchanged)
        assert emotion_reason not in str(unchanged)
        assert unchanged["remaining_characters"] == emotion_set["remaining_characters"]
        assert unchanged["estimated_total_tokens"] == emotion_set["estimated_total_tokens"]
        assert unchanged["reflection_due"] == emotion_set["reflection_due"]
        emotion = next(
            field for field in read_registration.handler.execute({}, None)["fields"]
            if field["field_key"] == "emotion_calibration"
        )
        assert emotion["content"] == emotion_content
        assert emotion["reason"] == emotion_reason
        assert "expression_scope" not in emotion
        emotion_history = history_registration.handler.execute(
            {"field_key": "emotion_calibration"}, None
        )["history"]
        assert len(emotion_history) == 1
        assert emotion_history[0]["content"] == emotion_content
        assert "expression_scope" not in emotion_history[0]
        assert next(
            field for field in repository.read_active_notes()
            if field.field_key == "emotion_calibration"
        ).expression_scope == EMOTION_EXPRESSION_SCOPE
        reason_update = registration.handler.execute(
            {**emotion_arguments, "reason": "The next task is ready."}, None
        )
        assert reason_update["disposition"] == "updated"

        clear_registration = next(
            item for item in registrations
            if item.definition.llm_name == "xsy_active_note_clear"
        )
        cleared = clear_registration.handler.execute(
            {"field_key": arguments["field_key"]}, None
        )
        assert cleared["disposition"] == "updated"
        assert set(cleared["field"]) == {"field_key", "modified_at"}
        assert next(
            field for field in repository.read_active_notes()
            if field.field_key == arguments["field_key"]
        ).content == ""
        repeated_clear = clear_registration.handler.execute(
            {"field_key": arguments["field_key"]}, None
        )
        assert repeated_clear["disposition"] == "unchanged"
        assert repeated_clear["field"] == cleared["field"]
        assert "无需为此原样重发或额外查询" in repeated_clear["guidance"]
    finally:
        repository.stop()


def test_memo_tools_explain_replacement_and_keep_unfinished_and_other_notes(tmp_path) -> None:
    repository = _repository(tmp_path)
    try:
        tools = {
            item.definition.llm_name: item
            for item in NotebookV3CapabilityProvider(repository).load()
        }
        setter = tools["xsy_active_note_set"]
        assert TEMPORARY_MEMO_GUIDE in setter.definition.description
        assert "替换该字段的当前内容" in setter.definition.description
        assert "仍有未完事项" in tools["xsy_active_note_clear"].definition.description
        setter.handler.execute(
            {"field_key": "current_inner_state", "content": "Keep this valid state."}, None
        )
        setter.handler.execute(
            {"field_key": "temporary_memo", "content": "Done: A. Pending: B."}, None
        )
        setter.handler.execute(
            {"field_key": "temporary_memo", "content": "Pending: B."}, None
        )
        fields = {field.field_key: field for field in repository.read_active_notes()}
        assert fields["temporary_memo"].content == "Pending: B."
        assert fields["current_inner_state"].content == "Keep this valid state."
        tools["xsy_active_note_clear"].handler.execute({"field_key": "temporary_memo"}, None)
        fields = {field.field_key: field for field in repository.read_active_notes()}
        assert fields["temporary_memo"].content == ""
        assert fields["current_inner_state"].content == "Keep this valid state."
    finally:
        repository.stop()


def test_ledger_tools_write_query_and_clear_without_repeating_dynamic_footer(
    tmp_path,
) -> None:
    repository = _repository(tmp_path)
    logical_ref = LogicalWorkThreadRef()
    notebook_ref = ThreadLedgerRef(str(logical_ref.thread_id), logical_ref.generation)
    repository.ensure_thread_container(
        outbox_id="create-tool-ledger",
        thread_ref=notebook_ref,
        idempotency_key="thread-create-tool-ledger",
        source_run_id="run-tool-ledger",
    )
    context = SimpleNamespace(logical_work_thread=logical_ref)
    registrations = {
        item.definition.llm_name: item
        for item in NotebookV3CapabilityProvider(repository).load()
    }
    try:
        assert set(registrations).issuperset(
            {"xsy_ledger_write", "xsy_ledger_query", "xsy_ledger_clear"}
        )
        assert not {
            "xsy_ledger_list",
            "xsy_ledger_get",
            "xsy_ledger_create",
            "xsy_ledger_update",
            "xsy_ledger_finish",
        } & set(registrations)

        empty = registrations["xsy_ledger_query"].handler.execute({}, context)
        assert empty == {"tasks": []}
        with pytest.raises(HubRuntimeError) as missing_goal:
            registrations["xsy_ledger_write"].handler.execute({}, context)
        assert missing_goal.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert "nonempty goal" in missing_goal.value.message

        created_result = registrations["xsy_ledger_write"].handler.execute(
            {"goal": "complete the long task"}, context
        )
        assert created_result["disposition"] == "created"
        assert "system_footer" not in created_result
        created = created_result["task"]
        assert set(created) == {"ledger_task_id", "updated_at"}
        task_id = created["ledger_task_id"]
        with pytest.raises(HubRuntimeError) as missing_fields:
            registrations["xsy_ledger_write"].handler.execute(
                {"ledger_task_id": task_id}, context
            )
        assert missing_fields.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert "at least one writable ledger field" in missing_fields.value.message

        update = {"current_activity_and_progress": "first pass complete"}
        updated_result = registrations["xsy_ledger_write"].handler.execute(update, context)
        assert updated_result["disposition"] == "updated"
        assert "system_footer" not in updated_result
        updated = updated_result["task"]
        assert updated["ledger_task_id"] == task_id
        assert set(updated) == {"ledger_task_id", "updated_at"}
        assert "expected_revision" not in registrations[
            "xsy_ledger_write"
        ].definition.input_schema["properties"]

        unchanged = registrations["xsy_ledger_write"].handler.execute(update, context)
        assert unchanged["disposition"] == "unchanged"
        assert unchanged["task"] == updated
        assert "无需为此原样重发或额外查询" in unchanged["guidance"]
        assert update["current_activity_and_progress"] not in str(unchanged)
        assert "system_footer" not in unchanged

        queried = registrations["xsy_ledger_query"].handler.execute(
            {"ledger_task_id": task_id}, context
        )
        assert len(queried["tasks"]) == 1
        assert queried["tasks"][0]["ledger_task_id"] == task_id
        assert queried["tasks"][0]["goal"] == "complete the long task"
        assert queried["tasks"][0]["current_activity_and_progress"] == "first pass complete"
        assert queried["tasks"][0]["updated_at"] == updated["updated_at"]
        assert "system_footer" not in queried

        long_progress = ("detailed progress " * 500).strip()
        compact = registrations["xsy_ledger_write"].handler.execute(
            {"current_activity_and_progress": long_progress}, context
        )
        assert set(compact["task"]) == {"ledger_task_id", "updated_at"}
        assert long_progress not in str(compact)
        assert registrations["xsy_ledger_query"].handler.execute(
            {}, context
        )["tasks"][0]["current_activity_and_progress"] == long_progress

        cleared = registrations["xsy_ledger_clear"].handler.execute({}, context)
        assert cleared == {
            "cleared": True,
            "cleared_count": 1,
            "disposition": "updated",
            "completion_summary_hint": LEDGER_COMPLETION_SUMMARY_HINT,
        }
        assert repository.list_tasks(notebook_ref) == ()
        assert "普通正文是公开回复，不是私有小结" in cleared["completion_summary_hint"]
        assert "不另发一份重复消息" in cleared["completion_summary_hint"]
        assert "给自己一则" not in cleared["completion_summary_hint"]
        assert "beichen_outbound_list_routes" not in cleared["completion_summary_hint"]
        empty_clear = registrations["xsy_ledger_clear"].handler.execute({}, context)
        assert empty_clear["cleared"] is False
        assert empty_clear["cleared_count"] == 0
        assert empty_clear["disposition"] == "unchanged"
        assert "无需再次清空或额外查询" in empty_clear["guidance"]
        assert "completion_summary_hint" not in empty_clear
    finally:
        repository.stop()


def test_ledger_write_surfaces_recoverable_target_errors_and_clear_is_scoped(
    tmp_path,
) -> None:
    repository = _repository(tmp_path)
    logical_ref = LogicalWorkThreadRef()
    ref = ThreadLedgerRef(str(logical_ref.thread_id), logical_ref.generation)
    other_ref = ThreadLedgerRef("LWT_other_ledger", 1)
    for current, suffix in ((ref, "current"), (other_ref, "other")):
        repository.ensure_thread_container(
            outbox_id=f"create-{suffix}",
            thread_ref=current,
            idempotency_key=f"thread-create-{suffix}",
            source_run_id=f"run-{suffix}",
        )
    first = repository.create_task(ref, goal="first historical item")
    repository.create_task(ref, goal="second historical item")
    other = repository.create_task(other_ref, goal="other thread item")
    repository.set_active_note(
        "temporary_memo",
        content="shared note",
        expected_revision=0,
        modified_by="beichen",
    )
    before_clear = repository.current_change_seq()
    context = SimpleNamespace(logical_work_thread=logical_ref)
    registrations = {
        item.definition.llm_name: item
        for item in NotebookV3CapabilityProvider(repository).load()
    }
    try:
        with pytest.raises(HubRuntimeError) as ambiguous:
            registrations["xsy_ledger_write"].handler.execute(
                {"next_step": "continue"}, context
            )
        assert ambiguous.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert "xsy_ledger_query" in ambiguous.value.message

        with pytest.raises(HubRuntimeError) as missing:
            registrations["xsy_ledger_write"].handler.execute(
                {"ledger_task_id": "LDT_missing", "next_step": "continue"},
                context,
            )
        assert missing.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert "xsy_ledger_query" in missing.value.message

        exact = registrations["xsy_ledger_write"].handler.execute(
            {
                "ledger_task_id": first.ledger_task_id,
                "next_step": "continue exact item",
            },
            context,
        )
        assert exact["task"]["ledger_task_id"] == first.ledger_task_id
        assert repository.get_task(ref, first.ledger_task_id).next_step == "continue exact item"

        cleared = registrations["xsy_ledger_clear"].handler.execute({}, context)
        assert cleared["cleared_count"] == 2
        assert repository.list_tasks(ref) == ()
        assert repository.list_tasks(other_ref) == (other,)
        assert repository.read_active_notes()[2].content == "shared note"
        assert repository.release_ready_revision(ref) == 5

        delta = repository.read_backup_delta(
            after_change_seq=before_clear,
            cutoff_change_seq=repository.current_change_seq(),
        )
        deletions = [
            row
            for row in delta
            if row["table_name"] == "thread_ledger_tasks"
            and row["operation"] == "delete"
        ]
        assert len(deletions) == 2
        assert all("historical item" not in str(row["payload_json"]) for row in deletions)
    finally:
        repository.stop()


def test_context_provider_without_dynamic_status_uses_a_valid_empty_snapshot(
    tmp_path,
) -> None:
    repository = _repository(tmp_path)
    logical_ref = LogicalWorkThreadRef()
    notebook_ref = ThreadLedgerRef(str(logical_ref.thread_id), logical_ref.generation)
    repository.ensure_thread_container(
        outbox_id="create-context",
        thread_ref=notebook_ref,
        idempotency_key="thread-create-context",
        source_run_id="run-context",
    )
    repository.create_task(notebook_ref, goal="verify context snapshot")
    fragments = SQLiteNotebookV3ContextProvider(repository).query(
        ContextQuery(
            run_id=new_run_id(),
            logical_work_thread=logical_ref,
            invocation_id=new_invocation_id(),
            root_event_id=new_event_id(),
            trigger_event_id=new_event_id(),
            event_type="test.context",
            source_adapter="test",
            source_instance_id="test",
            actor_kind="user",
            actor_external_id="user",
            session_id="session",
            session_scope="private",
        )
    )

    assert fragments[0].category == "current_time"
    assert fragments[1].category == "notebook"
    assert all(
        fragment.metadata.get("active_status_revision") == "none"
        for fragment in fragments[1:]
    )


def test_unavailable_notebook_hides_tools_and_emits_one_explicit_context_warning(
    tmp_path,
) -> None:
    repository = _repository(tmp_path)

    assert NotebookV3CapabilityProvider(
        repository,
        availability_provider=lambda: False,
    ).load() == ()

    fragments = SQLiteNotebookV3ContextProvider(
        repository,
        availability_provider=lambda: False,
    ).query(
        ContextQuery(
            run_id=new_run_id(),
            logical_work_thread=LogicalWorkThreadRef(),
            invocation_id=new_invocation_id(),
            root_event_id=new_event_id(),
            trigger_event_id=new_event_id(),
            event_type="test.context",
            source_adapter="native_frontend",
            source_instance_id="native-default",
            actor_kind="user",
            actor_external_id="user",
            session_id="session",
            session_scope="private",
        )
    )

    assert [fragment.category for fragment in fragments] == [
        "current_time",
        "runtime_status",
    ]
    assert fragments[1].metadata == {"cognition_available": False}
    assert "不要声称已写入 Notebook" in fragments[1].content


def test_thread_ledger_is_generation_scoped_and_destroy_is_irreversible(tmp_path) -> None:
    repository = _repository(tmp_path)
    ref = ThreadLedgerRef("LWT_test", 1)
    ready = repository.ensure_thread_container(
        outbox_id="create-1",
        thread_ref=ref,
        idempotency_key="thread-create-1",
        source_run_id="run-1",
    )
    assert ready.container_revision == 1
    assert (
        repository.ensure_thread_container(
            outbox_id="create-1",
            thread_ref=ref,
            idempotency_key="thread-create-1",
            source_run_id="run-1",
        )
        == ready
    )

    task = repository.create_task(
        ref,
        goal="完成模块二",
        current_activity_and_progress="正在校对",
        confirmed_evidence=("工程稿已批准",),
        next_step="实现并验证",
    )
    changed = repository.update_task(
        ref,
        task.ledger_task_id,
        expected_revision=task.revision,
        current_activity_and_progress="正在施工",
        operations_and_results=("建立独立 Notebook",),
    )
    repository.finish_task(
        ref, changed.ledger_task_id, expected_revision=changed.revision
    )
    closing_revision = repository.begin_closing(ref, expected_revision=4)
    destroyed = repository.destroy_thread_container(
        outbox_id="destroy-1",
        thread_ref=ref,
        idempotency_key="thread-destroy-1",
        expected_revision=closing_revision,
        fencing_token="fence-1",
        terminal_kind="goal_completed",
        terminal_proof_id="proof-1",
        terminal_proof_receipt_id="host-proof-1",
    )
    assert destroyed.ledger_empty is True
    assert repository.destroy_thread_container(
        outbox_id="destroy-1",
        thread_ref=ref,
        idempotency_key="thread-destroy-1",
        expected_revision=closing_revision,
        fencing_token="fence-1",
        terminal_kind="goal_completed",
        terminal_proof_id="proof-1",
        terminal_proof_receipt_id="host-proof-1",
    ) == destroyed
    with pytest.raises(RuntimeError, match="generation_destroyed"):
        repository.ensure_thread_container(
            outbox_id="create-2",
            thread_ref=ref,
            idempotency_key="thread-create-2",
            source_run_id="run-2",
        )


def test_destroy_refuses_active_task_and_closing_refuses_task_writes(tmp_path) -> None:
    repository = _repository(tmp_path)
    ref = ThreadLedgerRef("LWT_busy", 1)
    repository.ensure_thread_container(
        outbox_id="create-busy",
        thread_ref=ref,
        idempotency_key="create-busy",
        source_run_id="run-busy",
    )
    task = repository.create_task(ref, goal="仍在工作")
    with pytest.raises(RuntimeError, match="not_empty"):
        repository.begin_closing(ref, expected_revision=2)
    changed = repository.update_task(
        ref,
        task.ledger_task_id,
        expected_revision=task.revision,
        next_step="账本仍可继续完成",
    )
    repository.finish_task(ref, changed.ledger_task_id, expected_revision=changed.revision)
    closing_revision = repository.begin_closing(ref, expected_revision=4)
    assert repository.begin_closing(ref, expected_revision=4) == closing_revision
    with pytest.raises(RuntimeError, match="closing"):
        repository.create_task(ref, goal="关闭后不允许新任务")


def test_m01_adapter_echoes_destroy_proof_and_replays_tombstone(tmp_path) -> None:
    repository = _repository(tmp_path)
    adapter = NotebookThreadLedgerAdapter(repository)
    ref = LogicalWorkThreadRef(thread_id="lwt_0123456789abcdef0123456789abcdef", generation=1)
    run_id = "run_0123456789abcdef0123456789abcdef"
    create = LedgerLifecycleOutbox(
        outbox_id="create-adapter",
        ref=ref,
        operation=LedgerLifecycleOperation.CREATE,
        source_run_id=run_id,
        idempotency_key="adapter:create",
    )
    ready = adapter.create_logical_work_thread(create)
    assert ready is not None and ready.ledger_revision == 1

    destroy = LedgerLifecycleOutbox(
        outbox_id="destroy-adapter",
        ref=ref,
        operation=LedgerLifecycleOperation.DESTROY,
        source_run_id=run_id,
        idempotency_key="adapter:destroy",
        expected_ledger_revision=1,
        fencing_token="immutable-fence",
        terminal_kind=LogicalWorkThreadTerminalKind.GOAL_COMPLETED,
        terminal_proof_id="lwtp_adapter_destroy",
        terminal_proof_receipt_id="host-adapter-destroy",
        terminal_proof_source_run_id=run_id,
    )
    first = adapter.destroy_logical_work_thread(destroy)
    second = adapter.destroy_logical_work_thread(destroy)
    assert first == second
    assert first is not None
    assert first.ledger_revision == 2
    assert first.ledger_empty is True
    assert first.fencing_token == "immutable-fence"
    assert first.terminal_proof_id == destroy.terminal_proof_id
    assert first.terminal_proof_receipt_id == destroy.terminal_proof_receipt_id


def test_active_note_fields_match_approved_structure_and_emotion_is_bounded(tmp_path) -> None:
    repository = _repository(tmp_path)
    fields = {field.field_key: field for field in repository.read_active_notes()}
    assert set(fields) == {
        "current_inner_state",
        "ideas_and_wishes",
        "temporary_memo",
        "self_reflection_reference",
        "interests_and_arrangements",
        "emotion_calibration",
    }
    assert "self_understanding" not in fields
    assert "ethical_values" not in fields

    memo = repository.set_active_note(
        "temporary_memo",
        content="记得核对并发恢复。",
        expected_revision=0,
        modified_by="beichen",
    )
    assert memo.display_name == "临时备忘笔记"
    with pytest.raises(ValueError, match="requires a reason"):
        repository.set_active_note(
            "emotion_calibration",
            content="有一点开心",
            expected_revision=0,
            modified_by="beichen",
        )
    emotion = repository.set_active_note(
        "emotion_calibration",
        content="有一点开心，但保持稳定",
        reason="刚完成了严谨校对",
        expected_revision=0,
        modified_by="beichen",
    )
    assert emotion.expression_scope == EMOTION_EXPRESSION_SCOPE


def test_prompt_snapshot_omits_empty_regions_and_keeps_whole_fields(tmp_path) -> None:
    repository = _repository(tmp_path)
    logical_ref = LogicalWorkThreadRef()
    ref = ThreadLedgerRef(str(logical_ref.thread_id), logical_ref.generation)
    repository.ensure_thread_container(
        outbox_id="create-prompt",
        thread_ref=ref,
        idempotency_key="create-prompt",
        source_run_id="run-prompt",
    )
    empty = repository.freeze_context(ref)
    assert empty.render_prompt_segments() == ()

    task = repository.create_task(
        ref,
        goal="验证 Prompt",
        confirmed_evidence=("账本已就绪",),
        waiting_or_blockers=("等待正式记忆水位",),
    )
    repository.set_active_note(
        "interests_and_arrangements",
        content="之后找时间了解完整语义段装配。",
        expected_revision=0,
        modified_by="beichen",
    )
    snapshot = repository.freeze_context(
        ref,
        active_status_provider=lambda: ActiveStatusSnapshot(
            revision="status-1",
            active_subagents=("巡检",),
            active_governance_votes=("人格修改；待投票：管理员甲",),
        ),
    )
    rendered = "\n\n".join(snapshot.render_prompt_segments())
    assert "[当前逻辑工作线程的自动记账]" in rendered
    assert f"ledger_task_id={task.ledger_task_id}" in rendered
    assert LEDGER_SYSTEM_FOOTER not in rendered
    assert "xsy_ledger_update" not in rendered
    assert "xsy_ledger_finish" not in rendered
    assert "[自动状态，只读]" in rendered
    assert "当前智能体任务：巡检" in rendered
    assert "[主动笔记]" in rendered
    assert "兴趣和安排" in rendered
    assert "对自己的认识" not in rendered
    assert "价值与伦理判断" not in rendered

    query = ContextQuery(
        run_id=new_run_id(),
        logical_work_thread=logical_ref,
        invocation_id=new_invocation_id(),
        root_event_id=new_event_id(),
        trigger_event_id=new_event_id(),
        event_type="message",
        source_adapter="test",
        source_instance_id="test",
        actor_kind="user",
        actor_external_id="user",
        session_id="session",
        session_scope="direct",
    )
    retrieved = CompositeContextProvider(
        (SQLiteNotebookV3ContextProvider(repository),)
    ).retrieve(query)
    ledger_fragment = next(
        item.fragment
        for item in retrieved.selected
        if item.fragment.metadata.get("notebook_segment_kind") == "thread_ledger"
    )
    assert ledger_fragment.metadata["ledger_has_content"] is True
    assert LEDGER_SYSTEM_FOOTER not in ledger_fragment.content
    final_prompt = render_memory_context(retrieved)
    assert LEDGER_SYSTEM_FOOTER in final_prompt
    assert "xsy_ledger_clear" in final_prompt
    assert LEDGER_COMPLETION_SUMMARY_HINT not in final_prompt

    assert repository.clear_tasks_current(ref) == 1
    after_clear = render_memory_context(
        CompositeContextProvider(
            (SQLiteNotebookV3ContextProvider(repository),)
        ).retrieve(query)
    )
    assert "[当前逻辑工作线程的自动记账]" not in after_clear
    assert LEDGER_SYSTEM_FOOTER not in after_clear
    assert "[主动笔记]" in after_clear


def test_reflection_scores_only_nonempty_content_older_than_seven_days(tmp_path) -> None:
    repository = _repository(tmp_path)
    assert repository.reflection_due(now=datetime.now(timezone.utc)) is False
    field = repository.set_active_note(
        "self_reflection_reference",
        content="减少无必要的重复验证。",
        expected_revision=0,
        modified_by="beichen",
    )
    modified_at = datetime.fromisoformat(field.modified_at or "")
    assert repository.reflection_due(now=modified_at + timedelta(days=7)) is False
    assert repository.reflection_due(
        now=modified_at + timedelta(days=7, microseconds=1)
    ) is True


def test_backup_delta_is_append_only_and_deletes_do_not_copy_task_body(tmp_path) -> None:
    repository = _repository(tmp_path)
    ref = ThreadLedgerRef("LWT_backup", 1)
    repository.ensure_thread_container(
        outbox_id="create-backup",
        thread_ref=ref,
        idempotency_key="create-backup",
        source_run_id="run-backup",
    )
    task = repository.create_task(ref, goal="不会保留在删除墓碑里的正文")
    before_delete = repository.current_change_seq()
    repository.finish_task(ref, task.ledger_task_id, expected_revision=task.revision)
    cutoff = repository.current_change_seq()
    delta = repository.read_backup_delta(
        after_change_seq=before_delete, cutoff_change_seq=cutoff
    )
    assert len(delta) == 1
    deletion = next(row for row in delta if row["operation"] == "delete")
    assert "不会保留" not in str(deletion["payload_json"])


def test_monthly_notebook_backup_appends_only_new_changes(tmp_path) -> None:
    repository = _repository(tmp_path)
    backup = NotebookIncrementalBackupService(repository, tmp_path / "cold-backup")
    repository.set_active_note(
        "temporary_memo",
        content="第一条",
        expected_revision=0,
        modified_by="beichen",
    )
    first = backup.run()
    assert first["status"] == "completed"
    assert first["from_change_seq"] == 1
    assert backup.run()["status"] == "noop"
    repository.set_active_note(
        "temporary_memo",
        content="第二条",
        expected_revision=1,
        modified_by="beichen",
    )
    second = backup.run()
    assert second["from_change_seq"] == first["to_change_seq"] + 1
    assert second["to_change_seq"] > first["to_change_seq"]
    assert first["segment_path"] != second["segment_path"]


def test_notebook_backup_verified_offline_restore_is_idempotent(tmp_path) -> None:
    source = _repository(tmp_path / "source")
    ref = ThreadLedgerRef("thread-restore", 1)
    source.ensure_thread_container(
        outbox_id="outbox-restore",
        thread_ref=ref,
        idempotency_key="restore-create",
        source_run_id="run-restore",
    )
    source.create_task(
        ref,
        goal="Restore this task",
        current_activity_and_progress="In progress",
        confirmed_evidence=["evidence"],
        operations_and_results=["operation"],
        next_step="Continue",
        waiting_or_blockers=[],
        source_path_ref=None,
        visibility="thread",
    )
    source.set_active_note(
        "temporary_memo",
        content="Restore this note",
        expected_revision=0,
        modified_by="beichen",
    )
    backup_directory = tmp_path / "cold-backup"
    backup = NotebookIncrementalBackupService(source, backup_directory)
    completed = backup.run()
    assert completed["status"] == "completed"
    source.stop()

    restored = SQLiteNotebookV3Repository(tmp_path / "restored.sqlite3")
    service = NotebookIncrementalRestoreService(backup_directory)
    receipt = service.restore(
        restored,
        mode="empty",
        expected_chain_sha256=completed["chain_sha256"],
    )
    assert receipt["to_change_seq"] == completed["to_change_seq"]
    assert (
        service.restore(
            restored,
            mode="empty",
            expected_chain_sha256=completed["chain_sha256"],
        )
        == receipt
    )

    restored.start()
    try:
        tasks = restored.list_tasks(ref)
        assert [task.goal for task in tasks] == ["Restore this task"]
        notes = {item.field_key: item for item in restored.read_active_notes()}
        assert notes["temporary_memo"].content == "Restore this note"
        assert restored.current_change_seq() == completed["to_change_seq"]
    finally:
        restored.stop()


def test_notebook_restore_rejects_tampered_segment(tmp_path) -> None:
    source = _repository(tmp_path / "source")
    source.set_active_note(
        "temporary_memo",
        content="Hash-bound note",
        expected_revision=0,
        modified_by="beichen",
    )
    backup_directory = tmp_path / "cold-backup"
    completed = NotebookIncrementalBackupService(source, backup_directory).run()
    source.stop()
    segment = completed["segment_path"]
    with open(segment, "ab") as handle:
        handle.write(b"{}\n")
    restored = SQLiteNotebookV3Repository(tmp_path / "restored.sqlite3")
    with pytest.raises(RuntimeError, match="segment_hash_mismatch"):
        NotebookIncrementalRestoreService(backup_directory).restore(
            restored,
            mode="empty",
            expected_chain_sha256=completed["chain_sha256"],
        )


def test_notebook_restore_requires_the_external_chain_anchor(tmp_path) -> None:
    source = _repository(tmp_path / "source")
    source.set_active_note(
        "temporary_memo",
        content="Externally anchored note",
        expected_revision=0,
        modified_by="beichen",
    )
    backup_directory = tmp_path / "cold-backup"
    NotebookIncrementalBackupService(source, backup_directory).run()
    source.stop()

    restored = SQLiteNotebookV3Repository(tmp_path / "restored.sqlite3")
    with pytest.raises(RuntimeError, match="chain_hash_mismatch"):
        NotebookIncrementalRestoreService(backup_directory).restore(
            restored,
            mode="empty",
            expected_chain_sha256="f" * 64,
        )
