from types import SimpleNamespace

import pytest

from core.beichen_hub import LogicalWorkThreadHostControl, SameActorConfirmationPolicy
from core.beichen_hub.agent_tasks import AgentTaskStatus
from core.beichen_hub.agent_tasks.workbench_rejection import (
    record_workbench_submission_rejection,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.contracts import HubRunStatus, SubmissionResult
from core.beichen_hub.contracts.work_thread import LogicalWorkThreadStatus
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.state_store.config import RuntimeStateConfig
from core.beichen_hub.state_store.service import RuntimeStateService

from .runtime_factories import message_event


def _state(tmp_path) -> RuntimeStateService:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path))
    )
    state.start()
    return state


def _owner(state: RuntimeStateService, key: str) -> str:
    event = message_event(key)
    return state.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    ).run_id


def _waiting_workbench_task(state: RuntimeStateService, owner_run_id: str):
    logical_ref = state.logical_work_threads.bind_run(owner_run_id)
    task = state.agent_tasks.create_waiting_task(
        owner_run_id=owner_run_id,
        task_name="提交任务",
        task_summary="等待可信宿主提交结果",
        feedback_correlation="batk_" + "3" * 32,
        task_id="batk_" + "3" * 32,
        logical_work_thread_ref=logical_ref,
        wait_seconds=None,
        task_kind="workbench_task",
    )
    return task, logical_ref


def _payload(task, logical_ref, *, failure_summary: str = "提交被拒绝"):
    return {
        "local_task_id": task.task_id,
        "owner_run_id": task.owner_run_id,
        "logical_work_thread_ref": logical_ref.model_dump(mode="json"),
        "failure_summary": failure_summary,
    }


class _Responder:
    def __init__(self) -> None:
        self.result: dict[str, object] | None = None
        self.failure: tuple[str, bool] | None = None

    def complete(self, payload: dict[str, object]) -> None:
        self.result = payload

    def fail(self, code: str, *, retryable: bool = False) -> None:
        self.failure = (code, retryable)


class _Bridge:
    def __init__(self) -> None:
        self.active: str | None = None
        self.calls: list[tuple[str, str]] = []

    def begin(self, request_id: str) -> None:
        assert self.active is None
        self.active = request_id
        self.calls.append(("begin", request_id))

    def bind_run(self, run_id: str, request_id: str) -> None:
        assert self.active == request_id
        self.calls.append(("bind", run_id))

    def release(self, request_id: str) -> None:
        assert self.active == request_id
        self.active = None
        self.calls.append(("release", request_id))

    def end(self, request_id: str) -> None:
        if self.active == request_id:
            self.active = None
        self.calls.append(("end", request_id))


class _Runtime:
    def __init__(self, owner_run_id: str, *, fail_first: bool = False) -> None:
        self.owner_run_id = owner_run_id
        self.fail_first = fail_first
        self.events: list[object] = []

    def submit_event_with_acceptance(
        self,
        event: object,
        on_accepted=None,
        *,
        continuation_source_run_id: str | None = None,
    ) -> SubmissionResult:
        assert continuation_source_run_id == self.owner_run_id
        self.events.append(event)
        if self.fail_first and len(self.events) == 1:
            raise RuntimeError("temporary runtime failure")
        result = SubmissionResult(
            event_id=getattr(event, "event_id"),
            run_id="run_" + "8" * 32,
            accepted=True,
            current_status=HubRunStatus.QUEUED,
        )
        if on_accepted is not None:
            on_accepted(result)
        return result


def _rejection_sidecar(
    state: RuntimeStateService,
    runtime: object,
    bridge: _Bridge,
) -> SidecarApplicationRuntime:
    sidecar = object.__new__(SidecarApplicationRuntime)
    sidecar.yichen_bridge = bridge
    sidecar.application = SimpleNamespace(
        runtime=runtime,
        runtime_state=state,
        runtime_evidence=None,
        work_thread_host_control=LogicalWorkThreadHostControl(
            state.logical_work_threads
        ),
    )
    return sidecar


def _rejection_request(
    payload: dict[str, object],
    request_id: str,
) -> SidecarRequest:
    return SidecarRequest(
        request_id=request_id,
        operation="beichen.workbench.submission_rejected",
        trace={},
        payload=payload,
        max_output_bytes=4096,
    )


def test_explicit_rejection_creates_one_pending_local_feedback(tmp_path) -> None:
    state = _state(tmp_path)
    try:
        task, logical_ref = _waiting_workbench_task(
            state,
            _owner(state, "rejection"),
        )
        application = SimpleNamespace(runtime_state=state)
        payload = _payload(task, logical_ref)

        assert record_workbench_submission_rejection(application, payload) == {
            "accepted": True,
            "local_task_id": task.task_id,
        }
        stored = state.agent_tasks.get_task(task.task_id)
        assert stored is not None
        assert stored.status is AgentTaskStatus.FAILED
        assert stored.failure_summary == "提交被拒绝"
        assert stored.feedback_event_id is not None
        assert state.agent_tasks.list_pending_feedback() == (stored,)
        assert state.agent_tasks.list_pending_feedback(exclude_workbench=True) == ()

        assert record_workbench_submission_rejection(application, payload) == {
            "accepted": True,
            "local_task_id": task.task_id,
        }
        assert state.agent_tasks.list_pending_feedback() == (stored,)
    finally:
        state.stop()


