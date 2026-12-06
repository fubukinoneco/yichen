from __future__ import annotations

import threading
from collections import deque
from types import SimpleNamespace

import pytest

from core.beichen_hub.command_router import CommandRoutingProcessor
from core.beichen_hub.contracts import (
    ActorKind,
    HubRunPhase,
    HubRunState,
    HubRunStatus,
    RunDirective,
    RunDirectiveKind,
    SubmissionResult,
    new_invocation_id,
)
from core.beichen_hub.processor import RunContext
from core.beichen_hub.recovery.cognition_cache import CognitionRecoveryCache
from core.beichen_hub.recovery.self_repair import SelfRepairDispatcher
from core.beichen_hub.recovery.self_repair_policy import trusted_self_repair_event
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
    CONNECTOR_INGRESS_HOST_INSTALL_OPERATION,
    SidecarApplicationRuntime,
    _SidecarYichenHostBridge,
    _self_repair_chat_route,
)
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError, SidecarRequest
from core.llm_core import (
    ChatOutput,
    TextOutputItem,
    ToolCall,
    ToolCallOutputItem,
    UsageInfo,
)
from core.llm_core.remote_call.base import ProviderResult

from .test_sidecar_application import (
    CaptureResponder,
    _TrustedActivityHostGateway,
    _pin_test_primary_chat,
    resource_fixture,
)
from .test_yichen_gateway_capabilities import XingshiBasicStoreBridge


class _NotebookDialogueScript:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._outputs: deque[ChatOutput] = deque()
        self.requests = []

    def replace(self, outputs: list[ChatOutput]) -> None:
        with self._lock:
            self._outputs = deque(outputs)
            self.requests = []

    def execute(self, request) -> ProviderResult:
        with self._lock:
            if not self._outputs:
                raise AssertionError("dialogue script is exhausted")
            output = self._outputs.popleft()
            self.requests.append(request)
        return ProviderResult(
            data=output.to_event_data(),
            usage=UsageInfo(input_tokens=1, output_tokens=1, total_tokens=2),
        )


def _scripted_tool_call(
    call_id: str,
    name: str,
    arguments: dict[str, object],
) -> ChatOutput:
    return ChatOutput(
        items=[
            ToolCallOutputItem(
                tool_call=ToolCall(
                    call_id=call_id,
                    name=name,
                    arguments=arguments,
                )
            )
        ],
        finish_reason="tool_calls",
    )


def _scripted_final(text: str) -> ChatOutput:
    return ChatOutput(items=[TextOutputItem(text=text)], finish_reason="stop")


class Hub:
    def __init__(self):
        self.records = {}
        self.events = []
        self.fail_before = False
        self.fail_after = False

    def submit(self, event):
        if self.fail_before:
            self.fail_before = False
            raise RuntimeError("admission unavailable")
        self.events.append(event)
        run_id = "run_" + f"{len(self.events):032x}"
        self.records[event.deduplication_key] = SimpleNamespace(
            state=SimpleNamespace(run_id=run_id, status=HubRunStatus.QUEUED),
            root_event=event,
            terminal_response_intent=None,
        )
        if self.fail_after:
            self.fail_after = False
            raise RuntimeError("uncertain response after durable admission")
        return SubmissionResult(
            event_id=event.event_id,
            run_id=run_id,
            accepted=True,
            scheduled=True,
            current_status=HubRunStatus.QUEUED,
        )

    def get(self, run_id):
        return next(
            record for record in self.records.values() if record.state.run_id == run_id
        )


def dispatcher(cache, hub, route=None):
    return SelfRepairDispatcher(
        cache=cache,
        submit_event=hub.submit,
        find_run=hub.records.get,
        get_run=hub.get,
        model_route=route
        or (lambda: {"channel_id": "current", "model_id": "dialogue"}),
    )


def active_cache(tmp_path):
    cache = CognitionRecoveryCache(tmp_path)
    cache.arm(trigger="formal_quarantined", incident_id="confirmed-owner-incident")
    return cache


