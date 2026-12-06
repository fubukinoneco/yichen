from __future__ import annotations

import sqlite3
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from threading import Event

import pytest

from core.beichen_hub import BeichenApplication, LLMCoreGateway, LLMGatewayStatus, LLMInvocationOutcome
from core.beichen_hub import llm_gateway as gateway_module
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.beichen_hub.errors import (
    HUB_LLM_CORE_RESTARTED,
    HUB_LLM_DUPLICATE_INVOCATION,
    HUB_XINGSHI_TRACE_WRITE_FAILED,
    HubRuntimeError,
)
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder
from core.llm_core.contracts import EventType, UsageInfo
from core.llm_core.llm_manager import RouteSnapshot
from core.llm_core.runtime import CoreExecution

from .test_llm_gateway import FakeCore, hub_config, request, wait_until


class _Core(FakeCore):
    def submit(self, value, *, execution=None):
        return super().submit(value)

    def terminal(self, index: int):
        task, req = self.requests[index]
        event = self.make_event(task, req, EventType.TASK_COMPLETED)
        event.usage = UsageInfo(input_tokens=15, output_tokens=2, total_tokens=17)
        self.events.put(event)
        return event


class _Recorder(XingshiRecorder):
    def __init__(self, repository):
        super().__init__(repository)
        self.event_write = Event()
        self.request_write = Event()

    def record_llm_event(self, event, **scope):
        self.event_write.set()
        return super().record_llm_event(event, **scope)

    def record_llm_request(self, value, **scope):
        self.request_write.set()
        return super().record_llm_request(value, **scope)


def _private(gateway, receive):
    return gateway.submit_private(request(), CoreExecution(RouteSnapshot(1, object(), {}), private=True), receive)


@pytest.fixture
def isolated(tmp_path):
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path)))
    evidence.start()
    core = _Core()
    recorder = _Recorder(evidence.trace_repository)
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core, recorder=recorder)
    gateway.start()
    try:
        yield gateway, core, recorder, evidence
    finally:
        gateway.stop()
        evidence.stop()


def test_sqlite_lock_and_write_failure_do_not_replace_real_terminal_or_private_receipt(isolated):
    gateway, core, recorder, evidence = isolated
    beichen = gateway.submit(request(), run_id=new_run_id())
    private_done = Event()
    _private(gateway, lambda _: private_done.set())
    with evidence.trace_database.transaction() as db:
        db.execute("CREATE TRIGGER fixture_trace_failure BEFORE INSERT ON trace_records "
                   "WHEN NEW.name = 'llm.task.completed' "
                   "BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END")
        terminal = core.terminal(0)
        assert recorder.event_write.wait(2)
        core.terminal(1)
        assert private_done.wait(2)
        result = beichen.wait(2)
        assert result.terminal_event == terminal and result.terminal_event.usage.total_tokens == 17
        assert not beichen.abandon(), "the observed terminal wins before the diagnostic writer exits"
    wait_until(lambda: gateway.health()["beichen_trace"]["write_failures"] == 1, timeout=2)
    assert gateway.status == LLMGatewayStatus.RUNNING and not core.stopped
    followup = gateway.submit(request(), run_id=new_run_id())
    core.terminal(2)
    assert followup.wait(2).outcome == LLMInvocationOutcome.COMPLETED


def test_request_trace_wait_allows_private_submission_and_never_admits_after_restart(isolated):
    gateway, core, recorder, evidence = isolated
    invocation_id = new_invocation_id()
    with ThreadPoolExecutor(max_workers=2) as workers:
        with evidence.trace_database.transaction():
            original = workers.submit(gateway.submit, request(), run_id=new_run_id(), invocation_id=invocation_id)
            assert recorder.request_write.wait(2)
            private_done = Event()
            private = workers.submit(_private, gateway, lambda _: private_done.set()).result(2)
            assert not original.done() and len(core.requests) == 1
            duplicate = workers.submit(gateway.submit, request(), run_id=new_run_id(), invocation_id=invocation_id)
            with pytest.raises(HubRuntimeError) as conflict:
                duplicate.result(2)
            assert conflict.value.code == HUB_LLM_DUPLICATE_INVOCATION
            core.terminal(0)
            assert private_done.wait(2)
            wait_until(lambda: private.done, timeout=2)
            gateway.full_restart()
        with pytest.raises(HubRuntimeError) as stale:
            original.result(2)
        assert stale.value.code == HUB_LLM_CORE_RESTARTED
    assert len(core.requests) == 1, "the never-admitted Beichen request was not sent or replayed"


