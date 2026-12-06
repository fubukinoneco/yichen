from __future__ import annotations

from datetime import datetime, timedelta, timezone
from types import SimpleNamespace

from core.beichen_hub.agent_tasks.contracts import (
    AgentTask,
    AgentTaskStatus,
    feedback_event_id_for_task,
)
from core.beichen_hub.agent_tasks.maintenance import (
    AgentTaskMaintenance,
    AgentTaskMaintenanceConfig,
)
from core.beichen_hub.contracts import (
    ControlMode,
    ExecutionContext,
    LogicalWorkThreadRef,
    SessionContext,
    SessionScope,
    new_run_id,
)


NOW = datetime(2026, 8, 29, 1, 0, tzinfo=timezone.utc)


class _FakeAgentTaskService:
    def __init__(self, *, due=(), pending=(), post_ack=()) -> None:
        self.due = tuple(due)
        self.pending = tuple(pending)
        self.post_ack = tuple(sorted(post_ack, key=lambda task: task.task_id))
        self.claims: list[tuple[datetime, int]] = []
        self.acks: list[tuple[str, str, datetime]] = []
        self.post_ack_queries: list[tuple[int, str | None]] = []

    def claim_due_tasks(self, *, now, limit):
        self.claims.append((now, limit))
        return self.due

    def list_pending_feedback(self, *, limit, exclude_workbench=False):
        assert limit > 0
        return self.pending

    def acknowledge_feedback(self, task_id, *, feedback_event_id, accepted_at):
        self.acks.append((task_id, feedback_event_id, accepted_at))

    def post_ack_release_candidate_page(self, *, limit, after=None):
        self.post_ack_queries.append((limit, after))
        remaining = tuple(
            task
            for task in self.post_ack
            if after is None or task.task_id > after
        )
        candidates = remaining[:limit]
        return SimpleNamespace(
            candidates=candidates,
            next_cursor=(candidates[-1].task_id if len(remaining) > limit else None),
            inspected_thread_refs=(),
            inspected_threads=len(candidates),
        )


class _Recorder:
    def __init__(self) -> None:
        self.processes = []

    def record_process_event(self, payload) -> None:
        self.processes.append(payload)

    def record_error(self, **_values) -> None:
        return None


def _terminal_task(status: AgentTaskStatus) -> AgentTask:
    task_id = "batk_0123456789abcdef0123456789abcdef"
    kwargs = {
        "result_summary": "检查完成。"
        if status is AgentTaskStatus.SUCCEEDED
        else None,
        "failure_summary": None
        if status is AgentTaskStatus.SUCCEEDED
        else "等待期限已到。",
    }
    return AgentTask(
        task_id=task_id,
        task_name="核对记忆",
        task_summary="核对正式记忆结构。",
        owner_run_id=new_run_id(),
        feedback_correlation="callback-local-only",
        status=status,
        created_at=NOW - timedelta(hours=1),
        deadline_at=NOW - timedelta(minutes=1),
        deadline_updated_at=NOW - timedelta(hours=1),
        finished_at=NOW,
        feedback_event_id=feedback_event_id_for_task(task_id),
        **kwargs,
    )


def test_timeout_maintenance_submits_one_standard_local_feedback_and_acknowledges() -> None:
    timed_out = _terminal_task(AgentTaskStatus.TIMED_OUT)
    service = _FakeAgentTaskService(due=(timed_out,), pending=(timed_out,))
    maintenance = AgentTaskMaintenance(
        service,  # type: ignore[arg-type]
        config=AgentTaskMaintenanceConfig(poll_interval_seconds=60.0),
    )
    submitted = []

    result = maintenance.run_once(
        now=NOW,
        submit_event=lambda event, **_scope: submitted.append(event)
        or SimpleNamespace(accepted=True, duplicate=False),
    )

    assert result == {
        "status": "healthy",
        "checked_at": NOW.isoformat(),
        "timed_out": 1,
        "feedback_submitted": 1,
        "feedback_pending": 0,
        "feedback_failed": 0,
        "feedback_skipped": 0,
        "post_ack_release_checked": 0,
        "post_ack_release_released": 0,
        "post_ack_release_pending": 0,
        "post_ack_release_failed": 0,
    }
    assert service.claims == [(NOW, 128)]
    assert service.acks == [
        (timed_out.task_id, timed_out.feedback_event_id, NOW)
    ]
    assert len(submitted) == 1
    assert submitted[0].metadata["beichen_agent_task_feedback"] is True
    assert "Workbench" not in str(submitted[0].payload)


