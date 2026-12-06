from __future__ import annotations

import sqlite3
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone

import pytest

from core.beichen_hub import SameActorConfirmationPolicy
from core.beichen_hub.agent_tasks import (
    DEFAULT_AGENT_TASK_WAIT_SECONDS,
    AgentTaskService,
    AgentTaskStatus,
    feedback_event_id_for_task,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.contracts import utc_now
from core.beichen_hub.state_store.config import RuntimeStateConfig
from core.beichen_hub.state_store.service import RuntimeStateService
from core.beichen_hub.state_store.schema import RUNTIME_STATE_SCHEMA_VERSION

from .runtime_factories import message_event


class ChildWorkSpy:
    def __init__(self) -> None:
        self.registered: list[tuple[str, str]] = []
        self.settled: list[tuple[str, str]] = []

    def register_workbench_callback_in_transaction(
        self,
        connection,
        *,
        owner_run_id: str,
        callback_id: str,
    ) -> object:
        del connection
        self.registered.append((owner_run_id, callback_id))
        return object()

    def settle_workbench_callback_in_transaction(
        self,
        connection,
        *,
        owner_run_id: str,
        callback_id: str,
    ) -> tuple[str, ...]:
        del connection
        self.settled.append((owner_run_id, callback_id))
        return (owner_run_id,)


def _service(tmp_path) -> RuntimeStateService:
    return RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path))
    )


def _owner(state: RuntimeStateService, key: str = "agent-task-owner") -> str:
    event = message_event(key)
    registered = state.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    return registered.run_id


def test_agent_tasks_persist_with_default_deadline_and_restart(tmp_path) -> None:
    first = _service(tmp_path)
    first.start()
    now = datetime(2026, 8, 29, tzinfo=timezone.utc)
    owner_run_id = _owner(first)
    task = first.agent_tasks.create_waiting_task(
        owner_run_id=owner_run_id,
        task_name="等待任务",
        task_summary="等待外部结果",
        feedback_correlation="callback-1",
        related_to_hint="invoice 42",
        feedback_prompt="Summarize the result for the owner.",
        now=now,
    )
    assert task.status is AgentTaskStatus.WAITING
    assert task.deadline_at == now + timedelta(
        seconds=DEFAULT_AGENT_TASK_WAIT_SECONDS
    )
    first.stop()

    second = _service(tmp_path)
    second.start()
    try:
        restored = second.agent_tasks.get_task(task.task_id)
        assert restored is not None
        assert restored.deadline_at == task.deadline_at
        assert restored.feedback_correlation == "callback-1"
        assert restored.related_to_hint == "invoice 42"
        assert restored.feedback_prompt == "Summarize the result for the owner."
        assert second.agent_tasks.list_waiting_tasks() == (restored,)
    finally:
        second.stop()


def test_runtime_state_v24_migration_defaults_feedback_hints_for_old_rows(tmp_path) -> None:
    state = _service(tmp_path)
    state.start()
    owner_run_id = _owner(state, "agent-task-v24-owner")
    task = state.agent_tasks.create_waiting_task(
        owner_run_id=owner_run_id,
        task_name="旧任务",
        task_summary="v24 record",
        feedback_correlation="v24-callback",
    )
    state.stop()

    connection = sqlite3.connect(tmp_path / "runtime_state.sqlite3")
    try:
        connection.execute("ALTER TABLE response_outbox DROP COLUMN prepared_delivery")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN feedback_prompt")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN related_to_hint")
        connection.execute(
            "UPDATE schema_meta SET value = '24' WHERE key = 'schema_version'"
        )
        connection.commit()
    finally:
        connection.close()

    migrated = _service(tmp_path)
    migrated.start()
    try:
        restored = migrated.agent_tasks.get_task(task.task_id)
        assert restored is not None
        assert restored.related_to_hint == ""
        assert restored.feedback_prompt == ""
    finally:
        migrated.stop()