def test_trace_overflow_reserves_terminal_and_old_handle_cannot_cancel_reused_id(isolated, monkeypatch):
    monkeypatch.setattr(gateway_module, "_TRACE_OBSERVATIONS", 1)
    gateway, core, recorder, evidence = isolated
    invocation_id = new_invocation_id()
    original = gateway.submit(request(), run_id=new_run_id(), invocation_id=invocation_id)
    with evidence.trace_database.transaction():
        core.emit_nonterminal(EventType.TASK_STARTED, index=0, sequence=1)
        assert recorder.event_write.wait(2)
        core.emit_nonterminal(EventType.TASK_STARTED, index=0, sequence=2)
        core.emit_nonterminal(EventType.TASK_STARTED, index=0, sequence=3)
        core.terminal(0)
        assert original.wait(2).terminal_event.usage.total_tokens == 17
        assert gateway.health()["beichen_trace"]["observations_unrecorded"] == 1
        assert gateway._trace_lane.outstanding() == 3, "active write, one observation and reserved terminal"
        gateway.full_restart()
        assert original.wait(0).outcome == LLMInvocationOutcome.COMPLETED
    replacement = gateway.submit(request(), run_id=new_run_id(), invocation_id=invocation_id)
    assert not original.abandon()
    assert not replacement.done and not core.cancelled
    core.terminal(1)
    assert replacement.wait(2).outcome == LLMInvocationOutcome.COMPLETED
    gateway.close_beichen_evidence()
    records = evidence.trace_for_run(original.run_id)
    assert [row.name for row in reversed(records)] == [
        "llm.request.submitting", "llm.task.started", "llm.task.started", "llm.task.completed",
    ]


@pytest.mark.parametrize("route", ["stop", "cognition_failure", "drain_timeout"])
def test_application_closes_trace_only_after_original_lane_settles(tmp_path, config_dir, monkeypatch, route):
    app = BeichenApplication(project_root=tmp_path, core_config_dir=config_dir)
    core = _Core()
    gateway = app.llm_gateway
    gateway._core = core
    app.prepare_shared_services()
    retain_write, allow_write = Event(), Event()
    original_trace = gateway._recorder.record_llm_event

    def hold_trace(*args, **kwargs):
        retain_write.set()
        assert allow_write.wait(5)
        return original_trace(*args, **kwargs)

    monkeypatch.setattr(gateway._recorder, "record_llm_event", hold_trace)
    invocation = None

    def stage_cognition(**_):
        nonlocal invocation
        invocation = gateway.submit(request(), run_id=new_run_id())
        core.terminal(0)
        if route == "cognition_failure":
            assert retain_write.wait(2), "fail only after the old owner accepted its trace write"
            raise OSError("fixture cognition start failure")

    monkeypatch.setattr(app.runtime, "start", stage_cognition)
    try:
        with ThreadPoolExecutor(max_workers=1) as worker:
            if route == "cognition_failure":
                finished = worker.submit(app.start_cognition)
            else:
                app.start_cognition()
                if route == "drain_timeout":
                    monkeypatch.setattr(gateway_module, "_TRACE_CLOSE_SECONDS", 0.05)
                finished = worker.submit(app.stop)
            try:
                assert retain_write.wait(2)
                wait_until(lambda: gateway._trace_sealed, timeout=2)
                assert app.runtime_evidence.trace_database.started
                assert invocation.wait(2).terminal_event.usage.total_tokens == 17
                if route == "drain_timeout":
                    with pytest.raises(HubRuntimeError) as denied:
                        finished.result(2)
                    assert denied.value.code == HUB_XINGSHI_TRACE_WRITE_FAILED
                    assert denied.value.details == {"trace_writes_unconfirmed": 1}
                    assert app.runtime_evidence.trace_database.started, "do not wait again inside DB close"
                    old_writer = gateway._trace_worker
                    gateway.start()
                    with pytest.raises(HubRuntimeError) as trace_unavailable:
                        gateway.submit(request(), run_id=new_run_id())
                    assert trace_unavailable.value.code == HUB_XINGSHI_TRACE_WRITE_FAILED
                    assert gateway._trace_worker is old_writer
                else:
                    assert not finished.done()
            finally:
                allow_write.set()
            if route == "cognition_failure":
                with pytest.raises(OSError, match="fixture cognition start failure"):
                    finished.result(2)
            elif route == "stop":
                assert finished.result(2) is None
        if route == "drain_timeout":
            wait_until(lambda: gateway._trace_lane.outstanding() == 0, timeout=2)
            app.runtime_evidence.stop()
        assert not app.runtime_evidence.trace_database.started
        with closing(sqlite3.connect(app.runtime_evidence.trace_database.path)) as database:
            assert database.execute("SELECT COUNT(*) FROM trace_records WHERE name = 'llm.task.completed'").fetchone() == (1,)
    finally:
        allow_write.set()
        if route == "drain_timeout":
            gateway.stop()
        app.stop()