def test_inactive_cache_never_schedules_or_selects_model(tmp_path):
    cache = CognitionRecoveryCache(tmp_path)
    hub = Hub()
    producer = dispatcher(cache, hub, lambda: pytest.fail("no active recovery"))
    assert producer.dispatch() is False
    assert producer.dispatch(resume=True) is False
    assert hub.events == []


def test_repair_task_requires_cache_replay_even_when_formal_probe_is_healthy(tmp_path):
    hub = Hub()
    producer = dispatcher(active_cache(tmp_path), hub)
    assert producer.dispatch() is True
    task = hub.events[0].payload.content[0].text
    assert "healthy is NOT completion" in task
    assert "effect_confirmed=true even when the formal probe is healthy" in task
    assert "replay the cached entries, verify readback, and confirm cache close" in task
    assert "healthy storage does not authorize forced replacement" in task
    assert "if no owner recovery is pending" in task


def test_one_system_task_per_activation_uses_current_dialogue_and_preserves_notebook(
    tmp_path,
):
    notebook = tmp_path / "notebook.sqlite3"
    notebook.write_bytes(b"existing notebook must remain untouched")
    cache = active_cache(tmp_path)
    hub = Hub()
    producer = dispatcher(cache, hub)
    assert producer.dispatch() is True
    assert producer.dispatch() is False
    assert producer.dispatch(resume=True) is False
    event = hub.events[0]
    assert trusted_self_repair_event(event, cache.status()["activation_id"])
    assert event.source.instance_id == "beichen.self_repair"
    assert "authorization" not in event.source.metadata
    assert event.execution.model_route.channel_id == "current"
    assert event.execution.model_route.model_id == "dialogue"
    assert event.reply_target is None
    assert "END THIS RUN" in event.payload.content[0].text
    assert "ordinary beichen.xingshi.notice path" in event.payload.content[0].text
    assert set(event.payload.data) == {
        "activation_id",
        "phase",
        "historical_repair_evidence",
    }
    assert notebook.read_bytes() == b"existing notebook must remain untouched"
    assert cache.status()["pending_entry_count"] == 0


@pytest.mark.parametrize("uncertain_admission", [False, True])
def test_restart_reuses_durable_admission_after_submission_failure(
    tmp_path, uncertain_admission
):
    cache = active_cache(tmp_path)
    hub = Hub()
    hub.fail_before = not uncertain_admission
    hub.fail_after = uncertain_admission
    assert dispatcher(cache, hub).dispatch() is False
    restarted = dispatcher(CognitionRecoveryCache(tmp_path), hub)
    assert restarted.dispatch(resume=True) is not uncertain_admission
    assert len(hub.events) == 1
    assert restarted.dispatch() is False


def test_failed_run_retried_on_resume_not_every_message(tmp_path):
    cache = active_cache(tmp_path)
    hub = Hub()
    producer = dispatcher(cache, hub)
    producer.dispatch()
    first = next(iter(hub.records.values()))
    first.state.status = HubRunStatus.FAILED
    producer.observe_terminal(first.state.run_id)
    assert producer.dispatch() is False
    assert (
        dispatcher(CognitionRecoveryCache(tmp_path), hub).dispatch(resume=True) is True
    )
    assert len(hub.events) == 2
    assert hub.events[0].deduplication_key != hub.events[1].deduplication_key
    assert len(cache.self_repair_records(cache.status()["activation_id"])) == 3