def test_runtime_state_v21_adds_workbench_delivery_fields(tmp_path) -> None:
    """Prove the V2 delivery migration against the exact prior task shape."""

    current = _service(tmp_path)
    current.start()
    current.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    connection = sqlite3.connect(database_path)
    try:
        connection.execute("ALTER TABLE response_outbox DROP COLUMN prepared_delivery")
        connection.execute("DROP INDEX idx_agent_tasks_post_ack_release")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN task_kind")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN terminal_disposition")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN business_target_ref")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN feedback_prompt")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN related_to_hint")
        connection.execute(
            "ALTER TABLE capability_definition_receipts "
            "DROP COLUMN invocation_target_json"
        )
        connection.execute(
            "ALTER TABLE capability_definition_receipts "
            "DROP COLUMN invocation_target_sha256"
        )
        connection.execute(
            "ALTER TABLE capability_invocation_grants "
            "DROP COLUMN invocation_projection_json"
        )
        connection.execute(
            "ALTER TABLE capability_invocation_grants "
            "DROP COLUMN invocation_projection_sha256"
        )
        connection.execute(
            "UPDATE schema_meta SET value = '21' WHERE key = 'schema_version'"
        )
        connection.commit()
    finally:
        connection.close()

    migrated = _service(tmp_path)
    migrated.start()
    try:
        assert migrated.agent_tasks.list_waiting_tasks() == ()
        columns = {
            row[1]
            for row in migrated._database.read_all("PRAGMA table_info(agent_tasks)")
        }
        assert {"business_target_ref", "terminal_disposition", "task_kind"} <= columns
    finally:
        migrated.stop()


def test_runtime_state_v24_adds_bounded_post_ack_release_index(tmp_path) -> None:
    current = _service(tmp_path)
    current.start()
    current.stop()

    database_path = tmp_path / "runtime_state.sqlite3"
    connection = sqlite3.connect(database_path)
    try:
        connection.execute("ALTER TABLE response_outbox DROP COLUMN prepared_delivery")
        connection.execute("DROP INDEX idx_agent_tasks_post_ack_release")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN feedback_prompt")
        connection.execute("ALTER TABLE agent_tasks DROP COLUMN related_to_hint")
        connection.execute(
            "UPDATE schema_meta SET value = '23' WHERE key = 'schema_version'"
        )
        connection.commit()
    finally:
        connection.close()

    migrated = _service(tmp_path)
    migrated.start()
    try:
        indexes = {
            row[1]
            for row in migrated._database.read_all("PRAGMA index_list(agent_tasks)")
        }
        post_ack_index_columns = tuple(
            row[2]
            for row in migrated._database.read_all(
                "PRAGMA index_info(idx_agent_tasks_post_ack_release)"
            )
        )
        version = migrated._database.read_one(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'"
        )
        assert "idx_agent_tasks_post_ack_release" in indexes
        assert post_ack_index_columns == (
            "logical_work_thread_id",
            "logical_work_thread_generation",
            "task_id",
        )
        assert version is not None
        assert version["value"] == str(RUNTIME_STATE_SCHEMA_VERSION)
    finally:
        migrated.stop()