def test_rejection_handler_retries_delivery_before_confirming_desktop_receipt(
    tmp_path,
) -> None:
    state = _state(tmp_path)
    try:
        task, logical_ref = _waiting_workbench_task(
            state,
            _owner(state, "rejection-handler"),
        )
        bridge = _Bridge()
        runtime = _Runtime(task.owner_run_id, fail_first=True)
        sidecar = _rejection_sidecar(state, runtime, bridge)
        payload = _payload(task, logical_ref)

        first = _Responder()
        sidecar._handle_workbench_submission_rejected(
            _rejection_request(payload, "rejection-1"),
            first,
        )
        assert first.result is None
        assert first.failure == (
            "beichen.workbench_submission_rejection_delivery_failed",
            True,
        )
        stored = state.agent_tasks.get_task(task.task_id)
        assert stored is not None
        assert stored.feedback_accepted_at is None
        assert state.agent_tasks.list_pending_feedback() == (stored,)
        assert bridge.calls == [
            ("begin", "rejection-1"),
            ("end", "rejection-1"),
        ]

        second = _Responder()
        sidecar._handle_workbench_submission_rejected(
            _rejection_request(payload, "rejection-2"),
            second,
        )
        assert second.failure is None
        assert second.result == {
            "accepted": True,
            "local_task_id": task.task_id,
            "post_ack_release": {
                "status": "pending",
                "thread_status": LogicalWorkThreadStatus.THREAD_CREATING.value,
                "release_requested": False,
                "error_code": None,
            },
        }
        delivered = state.agent_tasks.get_task(task.task_id)
        assert delivered is not None
        assert delivered.feedback_accepted_at is not None
        assert state.agent_tasks.list_pending_feedback() == ()
        assert runtime.events[0].event_id == runtime.events[1].event_id
        assert runtime.events[1].reply_target is None
        assert bridge.calls[-3:] == [
            ("begin", "rejection-2"),
            ("bind", "run_" + "8" * 32),
            ("release", "rejection-2"),
        ]
    finally:
        state.stop()


def test_rejection_handler_keeps_accepted_run_authority_when_acknowledgement_fails(
    tmp_path,
    monkeypatch,
) -> None:
    state = _state(tmp_path)
    try:
        task, logical_ref = _waiting_workbench_task(
            state,
            _owner(state, "rejection-ack-failure"),
        )
        bridge = _Bridge()
        runtime = _Runtime(task.owner_run_id)
        sidecar = _rejection_sidecar(state, runtime, bridge)

        def fail_acknowledgement(*_args, **_kwargs):
            raise RuntimeError("local acknowledgement unavailable")

        monkeypatch.setattr(
            state.agent_tasks,
            "acknowledge_feedback",
            fail_acknowledgement,
        )
        responder = _Responder()
        sidecar._handle_workbench_submission_rejected(
            _rejection_request(_payload(task, logical_ref), "rejection-ack-failure"),
            responder,
        )

        assert responder.result is None
        assert responder.failure == (
            "beichen.workbench_submission_rejection_delivery_failed",
            True,
        )
        stored = state.agent_tasks.get_task(task.task_id)
        assert stored is not None
        assert stored.feedback_accepted_at is None
        assert bridge.calls == [
            ("begin", "rejection-ack-failure"),
            ("bind", "run_" + "8" * 32),
            ("release", "rejection-ack-failure"),
        ]
        assert bridge.active is None
    finally:
        state.stop()


def test_rejection_handler_accepts_prior_synchronous_failure_without_delivery(
    tmp_path,
) -> None:
    state = _state(tmp_path)
    try:
        task, logical_ref = _waiting_workbench_task(state, _owner(state, "prior-handler"))
        state.agent_tasks.mark_submission_failed(
            task.task_id,
            failure_summary="foreground rejection",
        )
        bridge = _Bridge()
        sidecar = _rejection_sidecar(state, SimpleNamespace(), bridge)
        responder = _Responder()

        sidecar._handle_workbench_submission_rejected(
            _rejection_request(_payload(task, logical_ref), "prior-rejection"),
            responder,
        )

        assert responder.failure is None
        assert responder.result == {"accepted": True, "local_task_id": task.task_id}
        assert bridge.calls == []
    finally:
        state.stop()


def test_prior_synchronous_rejection_is_an_idempotent_no_feedback_duplicate(tmp_path) -> None:
    state = _state(tmp_path)
    try:
        task, logical_ref = _waiting_workbench_task(state, _owner(state, "prior"))
        state.agent_tasks.mark_submission_failed(
            task.task_id,
            failure_summary="foreground rejection",
        )

        assert record_workbench_submission_rejection(
            SimpleNamespace(runtime_state=state),
            _payload(task, logical_ref),
        ) == {"accepted": True, "local_task_id": task.task_id}
        assert state.agent_tasks.list_pending_feedback() == ()
    finally:
        state.stop()


def test_rejection_rejects_another_terminal_state_or_owner(tmp_path) -> None:
    state = _state(tmp_path)
    try:
        task, logical_ref = _waiting_workbench_task(
            state,
            _owner(state, "conflict"),
        )
        application = SimpleNamespace(runtime_state=state)
        mismatched = _payload(task, logical_ref)
        mismatched["owner_run_id"] = "run_" + "9" * 32
        with pytest.raises(HubRuntimeError) as owner_error:
            record_workbench_submission_rejection(application, mismatched)
        assert owner_error.value.code == "beichen.agent_task_conflict"

        state.agent_tasks.settle_external_feedback(
            task.task_id,
            success=True,
            result_summary="already completed",
        )
        with pytest.raises(HubRuntimeError) as terminal_error:
            record_workbench_submission_rejection(
                application,
                _payload(task, logical_ref),
            )
        assert terminal_error.value.code == "beichen.agent_task_conflict"
    finally:
        state.stop()