def test_failed_feedback_submission_stays_pending_for_the_owner_retry() -> None:
    failed = _terminal_task(AgentTaskStatus.FAILED)
    service = _FakeAgentTaskService(pending=(failed,))
    maintenance = AgentTaskMaintenance(
        service,  # type: ignore[arg-type]
        config=AgentTaskMaintenanceConfig(poll_interval_seconds=60.0),
    )

    result = maintenance.run_once(
        now=NOW,
        submit_event=lambda event, **_scope: SimpleNamespace(accepted=False, duplicate=False),
    )

    assert result["status"] == "degraded"
    assert result["feedback_submitted"] == 0
    assert result["feedback_pending"] == 1
    assert result["feedback_failed"] == 1
    assert service.acks == []


def test_duplicate_feedback_is_acknowledged_and_retries_owner_release() -> None:
    succeeded = _terminal_task(AgentTaskStatus.SUCCEEDED)
    service = _FakeAgentTaskService(pending=(succeeded,))
    release_retries: list[str] = []

    def retry_owner_release(run_id: str):
        assert service.acks == [
            (succeeded.task_id, succeeded.feedback_event_id, NOW)
        ]
        release_retries.append(run_id)
        return SimpleNamespace(status=SimpleNamespace(value="RELEASED"))

    maintenance = AgentTaskMaintenance(
        service,  # type: ignore[arg-type]
        owner_release_retry=retry_owner_release,
    )

    delivered = maintenance.run_once(
        now=NOW,
        submit_event=lambda event, **_scope: SimpleNamespace(accepted=False, duplicate=True),
    )
    service.pending = ()
    service.post_ack = (succeeded,)
    result = maintenance.run_once(
        now=NOW,
        submit_event=lambda event, **_scope: SimpleNamespace(
            accepted=False,
            duplicate=True,
        ),
    )

    assert delivered["status"] == "healthy"
    assert delivered["feedback_submitted"] == 1
    assert result["status"] == "healthy"
    assert result["post_ack_release_released"] == 1
    assert release_retries == [succeeded.owner_run_id]


def test_feedback_reuses_owner_run_scheduling_context_when_available() -> None:
    succeeded = _terminal_task(AgentTaskStatus.SUCCEEDED)
    service = _FakeAgentTaskService(pending=(succeeded,))
    owner_session = SessionContext(
        session_id="owner-session",
        scope=SessionScope.CHANNEL,
        external_id="owner-channel",
    )
    owner_execution = ExecutionContext(control_mode=ControlMode.PROJECT)
    maintenance = AgentTaskMaintenance(
        service,  # type: ignore[arg-type]
        owner_context_provider=lambda run_id: (owner_session, owner_execution),
    )
    submitted = []

    maintenance.run_once(
        now=NOW,
        submit_event=lambda event, **_scope: submitted.append(event)
        or SimpleNamespace(accepted=True, duplicate=False),
    )

    assert len(submitted) == 1
    assert submitted[0].session == owner_session
    assert submitted[0].execution == owner_execution
    assert submitted[0].reply_target is None


def test_feedback_uses_task_session_only_when_owner_context_cannot_be_read() -> None:
    timed_out = _terminal_task(AgentTaskStatus.TIMED_OUT)
    service = _FakeAgentTaskService(pending=(timed_out,))

    def missing_owner_context(run_id):
        del run_id
        raise LookupError("owner run was purged")

    maintenance = AgentTaskMaintenance(
        service,  # type: ignore[arg-type]
        owner_context_provider=missing_owner_context,
    )
    submitted = []

    maintenance.run_once(
        now=NOW,
        submit_event=lambda event, **_scope: submitted.append(event)
        or SimpleNamespace(accepted=True, duplicate=False),
    )

    assert len(submitted) == 1
    assert submitted[0].session.scope is SessionScope.TASK
    assert submitted[0].session.session_id == f"agent-task:{timed_out.task_id}"
    assert submitted[0].reply_target is None


def test_start_performs_recovery_scan_before_waiting_for_the_interval() -> None:
    succeeded = _terminal_task(AgentTaskStatus.SUCCEEDED)
    service = _FakeAgentTaskService(pending=(succeeded,))
    maintenance = AgentTaskMaintenance(
        service,  # type: ignore[arg-type]
        config=AgentTaskMaintenanceConfig(poll_interval_seconds=60.0),
    )
    submitted = []

    maintenance.start(
        submit_event=lambda event, **_scope: submitted.append(event)
        or SimpleNamespace(accepted=True, duplicate=False),
        get_run=lambda run_id: None,  # type: ignore[arg-type]
    )
    try:
        assert len(submitted) == 1
        assert [item[:2] for item in service.acks] == [
            (succeeded.task_id, succeeded.feedback_event_id)
        ]
    finally:
        maintenance.stop()