def test_deadline_set_and_extend_use_distinct_bases(tmp_path) -> None:
    state = _service(tmp_path)
    state.start()
    try:
        created = datetime(2026, 8, 29, 1, tzinfo=timezone.utc)
        task = state.agent_tasks.create_waiting_task(
            owner_run_id=_owner(state, "agent-task-deadline"),
            task_name="deadline",
            task_summary="deadline",
            now=created,
            wait_seconds=100,
        )
        set_now = created + timedelta(seconds=10)
        replaced = state.agent_tasks.set_wait(
            task.task_id,
            seconds=20,
            now=set_now,
        )
        assert replaced.previous_deadline_at == created + timedelta(seconds=100)
        assert replaced.deadline_at == set_now + timedelta(seconds=20)
        extended = state.agent_tasks.extend_wait(
            task.task_id,
            seconds=30,
            now=set_now + timedelta(seconds=5),
        )
        assert extended.previous_deadline_at == replaced.deadline_at
        assert extended.deadline_at == replaced.deadline_at + timedelta(seconds=30)
        assert extended.task.deadline_updated_at == set_now + timedelta(seconds=5)

        # Each extension is based on the deadline committed by the preceding
        # transaction, including when callers race to add time.
        with ThreadPoolExecutor(max_workers=2) as executor:
            futures = [
                executor.submit(
                    state.agent_tasks.extend_wait,
                    task.task_id,
                    seconds=30,
                    now=set_now + timedelta(seconds=6),
                )
                for _ in range(2)
            ]
            concurrent_changes = [future.result() for future in futures]
        assert all(
            change.deadline_at == extended.deadline_at + timedelta(seconds=30)
            or change.deadline_at == extended.deadline_at + timedelta(seconds=60)
            for change in concurrent_changes
        )
        latest = state.agent_tasks.get_task(task.task_id)
        assert latest is not None
        assert latest.deadline_at == extended.deadline_at + timedelta(seconds=60)
    finally:
        state.stop()


def test_feedback_keeps_child_blocker_until_acknowledged(tmp_path) -> None:
    state = _service(tmp_path)
    state.start()
    child = ChildWorkSpy()
    tasks = AgentTaskService(state.agent_task_repository, child)
    try:
        owner_run_id = _owner(state, "agent-task-feedback")
        task = tasks.create_waiting_task(
            owner_run_id=owner_run_id,
            task_name="反馈",
            task_summary="等待反馈",
            feedback_correlation="callback-feedback",
            logical_work_thread_ref=state.logical_work_threads.bind_run(owner_run_id),
            now=utc_now(),
        )
        assert child.registered == [(owner_run_id, "callback-feedback")]
        settled = tasks.settle_external_feedback(
            task.task_id,
            success=True,
            result_summary="完成",
        )
        assert settled.status is AgentTaskStatus.SUCCEEDED
        assert child.settled == []
        assert len(tasks.list_pending_feedback()) == 1
        tasks.acknowledge_feedback(
            task.task_id,
            feedback_event_id=settled.feedback_event_id or "",
        )
        assert child.settled == [(owner_run_id, "callback-feedback")]
        assert tasks.list_pending_feedback() == ()
    finally:
        state.stop()