@pytest.mark.parametrize("state", ["completed", "failed"])
def test_completion_ack_preserves_receipt_and_never_reopens_restricted_repair(
    tmp_path, state
):
    cache = active_cache(tmp_path)
    hub = Hub()
    producer = dispatcher(cache, hub)
    producer.dispatch()
    first = next(iter(hub.records.values()))
    producer.observe_tool_result(
        first.state.run_id,
        "xingshi.formal.basic_store.recover",
        {
            "accepted": True,
            "task_id": "repair-task-settled",
            "effect_confirmed": True,
        },
    )
    first.state.status = HubRunStatus.COMPLETED
    settlement = {
        "task_queue_settled": True,
        "cancelled_job_count": 2,
        "cancelled_formal_run_count": 1,
        "cancelled_organizer_run_count": 1,
        "automatic_resume": False,
        "model_cancellation_confirmed_count": 0,
        "model_cancellation_gap_count": 1,
        "model_cancellation_gaps": [
            {
                "run_id": "formal-run-1",
                "job_id": "formal-job-1",
                "beichen_run_id": None,
                "diagnostic_code": (
                    "xingshi.formal.basic_store.model_cancellation_unconfirmed"
                ),
            }
        ],
    }
    completion = {
        "schema_version": 1,
        "evidence_kind": "xingshi_basic_store_async_recovery",
        "activation_id": cache.status()["activation_id"],
        "task_id": "repair-task-settled",
        "actor_id": "person-1",
        "workspace_id": "workspace-1",
        "state": state,
        "task_settlement": settlement,
        "result": None,
        "error_code": None if state == "completed" else "xingshi.formal.recovery_failed",
        "recorded_at_unix_ms": 2,
    }
    producer.acknowledge_completion(completion, "run_normal_notice_1")

    records = cache.self_repair_records(cache.status()["activation_id"])
    acknowledged = next(
        row for key, row in records.items() if key.startswith("completion:")
    )
    assert acknowledged == {**completion, "notification_run_id": "run_normal_notice_1"}
    assert producer.dispatch() is False
    assert producer.dispatch(resume=True) is False
    assert producer.dispatch(readiness=True) is False
    assert len(hub.events) == 1


def test_completion_ack_is_scoped_and_first_normal_admission_wins(tmp_path):
    cache = active_cache(tmp_path)
    producer = dispatcher(cache, Hub())
    activation = cache.status()["activation_id"]

    producer.acknowledge_completion({}, "run_notice_invalid")
    producer.acknowledge_completion(
        {"activation_id": "other-activation", "task_id": "repair-task"},
        "run_notice_wrong_activation",
    )
    assert not any(
        key.startswith("completion:")
        for key in cache.self_repair_records(activation)
    )

    completion = {
        "activation_id": activation,
        "task_id": "repair-task",
        "state": "completed",
    }
    producer.acknowledge_completion(completion, "run_notice_first")
    producer.acknowledge_completion(completion, "run_notice_conflict")
    acknowledged = next(
        row
        for key, row in cache.self_repair_records(activation).items()
        if key.startswith("completion:")
    )
    assert acknowledged["notification_run_id"] == "run_notice_first"


def test_warmup_probe_gets_one_followup_on_existing_host_ready_notification(tmp_path):
    cache = active_cache(tmp_path)
    hub = Hub()
    producer = dispatcher(cache, hub)
    producer.dispatch()
    first = next(iter(hub.records.values()))
    producer.observe_tool_result(
        first.state.run_id,
        "xingshi.formal.basic_store.probe",
        {
            "state": "needs_attention",
            "diagnostic_code": "resource.database_index.admission_busy",
        },
    )
    first.state.status = HubRunStatus.COMPLETED
    assert producer.dispatch() is False
    assert producer.dispatch(readiness=True) is True
    list(hub.records.values())[-1].state.status = HubRunStatus.COMPLETED
    assert producer.dispatch(readiness=True) is False


def test_early_completion_ack_wins_over_origin_and_effect_ordering(tmp_path):
    cache = active_cache(tmp_path)
    hub = Hub()
    producer = dispatcher(cache, hub)
    producer.dispatch()
    origin = next(iter(hub.records.values()))
    completion = {
        "activation_id": cache.status()["activation_id"],
        "task_id": "early-owner-task",
        "state": "completed",
    }
    producer.acknowledge_completion(completion, "run_normal_notice_early")
    producer.observe_tool_result(
        origin.state.run_id,
        "xingshi.formal.basic_store.recover",
        {
            "accepted": True,
            "task_id": "early-owner-task",
            "effect_confirmed": True,
        },
    )
    origin.state.status = HubRunStatus.COMPLETED
    restarted = dispatcher(CognitionRecoveryCache(tmp_path), hub)
    assert restarted.dispatch() is False
    assert restarted.dispatch(resume=True) is False
    assert restarted.dispatch(readiness=True) is False
    assert len(hub.events) == 1