def test_startup_feedback_failure_does_not_kill_release_recovery_loop() -> None:
    class FailingStartupService(_FakeAgentTaskService):
        def claim_due_tasks(self, *, now, limit):
            raise RuntimeError("temporary task scan failure")

    maintenance = AgentTaskMaintenance(
        FailingStartupService(),  # type: ignore[arg-type]
        config=AgentTaskMaintenanceConfig(poll_interval_seconds=60.0),
    )
    maintenance.start(
        submit_event=lambda _event, **_scope: SimpleNamespace(
            accepted=True,
            duplicate=False,
        ),
        get_run=lambda run_id: None,  # type: ignore[arg-type]
    )
    try:
        assert maintenance.health()["thread_alive"] is True
        assert maintenance.health()["last_result"]["status"] == "failed"
    finally:
        maintenance.stop()


def test_deferred_release_recovery_does_not_require_feedback_submitter() -> None:
    ref = LogicalWorkThreadRef(thread_id="lwt_" + "a" * 32, generation=1)

    class ReleasePageService(_FakeAgentTaskService):
        def post_ack_release_candidate_page(self, *, limit, after=None):
            return SimpleNamespace(
                candidates=(),
                next_cursor=None,
                inspected_thread_refs=(ref,),
                inspected_threads=1,
            )

    retried = []
    maintenance = AgentTaskMaintenance(
        ReleasePageService(),  # type: ignore[arg-type]
        deferred_release_retry=lambda value: retried.append(value)
        or SimpleNamespace(status=SimpleNamespace(value="RELEASED")),
    )

    result = maintenance.run_once(now=NOW)

    assert result["status"] == "awaiting_runtime"
    assert result["post_ack_release_released"] == 1
    assert retried == [ref]


def test_post_ack_release_recovery_pages_past_blocked_candidates() -> None:
    candidates = tuple(
        SimpleNamespace(task_id=f"batk_{index:032x}", owner_run_id=f"run-{index}")
        for index in range(3)
    )
    service = _FakeAgentTaskService(post_ack=candidates)
    retried: list[str] = []
    maintenance = AgentTaskMaintenance(
        service,  # type: ignore[arg-type]
        config=AgentTaskMaintenanceConfig(batch_size=2),
        owner_release_retry=lambda run_id: retried.append(run_id)
        or SimpleNamespace(status=SimpleNamespace(value="parked")),
    )
    def submit(_event, **_scope):
        return SimpleNamespace(accepted=True, duplicate=False)

    first = maintenance.run_once(now=NOW, submit_event=submit)
    second = maintenance.run_once(now=NOW, submit_event=submit)

    assert first["post_ack_release_checked"] == 2
    assert first["post_ack_release_pending"] == 2
    assert second["post_ack_release_checked"] == 1
    assert retried == ["run-0", "run-1", "run-2"]
    assert service.post_ack_queries == [(2, None), (2, candidates[1].task_id)]


def test_post_ack_release_failure_is_recorded_once_then_recovered() -> None:
    candidate = SimpleNamespace(task_id="batk_" + "7" * 32, owner_run_id="run-7")
    service = _FakeAgentTaskService(post_ack=(candidate,))
    recorder = _Recorder()
    recover = False

    def retry(_run_id: str):
        if not recover:
            raise RuntimeError("temporary cleanup failure")
        return SimpleNamespace(status=SimpleNamespace(value="RELEASED"))

    maintenance = AgentTaskMaintenance(
        service,  # type: ignore[arg-type]
        recorder=recorder,
        owner_release_retry=retry,
    )
    def submit(_event, **_scope):
        return SimpleNamespace(accepted=True, duplicate=False)

    first = maintenance.run_once(now=NOW, submit_event=submit)
    second = maintenance.run_once(now=NOW, submit_event=submit)
    recover = True
    third = maintenance.run_once(now=NOW, submit_event=submit)

    assert first["post_ack_release_failed"] == 1
    assert second["post_ack_release_failed"] == 1
    assert third["post_ack_release_released"] == 1
    events = [item["event"] for item in recorder.processes]
    assert events.count("agent_tasks.post_ack_release_failed") == 1
    assert events.count("agent_tasks.post_ack_release_recovered") == 1
