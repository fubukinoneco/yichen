"""Current public DTO, caller isolation and passive-history boundary tests."""
from datetime import datetime, timedelta, timezone
from types import SimpleNamespace
import threading

import pytest

from core.yichen_llm_workbench.v2 import standard_port_contracts as p
from core.yichen_llm_workbench.v2.business_journal import BusinessJournal, RetentionProtection
from core.yichen_llm_workbench.v2.contracts import TaskLifecycleState, TerminalDisposition, TaskPhase, canonical_sha256
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeTaskRegistry, RuntimeValueRef, RuntimeDataRef
from core.yichen_llm_workbench.v2.task_runtime_ports import CurrentTaskPortService, CurrentControlPortService
from core.yichen_llm_workbench.v2.task_runtime_history import CurrentTaskHistoryPort
from core.yichen_llm_workbench.v2.identity_contracts import DisplayLanguage
from tests.yichen_llm_workbench.v2.test_standard_port_runtime import _origin
from tests.yichen_llm_workbench.v2.test_standard_port_contracts import _submit_payload, _timing_management_caller


NOW = datetime(2026, 9, 24, tzinfo=timezone.utc)


def caller(owner="test"):
    return p.StandardTaskCallerGrant(origin=_origin(owner), allowed_task_port_refs=("port:test",))


def session(caller_value=None, *, execution_id="current-task"):
    caller_value = caller_value or caller()
    request = p.StandardTaskSubmitRequest.model_validate(_submit_payload(), strict=False)
    owner = RuntimeTaskRegistry().admit(execution_id=execution_id, command_id="admit", admission=RuntimeValueRef("admission", ()))
    return SimpleNamespace(spec=SimpleNamespace(execution_id=execution_id, root_execution_id=execution_id,
        parent_execution_id=None, caller=caller_value, request=request,
        display=p.StandardTaskDisplaySnapshot(display_locale=DisplayLanguage.EN, display_name="Orion", display_title="Task analyst"),
        envelope=SimpleNamespace(generation=1)), owner=owner, lifecycle=TaskLifecycleState.ACTIVE,
        phase=TaskPhase.EXECUTING, terminal_disposition=None, created_at=NOW, updated_at=NOW, finalized_at=None,
        summary="", artifacts=(), errors=(), evidence=(), report=None, acknowledgements={}, consultation=None,
        changed=threading.Condition(threading.RLock()))


class Coordinator:
    def __init__(self, *values):
        self.values, self.cancel_count = values, 0

    def sessions(self):
        return self.values

    def admit(self, caller, request):
        return self.values[0]

    def cancel(self, current, reason):
        self.cancel_count += 1
        current.owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef(reason))
        current.lifecycle = TaskLifecycleState.CANCELLING
        return True


def terminal(current):
    current.lifecycle, current.phase = TaskLifecycleState.TERMINAL, None
    current.finalized_at = current.updated_at = NOW
    current.terminal_disposition = TerminalDisposition.COMPLETED
    current.summary = "Finished."
    current.acceptance_coverage_verified = True
    current.required_evidence_committed = True
    current.structured_self_review_committed = True
    current.terminal_business_sha256 = canonical_sha256({"summary": current.summary})
    return current


def task_port(coordinator, **options):
    return CurrentTaskPortService(coordinator=coordinator, authenticate_origin=lambda origin: origin, **options)


def test_current_get_list_scope_and_cancel_idempotency():
    current = session()
    coordinator = Coordinator(current)
    port = task_port(coordinator)
    ref = port.execution_ref(current)
    payload = {"schema_version": "2.0", "operation": "llm.task.get", "execution_ref": ref}
    assert port.dispatch(payload, caller=caller()).task.execution_ref == ref
    assert port.dispatch(payload, caller=caller("foreign")).task is None
    cancel = {"schema_version": "2.0", "operation": "llm.task.cancel", "execution_ref": ref,
        "caller_idempotency_key": "cancel-once", "reason": "Requested by caller"}
    first = port.dispatch(cancel, caller=caller())
    assert port.dispatch(cancel, caller=caller()) == first
    assert coordinator.cancel_count == 1


def test_task_list_only_materializes_the_visible_page(monkeypatch):
    first, second = session(execution_id="one"), session(execution_id="two")
    port = task_port(Coordinator(first, second, session(caller("foreign"), execution_id="hidden")))
    expected = sorted((port.execution_ref(first), port.execution_ref(second)))
    projected, summary = [], port.summary

    def counted(current):
        projected.append(port.execution_ref(current))
        return summary(current)

    monkeypatch.setattr(port, "summary", counted)
    payload = {"schema_version": "2.0", "operation": "llm.task.list", "limit": 1}
    page = port.dispatch(payload, caller=caller())
    assert projected == expected[:1] and page.tasks[0].execution_ref == expected[0]
    assert page.next_cursor is not None
    second_page = port.dispatch({**payload, "cursor": page.next_cursor}, caller=caller())
    assert projected == expected and second_page.tasks[0].execution_ref == expected[1]
    assert second_page.next_cursor is None