def test_close_stops_dispatch_but_keeps_repair_evidence_and_new_activation_can_run(
    tmp_path,
):
    cache = active_cache(tmp_path)
    hub = Hub()
    producer = dispatcher(cache, hub)
    producer.dispatch()
    activation = cache.status()["activation_id"]
    page = cache.begin_drain(activation_id=activation, after_sequence=0, limit=10)
    cache.confirm_close(
        activation_id=activation,
        expected_watermark=page["expected_watermark"],
        confirmed_watermark=page["expected_watermark"],
        owner_probe_receipt_id="owner-probe-1",
        owner_readback_verified=True,
    )
    assert producer.dispatch() is False
    producer.acknowledge_completion(
        {"activation_id": activation, "task_id": "old-task", "state": "completed"},
        "run_normal_notice_closed",
    )
    completion = next(
        row
        for key, row in cache.self_repair_records(activation).items()
        if key.startswith("completion:")
    )
    assert completion["notification_run_id"] == "run_normal_notice_closed"
    cache.arm(trigger="manual_repair", incident_id="new-explicit-repair")
    assert producer.dispatch() is True
    assert len(hub.events) == 2


def test_default_binding_is_required_and_never_falls_back(monkeypatch):
    application = SimpleNamespace(
        model_role_settings=SimpleNamespace(runnable_binding=lambda role: None)
    )
    with pytest.raises(ValueError, match="beichen.model_route_unavailable"):
        _self_repair_chat_route(application)
    application.model_role_settings.runnable_binding = lambda role: {
        "channel_id": "configured",
        "model_id": "default",
    }
    monkeypatch.setattr(
        "core.beichen_hub.sidecar_application._select_chat_route",
        lambda *args, **kwargs: {"channel_id": "other", "model_id": "fallback"},
    )
    with pytest.raises(ValueError, match="beichen.model_route_unavailable"):
        _self_repair_chat_route(application)


def test_restored_system_run_rebinds_existing_host_ingress_without_user_actor(tmp_path):
    cache = active_cache(tmp_path)
    hub = Hub()
    dispatcher(cache, hub).dispatch()
    event = hub.events[0]
    run_id = next(iter(hub.records.values())).state.run_id
    calls = []

    class Gateway:
        def request(self, **values):
            calls.append(values)
            operation = values["operation"]
            if operation.endswith("authority_issue"):
                assert set(values["payload"]) == {
                    "event_id",
                    "source_adapter",
                    "source_instance_id",
                    "actor_external_id",
                    "session_id",
                }
                return {"authority_token": "repair-authority", "expires_in_seconds": 30}
            if operation.endswith("authority_bind"):
                return {"bound": True}
            if operation.endswith("gateway_dispatch"):
                return {"state": "quarantined"}
            raise AssertionError(operation)

    bridge = _SidecarYichenHostBridge(Gateway(), cache)
    bridge.bind_self_repair(lambda requested: event, lambda *args: None)
    bridge.install_connector_ingress("native-installed-parent")
    assert bridge.request(run_id, "xingshi.formal.basic_store.probe", {}) == {
        "state": "quarantined"
    }
    assert calls[0]["payload"]["actor_external_id"] == "beichen.self_repair"
    assert calls[1]["payload"]["run_id"] == run_id
    bridge.request(run_id, "xingshi.formal.basic_store.probe", {})
    assert len(calls) == 4