def test_post_ack_release_candidates_are_cursor_bounded_and_disappear_on_release(
    tmp_path,
) -> None:
    state = _service(tmp_path)
    state.start()
    try:
        refs = []
        empty_owner = _owner(state, "agent-task-post-ack-release-empty")
        state.logical_work_threads.bind_run(empty_owner)

        def add_candidate_group(group: int, task_count: int) -> None:
            owner_run_id = _owner(state, f"agent-task-post-ack-release-{group}")
            ref = state.logical_work_threads.bind_run(owner_run_id)
            refs.append(ref)
            for offset in range(task_count):
                index = group * 16 + offset
                task = state.agent_tasks.create_waiting_task(
                    owner_run_id=owner_run_id,
                    task_id=f"batk_{index:032x}",
                    task_name="清理候选",
                    task_summary="验证回报确认后的释放恢复候选。",
                    feedback_correlation=f"post-ack-release-{index}",
                    logical_work_thread_ref=ref,
                    task_kind="workbench_task",
                )
                terminal = state.agent_tasks.settle_workbench_terminal(
                    task.task_id,
                    terminal_disposition="completed",
                    result_summary="完成",
                )
                state.agent_tasks.acknowledge_feedback(
                    terminal.task_id,
                    feedback_event_id=terminal.feedback_event_id or "",
                )

        add_candidate_group(0, 3)
        add_candidate_group(1, 1)
        add_candidate_group(2, 1)

        last_write_at = state.health()["last_write_at"]
        first_page = state.agent_tasks.post_ack_release_candidate_page(limit=2)
        second_page = state.agent_tasks.post_ack_release_candidate_page(
            limit=2,
            after=first_page.next_cursor,
        )
        final_page = state.agent_tasks.post_ack_release_candidate_page(
            limit=2,
            after=second_page.next_cursor,
        )
        first = first_page.candidates
        second = second_page.candidates
        assert [task.task_id for task in first] == [
            "batk_00000000000000000000000000000000",
        ]
        assert [task.task_id for task in second] == [
            "batk_00000000000000000000000000000010",
            "batk_00000000000000000000000000000020"
        ]
        assert first_page.inspected_threads == 2
        assert second_page.inspected_threads == 2
        assert final_page.candidates == ()
        assert final_page.next_cursor is None
        assert state.health()["last_write_at"] == last_write_at

        with state._database.transaction() as connection:
            for ref in refs:
                connection.execute(
                    """
                    UPDATE logical_work_threads
                    SET state = ?
                    WHERE thread_id = ? AND thread_generation = ?
                    """,
                    ("RELEASED", ref.thread_id, ref.generation),
                )
        released_page = state.agent_tasks.post_ack_release_candidate_page(limit=2)
        assert released_page.candidates == ()
        assert released_page.next_cursor is None
    finally:
        state.stop()


def test_composed_service_and_module1_child_share_one_runtime_database(
    tmp_path,
) -> None:
    state = _service(tmp_path)
    state.start()
    try:
        owner_run_id = _owner(state, "agent-task-composed-child")
        thread_ref = state.logical_work_threads.bind_run(owner_run_id)
        task = state.agent_tasks.create_waiting_task(
            owner_run_id=owner_run_id,
            task_name="组合事务",
            task_summary="验证本地任务与模块一 child 使用同一状态库",
            feedback_correlation="callback-composed-child",
            logical_work_thread_ref=thread_ref,
        )
        assert [
            item.status.value
            for item in state.logical_work_thread_repository.list_child_work(
                thread_ref
            )
        ] == ["registered"]

        settled = state.agent_tasks.settle_external_feedback(
            task.task_id,
            success=True,
            result_summary="完成",
        )
        assert [
            item.status.value
            for item in state.logical_work_thread_repository.list_child_work(
                thread_ref
            )
        ] == ["registered"]

        state.agent_tasks.acknowledge_feedback(
            task.task_id,
            feedback_event_id=settled.feedback_event_id or "",
        )
        assert [
            item.status.value
            for item in state.logical_work_thread_repository.list_child_work(
                thread_ref
            )
        ] == ["terminal"]
    finally:
        state.stop()