def test_control_authentication_precedes_payload_parse():
    port = task_port(Coordinator())
    control = CurrentControlPortService(coordinator=port.coordinator, task_port=port, authenticate_caller=lambda caller: False)
    with pytest.raises(p.StandardPortAuthorizationError):
        control.dispatch({"unknown": "untrusted"}, caller=_timing_management_caller())


def test_submit_rejections_keep_original_typed_contract():
    from core.yichen_llm_workbench.v2.task_runtime_coordinator import IdempotencyConflictError
    from core.yichen_llm_workbench.v2.task_runtime_kernel import CurrentTaskNamePoolExhausted
    def reject(error):
        def admit(*args):
            raise error
        return SimpleNamespace(admit=admit)
    port = task_port(reject(CurrentTaskNamePoolExhausted()), clock=lambda: NOW)
    response = port.dispatch(_submit_payload(), caller=caller())
    assert not response.admitted and response.retryable and response.retry_after_unix_ms > int(NOW.timestamp() * 1000)
    assert response.disposition.value == "agent_name_pool_exhausted"
    port = task_port(reject(IdempotencyConflictError()))
    with pytest.raises(p.StandardPortProtocolError) as caught:
        port.dispatch(_submit_payload(), caller=caller())
    assert caught.value.error.code == "task_idempotency_conflict"


def test_current_observation_uses_no_fabricated_ledger():
    current = session()
    port = task_port(Coordinator(current))
    control = CurrentControlPortService(coordinator=port.coordinator, task_port=port)
    value = control._state(current)
    assert value.ledger is None
    assert value.generation == 1 and value.cancel_requested is False


def test_debug_capture_is_opt_in_and_returns_real_completed_timing():
    from core.yichen_llm_workbench.v2.timing_diagnostics import TaskTimingCaptureOwner, timing_span
    current = session()
    port = task_port(Coordinator(current))
    ticks = [0]
    capture = TaskTimingCaptureOwner(monotonic_ns=lambda: ticks[0], wall_clock_ms=lambda: int(NOW.timestamp() * 1000))
    control = CurrentControlPortService(coordinator=port.coordinator, task_port=port,
        authenticate_caller=lambda caller: True,
        timing_capture_arm=lambda window_ms, profile_mode, execution_id=None: capture.arm_task(execution_id, window_ms, profile_mode),
        timing_capture_reader=capture.snapshot)
    assert control._state(current).timing_capture is None
    response = control.dispatch({"schema_version": "2.0", "operation": "llm.control.diagnostics.capture",
        "action": "arm-task", "execution_ref": port.execution_ref(current), "window_ms": 1000,
        "profile_mode": "timing"}, caller=_timing_management_caller())
    assert response.state == "active"
    with capture.task_scope(current.spec.execution_id):
        with timing_span("current.model"):
            ticks[0] += 5_000_000
    capture.complete(current.spec.execution_id)
    projection = control._state(current).timing_capture
    assert projection is not None and projection.state == "complete"
    assert projection.spans[0].duration_ms == 5


def test_terminal_report_is_actual_digest_and_stable():
    current = terminal(session())
    port = task_port(Coordinator(current))
    report = port.report(current)
    assert port.report(current) is report
    assert report.final_record_sha256 == current.terminal_business_sha256
    assert report.result_summary == "Finished."