def test_dispatch_failure_does_not_escape_original_conversation(tmp_path):
    runtime = object.__new__(SidecarApplicationRuntime)
    runtime.self_repair_dispatcher = dispatcher(
        active_cache(tmp_path),
        Hub(),
        lambda: (_ for _ in ()).throw(ValueError("missing default")),
    )
    assert runtime._dispatch_self_repair() is False


def test_automatic_dispatch_satisfies_native_authority_issue_contract(tmp_path):
    cache = active_cache(tmp_path)
    hub = Hub()
    calls = []

    class NativeGateway:
        def request(self, **values):
            calls.append(values)
            payload = values["payload"]
            if values["operation"].endswith("authority_issue"):
                assert set(payload) == {
                    "event_id",
                    "source_adapter",
                    "source_instance_id",
                    "actor_external_id",
                    "session_id",
                }
                assert (
                    payload["source_adapter"],
                    payload["source_instance_id"],
                    payload["actor_external_id"],
                ) == (
                    "beichen_internal",
                    "beichen.self_repair",
                    "beichen.self_repair",
                )
                assert payload["session_id"].startswith("self-repair:")
                return {"authority_token": "native-authority", "expires_in_seconds": 30}
            if values["operation"].endswith("authority_bind"):
                return {"bound": True}
            raise AssertionError(values["operation"])

    bridge = _SidecarYichenHostBridge(NativeGateway(), cache)
    bridge.install_connector_ingress("startup-parent")

    def admit(event, on_accepted):
        result = hub.submit(event)
        on_accepted(result)
        return result

    producer = SelfRepairDispatcher(
        cache=cache,
        submit_event=lambda event: bridge.submit_connector_event(event, admit),
        find_run=hub.records.get,
        get_run=hub.get,
        model_route=lambda: {"channel_id": "configured", "model_id": "default"},
    )
    assert producer.dispatch() is True
    assert producer.dispatch() is False
    assert len(calls) == 2
    assert len(hub.events) == 1


@pytest.mark.parametrize("trusted_source", [True, False])
def test_real_command_processor_routes_only_trusted_repair_to_model_delegate(
    tmp_path, trusted_source
):
    hub = Hub()
    dispatcher(active_cache(tmp_path), hub).dispatch()
    event = hub.events[0]
    if not trusted_source:
        event = event.model_copy(
            update={"actor": event.actor.model_copy(update={"kind": ActorKind.USER})}
        )
    states = [HubRunState.create(event.event_id).transition(HubRunStatus.RUNNING)]
    calls = []

    def advance(phase, invocation_id):
        states.append(
            states[-1].advance_phase(phase, current_invocation_id=invocation_id)
        )
        return states[-1]

    class ModelDelegate:
        def process(self, context):
            calls.append(context.trigger_event.event_id)
            context.advance_phase(
                HubRunPhase.CALLING_MODEL, current_invocation_id=new_invocation_id()
            )
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    context = RunContext(
        run_state=states[0],
        root_event=event,
        trigger_event=event,
        generation=1,
        _advance_phase=advance,
        _publish=lambda *args: None,
        _is_cancelled=lambda: False,
    )
    processor = CommandRoutingProcessor(
        delegate=ModelDelegate(),
        prompt_manager=object(),
        prompt_inspection=object(),
    )
    assert processor.process(context).kind == RunDirectiveKind.COMPLETE
    assert bool(calls) is trusted_source
    assert (states[-1].current_invocation_id is not None) is trusted_source


def test_legacy_silent_completion_does_not_reopen_a_second_repair_mechanism(tmp_path):
    cache = active_cache(tmp_path)
    hub = Hub()
    producer = dispatcher(cache, hub)
    producer.dispatch()
    first = next(iter(hub.records.values()))
    first.state.status = HubRunStatus.COMPLETED
    first.state.current_invocation_id = None
    first.terminal_response_intent = None
    activation = cache.status()["activation_id"]
    cache.record_self_repair(
        activation,
        "completion:legacy",
        {
            "activation_id": activation,
            "task_id": "legacy-owner-task",
            "state": "failed",
        },
    )
    restarted = dispatcher(CognitionRecoveryCache(tmp_path), hub)
    assert restarted.dispatch() is False
    assert restarted.dispatch(resume=True) is False
    assert restarted.dispatch(readiness=True) is False
    assert len(hub.events) == 1