def test_timeout_is_pending_feedback_and_cancel_or_submit_failure_settle_child(
    tmp_path,
) -> None:
    state = _service(tmp_path)
    state.start()
    child = ChildWorkSpy()
    tasks = AgentTaskService(state.agent_task_repository, child)
    try:
        created = datetime(2026, 8, 29, 2, tzinfo=timezone.utc)
        owner_run_id = _owner(state, "agent-task-timeout")
        task = tasks.create_waiting_task(
            owner_run_id=owner_run_id,
            task_name="超时",
            task_summary="超时",
            feedback_correlation="callback-timeout",
            logical_work_thread_ref=state.logical_work_threads.bind_run(owner_run_id),
            now=created,
            wait_seconds=10,
        )
        expired = tasks.claim_due_tasks(
            now=created + timedelta(seconds=10),
        )
        assert tuple(item.task_id for item in expired) == (task.task_id,)
        assert child.settled == []
        timed_out = tasks.get_task(task.task_id)
        assert timed_out is not None
        tasks.acknowledge_feedback(
            task.task_id,
            feedback_event_id=timed_out.feedback_event_id or "",
        )
        assert child.settled == [(owner_run_id, "callback-timeout")]

        sync_failed = tasks.create_waiting_task(
            owner_run_id=owner_run_id,
            task_name="同步失败",
            task_summary="同步失败",
            feedback_correlation="callback-sync-failed",
            logical_work_thread_ref=state.logical_work_threads.bind_run(owner_run_id),
            now=created,
        )
        tasks.mark_submission_failed(
            sync_failed.task_id,
            failure_summary="rejected",
        )
        assert child.settled[-1] == (owner_run_id, "callback-sync-failed")

        cancelled = tasks.create_waiting_task(
            owner_run_id=owner_run_id,
            task_name="主动取消",
            task_summary="主动取消",
            feedback_correlation="callback-cancelled",
            logical_work_thread_ref=state.logical_work_threads.bind_run(owner_run_id),
            now=created,
        )
        cancelled_result = tasks.cancel_task(
            cancelled.task_id,
            reason="不再等待",
        )
        assert cancelled_result.status is AgentTaskStatus.CANCELLED
        assert child.settled[-1] == (owner_run_id, "callback-cancelled")
    finally:
        state.stop()


def test_terminal_compare_and_swap_and_wait_seconds_validation(tmp_path) -> None:
    state = _service(tmp_path)
    state.start()
    try:
        task = state.agent_tasks.create_waiting_task(
            owner_run_id=_owner(state, "agent-task-cas"),
            task_name="cas",
            task_summary="cas",
            now=utc_now(),
            wait_seconds=60,
        )
        done = state.agent_tasks.settle_external_feedback(
            task.task_id,
            success=False,
            failure_summary="failed",
        )
        duplicate = state.agent_tasks.settle_external_feedback(
            task.task_id,
            success=True,
            result_summary="wrong duplicate",
        )
        assert duplicate == done
        with pytest.raises(Exception):
            state.agent_tasks.extend_wait(task.task_id, seconds=1)
        with pytest.raises(ValueError):
            state.agent_tasks.create_waiting_task(
                owner_run_id=_owner(state, "agent-task-invalid"),
                task_name="invalid",
                task_summary="invalid",
                wait_seconds=0,
            )
        with pytest.raises(ValueError):
            state.agent_tasks.create_waiting_task(
                owner_run_id=_owner(state, "agent-task-overflow"),
                task_name="overflow",
                task_summary="overflow",
                wait_seconds=10**30,
            )
        assert feedback_event_id_for_task(task.task_id) == done.feedback_event_id
    finally:
        state.stop()


def test_workbench_wait_has_no_24_hour_expiry_and_preserves_terminal_target(
    tmp_path,
) -> None:
    state = _service(tmp_path)
    state.start()
    try:
        created = datetime(2026, 9, 5, tzinfo=timezone.utc)
        task = state.agent_tasks.create_waiting_task(
            owner_run_id=_owner(state, "workbench-v2-wait"),
            task_id="batk_workbench_v2",
            task_name="长期委派",
            task_summary="由工作台自主完成。",
            business_target_ref="xsy-table:target-1",
            task_kind="workbench_task",
            wait_seconds=None,
            now=created,
        )

        assert state.agent_tasks.claim_due_tasks(
            now=created + timedelta(days=3650)
        ) == ()
        settled = state.agent_tasks.settle_workbench_terminal(
            task.task_id,
            terminal_disposition="blocked",
            failure_summary="需要人工材料。",
            business_target_ref="xsy-table:target-1",
            finished_at=created + timedelta(days=1),
        )
        assert settled.status is AgentTaskStatus.FAILED
        assert settled.terminal_disposition == "blocked"
        assert settled.business_target_ref == "xsy-table:target-1"
        assert settled.task_kind == "workbench_task"
        assert settled.feedback_event_id == feedback_event_id_for_task(task.task_id)
    finally:
        state.stop()