def test_failed_terminal_report_pull_preserves_false_acceptance_flags():
    current = terminal(session())
    current.terminal_disposition = TerminalDisposition.FAILED
    current.summary = "Task stopped: provider_failed"
    current.acceptance_coverage_verified = False
    current.required_evidence_committed = False
    current.structured_self_review_committed = False
    current.errors = (p.StandardTerminalErrorProjection(code="CurrentTaskError", sanitized_summary=current.summary, retryable=False),)
    port = task_port(Coordinator(current))
    response = port.dispatch({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull", "limit": 10}, caller=caller())
    report, = response.reports
    assert report.terminal_disposition is TerminalDisposition.FAILED
    assert report.acceptance_coverage_verified is False
    assert report.errors[0].code == "CurrentTaskError"


def write_history(journal, current):
    writer = journal.create_root(current.spec.root_execution_id)
    writer.append(kind="task_admitted", execution_id=current.spec.execution_id, event_id="admitted", timestamp=NOW,
        payload={"origin": current.spec.caller.origin.model_dump(mode="json"),
            "request": current.spec.request.model_dump(mode="json"), "display": current.spec.display.model_dump(mode="json")})
    final = {"disposition": "completed", "summary": "Historical result.", "artifacts": [], "errors": [], "evidence": [],
        "acceptance_coverage_verified": True, "required_evidence_committed": True, "structured_self_review_committed": True}
    writer.append(kind="task_terminal", execution_id=current.spec.execution_id, event_id="terminal", timestamp=NOW, payload=final)
    writer.close()


def test_passive_history_reads_original_ack_but_never_restarts_delivery(tmp_path):
    current = session()
    with BusinessJournal(tmp_path / "history") as journal:
        write_history(journal, current)
        history = CurrentTaskHistoryPort(journal=journal, clock=lambda: NOW)
        retained, = history.sessions()
        assert retained.owner is None
        assert retained.spec.request.goal == current.spec.request.goal
        assert not hasattr(retained.spec.request, "context")
        port = task_port(Coordinator(), history_port=history)
        report = port.report(retained)
        request = p.StandardTaskTerminalReportAckRequest(schema_version="2.0", operation="llm.task.terminal-report.ack",
            caller_idempotency_key="ack-once", report_ref=report.report_ref, disposition=p.TerminalReportAckDisposition.ACCEPTED, reason=None)
        pull = port.dispatch({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull"}, caller=caller())
        assert not pull.reports
        denied = port.dispatch(request.model_dump(mode="json"), caller=caller())
        assert not denied.acknowledged and denied.error.code == "terminal_report_not_found"
        assert len(tuple((tmp_path / "history").glob("*.jsonl"))) == 1

        # Older development builds could append an ACK to a separate v1 stream.
        # An exact already-committed ACK is still readable as an original fact.
        at = int(NOW.timestamp() * 1000)
        old_ack = journal.create_root("history-ack:original-test")
        old_ack.append(kind="terminal_report_ack", execution_id=old_ack.root_execution_id, event_id="ack-original",
            timestamp=NOW, payload={"target_root_execution_id": retained.spec.root_execution_id, "report_ref": report.report_ref,
                "acknowledged_at_unix_ms": at, "disposition": request.disposition.value, "request_sha256": canonical_sha256(request)})
        old_ack.close()
        before = {path: path.read_bytes() for path in (tmp_path / "history").glob("*.jsonl")}
    with BusinessJournal(tmp_path / "history") as journal:
        history = CurrentTaskHistoryPort(journal=journal, clock=lambda: NOW)
        restored, = history.sessions()
        assert restored.owner is None and report.report_ref in restored.acknowledgements
        port = task_port(Coordinator(), history_port=history)
        original = port.dispatch(request.model_dump(mode="json"), caller=caller())
        assert original.acknowledged and original.acknowledged_at_unix_ms == at
        changed = port.dispatch({**request.model_dump(mode="json"), "caller_idempotency_key": "other-key"}, caller=caller())
        assert not changed.acknowledged and changed.error.code == "terminal_report_ack_conflict"
        assert {path: path.read_bytes() for path in (tmp_path / "history").glob("*.jsonl")} == before


def test_history_cannot_supply_nonterminal_executable_session():
    port = task_port(Coordinator(), history_port=SimpleNamespace(sessions=lambda: (session(),)))
    with pytest.raises(ValueError, match="non-executable"):
        port.sessions()


def test_catalog_page_has_actual_first_event(tmp_path):
    with BusinessJournal(tmp_path / "history") as journal:
        write_history(journal, session(execution_id="one"))
        write_history(journal, session(execution_id="two"))
        first = journal.catalog(limit=1)
        assert len(first.entries) == 1 and first.next_name is not None
        second = journal.catalog(after_name=first.next_name, limit=1)
        assert len(second.entries) == 1 and second.next_name is None
        assert first.entries[0].first_event.location.kind == "task_admitted"


def test_retention_deletes_expired_partial_without_inventing_root(tmp_path):
    import os
    directory = tmp_path / "history"
    with BusinessJournal(directory) as journal:
        partial = directory / ("a" * 64 + ".jsonl")
        partial.write_bytes(b'{"schema":1,')
        expired = (NOW - timedelta(days=8)).timestamp()
        os.utime(partial, (expired, expired))
        result = journal.cleanup(now=NOW, protection=RetentionProtection(frozenset(), frozenset(), frozenset()))
        assert result.deleted_root_ids == ()
        assert result.deleted_file_names == (partial.name,)
        assert not partial.exists()


def test_history_retention_preserves_unknown_not_normal_unacked(tmp_path):
    with BusinessJournal(tmp_path / "history") as journal:
        write_history(journal, session(execution_id="known"))
        writer = journal.create_root("uncertain")
        writer.append(kind="model_request", execution_id="uncertain-child", parent_execution_id="uncertain",
            attempt_id="physical-attempt", event_id="request", timestamp=NOW - timedelta(days=8), payload={"body": "actual request"})
        writer.append(kind="model_response", execution_id="uncertain-child", parent_execution_id="uncertain",
            attempt_id="physical-attempt", event_id="response", timestamp=NOW - timedelta(days=8),
            payload={"status_code": None, "body_complete": False, "error": "connection_reset"})
        writer.close()
        history = CurrentTaskHistoryPort(journal=journal, clock=lambda: NOW)
        protection = history.retention_protection()
        assert protection.unresolved_root_ids == frozenset({"uncertain"})
        assert protection.unacknowledged_root_ids == frozenset()
        assert "uncertain-child" in history.protected_execution_ids()
        assert all(item.owner is None for item in history.sessions())