@pytest.mark.parametrize("execution_evidence", ["invocation", "response"])
def test_completed_repair_with_execution_evidence_is_not_replayed(
    tmp_path, execution_evidence
):
    cache = active_cache(tmp_path)
    hub = Hub()
    producer = dispatcher(cache, hub)
    producer.dispatch()
    first = next(iter(hub.records.values()))
    first.state.status = HubRunStatus.COMPLETED
    first.state.current_invocation_id = (
        new_invocation_id() if execution_evidence == "invocation" else None
    )
    first.terminal_response_intent = (
        object() if execution_evidence == "response" else None
    )
    assert producer.dispatch(resume=True) is False


@pytest.mark.parametrize(
    "code,recorded",
    [
        ("sidecar.host_gateway_context_unavailable", True),
        ("request failed with sensitive path I:/private", False),
    ],
)
def test_submission_error_records_only_safe_stable_code(tmp_path, code, recorded):
    cache = active_cache(tmp_path)
    hub = Hub()
    producer = dispatcher(cache, hub)
    producer._submit_event = lambda event: (_ for _ in ()).throw(
        SidecarHostGatewayError(code)
    )
    assert producer.dispatch() is False
    record = cache.self_repair_records(cache.status()["activation_id"])[
        "dispatch:initial:0"
    ]
    assert record["submission_error"] == "SidecarHostGatewayError"
    assert ("submission_error_code" in record) is recorded
    if recorded:
        assert record["submission_error_code"] == code


def test_startup_system_repair_runs_real_hub_llm_and_both_gateway_tools(
    tmp_path, monkeypatch
):
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"),
        str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    cache = active_cache(roots.data_root)
    activation = cache.status()["activation_id"]
    terminal = threading.Event()
    business = XingshiBasicStoreBridge()

    class NativeGateway(_TrustedActivityHostGateway):
        run_id = None
        run_ids = []
        released_run_ids = []

        def request(self, **values):
            operation, payload = values["operation"], values["payload"]
            if operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION:
                assert values["parent_request_id"] == "trusted-startup-parent"
                assert set(payload) == {
                    "event_id",
                    "source_adapter",
                    "source_instance_id",
                    "actor_external_id",
                    "session_id",
                }
                assert payload["source_adapter"] == "beichen_internal"
                assert (
                    payload["source_instance_id"]
                    == payload["actor_external_id"]
                    == "beichen.self_repair"
                )
                assert payload["session_id"] == f"self-repair:{activation}"
                return {
                    "authority_token": "trusted-repair-token",
                    "expires_in_seconds": 30,
                }
            if operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION:
                assert set(payload) == {"authority_token", "event_id", "run_id"}
                assert payload["authority_token"] == "trusted-repair-token"
                self.run_id = payload["run_id"]
                self.run_ids.append(self.run_id)
                return {"bound": True}
            if operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
                assert set(payload) == {
                    "authority_token",
                    "run_id",
                    "operation",
                    "payload",
                }
                assert payload["authority_token"] == "trusted-repair-token"
                assert payload["run_id"] in self.run_ids
                inner = payload["operation"]
                if inner in {
                    "xingshi.formal.basic_store.probe",
                    "xingshi.formal.basic_store.recover",
                }:
                    assert payload["payload"] == (
                        {} if inner.endswith(".probe") else {"effect_confirmed": True}
                    )
                    result = business.request(
                        payload["run_id"], inner, payload["payload"]
                    )
                    return result
                return super().request(
                    parent_request_id=values["parent_request_id"],
                    operation=inner,
                    payload=payload["payload"],
                )
            if operation == CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION:
                assert payload["authority_token"] == "trusted-repair-token"
                assert payload["run_id"] in self.run_ids
                self.released_run_ids.append(payload["run_id"])
                if len(self.released_run_ids) == 1:
                    terminal.set()
                return {"released": True}
            return super().request(**values)

    script = _NotebookDialogueScript()
    rounds = [
        _scripted_tool_call("repair-probe", "xingshi_basic_store_probe", {}),
        _scripted_tool_call(
            "repair-recover",
            "xingshi_basic_store_recover",
            {"effect_confirmed": True},
        ),
        _scripted_final(
            "Recovery task accepted; pending owner replay, not recovery success."
        ),
    ]
    script.replace(rounds)
    gateway = NativeGateway()
    sidecar = SidecarApplicationRuntime(roots)
    sidecar.start(host_gateway=gateway)
    try:
        application = sidecar.application
        assert application is not None
        adapter = application.llm_core_runtime.manager._adapters["local_test"]

        def execute_script(request, progress=None, resume_state=None):
            return script.execute(request)

        monkeypatch.setattr(
            adapter,
            "execute",
            execute_script,
        )
        responder = CaptureResponder()
        sidecar.handle(
            SidecarRequest(
                request_id="install-repair-ingress",
                operation=CONNECTOR_INGRESS_HOST_INSTALL_OPERATION,
                trace={},
                payload={"parent_request_id": "trusted-startup-parent"},
                max_output_bytes=4096,
            ),
            responder,
            threading.Event(),
        )
        assert responder.failure is None
        assert terminal.wait(10), cache.self_repair_records(activation)
        record = application.runtime.get_run_record(gateway.run_id)
        assert record.state.status == HubRunStatus.COMPLETED, record.state
        assert record.state.current_invocation_id is not None
        assert trusted_self_repair_event(record.root_event, activation)
        assert len(script.requests) == len(rounds)
        assert all(
            application.runtime.get_run_record(run_id).state.status
            == HubRunStatus.COMPLETED
            for run_id in gateway.run_ids
        )
        assert all(
            request.route.channel_id == "local_test"
            and request.route.model_id == "local_all"
            for request in script.requests
        )
        assert all(
            {tool.name for tool in request.tools}
            == {"xingshi_basic_store_probe", "xingshi_basic_store_recover"}
            for request in script.requests
        )
        assert [operation for _, operation, _ in business.calls] == [
            "xingshi.formal.basic_store.probe",
            "xingshi.formal.basic_store.recover",
        ]
        for run_id in gateway.run_ids:
            run_trace = application.xingshi_graph.trace_for_run(run_id, limit=500)
            assert (
                len(
                    [
                        item
                        for item in run_trace
                        if item.name == "tool.execution.succeeded"
                    ]
                )
                == 2
            )
            assert not any(
                item.name in {"tool.execution.failed", "run.processor_failed"}
                for item in run_trace
            )
        trace = application.xingshi_graph.trace_for_run(gateway.run_id, limit=500)
        results = [item for item in trace if item.name == "tool.execution.succeeded"]
        assert len(results) == 2, "\n".join(
            f"{item.name}: {item.payload}"
            for item in trace
            if item.name.startswith("tool.")
        )
        durable_results = [
            application.runtime_state.tool_executions.lookup_by_identity(
                gateway.run_id, item.tool_call_id
            )
            for item in results
        ]
        assert {result.capability_id for result in durable_results} == {
            "beichen.xingshi.basic_store_probe",
            "beichen.xingshi.basic_store_recover",
        }
        delivered = "\n".join(
            part.text or ""
            for message in script.requests[-1].input.messages
            for part in message.content
        )
        assert "xingshi-basic-store-recovery-gateway-1" in delivered
        assert cache.status()["active"] is True
        assert cache.status()["pending_entry_count"] == 0
        assert sidecar._dispatch_self_repair() is False
        assert len(script.requests) == len(rounds)
    finally:
        sidecar.stop()
