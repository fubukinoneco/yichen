"""Frozen producer evidence is an index, not submit/tool or recovery authority."""
from threading import Event, Thread
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2 import standard_port_contracts as p
from core.yichen_llm_workbench.v2.business_journal import BusinessJournal
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.sidecar_runtime import _SidecarComponentOriginAuthority
from core.yichen_llm_workbench.v2.task_runtime_history import CurrentTaskHistoryPort
from core.yichen_llm_workbench.v2.task_runtime_ports import CurrentTaskPortService
from core.yichen_llm_workbench.v2.task_runtime_projection import LocalTaskProjectionScope, dispatch_local_task_projection
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeTaskUpdate
from .test_task_runtime_admission import NOW, request, setup


def native_scope():
    return {"person_id": "owner-person", "component_id": "yichen.inspiration_generator",
        "instance_id": "original-instance", "native_principal_id": "native:device-principal",
        "workspace_id": "original-workspace", "producer_binding": {
            "schema_version": 1, "provider_id": "yichen.inspiration_generator",
            "type_id": "yichen.inspiration_generator.generate", "type_version": 1,
            "owner_adapter": "workbench.component.v2", "principal_id": "native:device-principal",
            "workspace_id": "original-workspace", "source_id": "original-workspace",
            "component_id": "yichen.inspiration_generator", "component_version": "0.1.0",
            "instance_id": "original-instance", "catalog": {"generation": 7, "catalog_hash": "a" * 64}}}


def caller_and_scope():
    caller = _SidecarComponentOriginAuthority("fixed-private-session").grant(native_scope())
    caller = caller.model_copy(update={"allowed_task_port_refs": ("port:test",)})
    scope = LocalTaskProjectionScope(principal_id="native:device-principal",
        workspace_id="original-workspace", source_id="original-workspace", owner=caller.origin.owner)
    return caller, scope


def test_native_producer_binding_is_frozen_and_does_not_change_original_origin_or_request_sha(tmp_path, monkeypatch):
    authority = _SidecarComponentOriginAuthority("fixed-private-session")
    bound = authority.grant(native_scope())
    legacy = authority.grant({key: native_scope()[key] for key in ["person_id", "component_id", "instance_id"]})
    assert bound.origin == legacy.origin and legacy.producer_binding is None
    for field in ["principal_id", "workspace_id", "source_id", "component_id", "instance_id"]:
        forged = native_scope()
        forged["producer_binding"][field] = "forged"
        with pytest.raises(ValueError):
            authority.grant(forged)
    with BusinessJournal(tmp_path / "journal") as journal:
        caller, _ = caller_and_scope()
        fixture = setup(journal, monkeypatch, caller=caller)
        fixture.port.dispatch(request(), caller=caller)
        session = fixture.coordinator.sessions()[0]
        event = journal.read(session.execution_id, limit=1, scan_limit=1).events[0]
        assert event.payload["producer_binding"] == caller.producer_binding.model_dump(mode="json")
        assert session.submission_sha256 == canonical_sha256(p.StandardTaskSubmitRequest.model_validate(request(), strict=False))
        assert "producer_binding" not in event.payload["request"]


def test_retained_source_projection_has_only_original_refs_revision_and_finite_cancel(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "journal") as journal:
        caller, scope = caller_and_scope()
        fixture = setup(journal, monkeypatch, caller=caller)
        response = fixture.port.dispatch(request(), caller=caller)
        fixture.port.dispatch(request("old-untyped"), caller=caller.model_copy(update={"producer_binding": None}))
        page = dispatch_local_task_projection(fixture.port, operation="local.standard_task.list", scope=scope,
            payload={"schema_version": 1, "limit": 10})
        assert len(page["tasks"]) == 1 and page["tasks"][0]["task_ref"] == response.execution_ref
        task = page["tasks"][0]
        assert task["progress"] is None and task["state"] == "queued"
        assert task["owner_locator"] is None and task["owner_detail"] is None
        reference = {"schema_version": 1, "provider_id": task["provider_id"], "type_id": task["type_id"], "task_ref": task["task_ref"]}
        control = {"reference": reference, "expected_revision": "stale", "caller_idempotency_key": "cancel-1", "action": "cancel"}
        with pytest.raises(p.StandardPortProtocolError) as stale:
            dispatch_local_task_projection(fixture.port, operation="local.standard_task.control", scope=scope, payload=control)
        assert stale.value.error.code == "standard_task.revision_conflict"
        for changed in [scope.model_copy(update={"principal_id": "foreign-principal"}),
                scope.model_copy(update={"workspace_id": "foreign", "source_id": "foreign"})]:
            with pytest.raises(p.StandardPortProtocolError):
                dispatch_local_task_projection(fixture.port, operation="local.standard_task.control", scope=changed, payload=control)
        with pytest.raises(p.StandardPortProtocolError):
            dispatch_local_task_projection(fixture.port, operation="llm.task.submit", scope=scope, payload=request())
        control["expected_revision"] = task["revision"]
        cancelled = dispatch_local_task_projection(fixture.port, operation="local.standard_task.control", scope=scope, payload=control)
        assert cancelled["state"] == "cancelling" and cancelled["revision"] != task["revision"]
        assert cancelled["available_actions"] == []
        assert dispatch_local_task_projection(fixture.port, operation="local.standard_task.control", scope=scope, payload=control) == cancelled
        assert len(fixture.coordinator._main_workers.submitted) == 2
        assert fixture.coordinator.sessions()[0].owner.snapshot().cancel_ref is not None


def test_history_restores_only_original_producer_index_and_terminal_report_without_owner(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "journal") as journal:
        caller, scope = caller_and_scope()
        fixture = setup(journal, monkeypatch, caller=caller)
        admitted = fixture.port.dispatch(request(), caller=caller)
        session = fixture.coordinator.sessions()[0]
        final = {"disposition": "completed", "summary": "Original terminal report",
            "finalized_at": NOW.isoformat(), "artifacts": [], "errors": [], "evidence": [],
            "acceptance_coverage_verified": True, "required_evidence_committed": True,
            "structured_self_review_committed": True, "open_responsibilities": 0}
        fixture.coordinator._append(session, "task_terminal", final)
        events = journal.read(session.execution_id, limit=10).events
        historical = CurrentTaskHistoryPort._from_events(events[0], events[1])
        assert historical.owner is None and historical.spec.caller.producer_binding == caller.producer_binding
        original_report = CurrentTaskPortService.report(historical)
        port = CurrentTaskPortService(coordinator=SimpleNamespace(sessions=lambda: ()),
            authenticate_origin=lambda origin: origin, history_port=SimpleNamespace(sessions=lambda: (historical,)))
        page = dispatch_local_task_projection(port, operation="local.standard_task.list", scope=scope,
            payload={"schema_version": 1, "limit": 10})
        task = page["tasks"][0]
        assert task["task_ref"] == admitted.execution_ref and task["terminal"] and task["available_actions"] == []
        reference = {"schema_version": 1, "provider_id": task["provider_id"], "type_id": task["type_id"], "task_ref": task["task_ref"]}
        assert dispatch_local_task_projection(port, operation="local.standard_task.report", scope=scope,
            payload=reference) == original_report.model_dump(mode="json")
        assert original_report.final_record_sha256 == canonical_sha256(final)
        old_event = SimpleNamespace(payload={key: value for key, value in events[0].payload.items() if key != "producer_binding"},
            location=events[0].location)
        old = CurrentTaskHistoryPort._from_events(old_event, events[1])
        assert old.owner is None and old.spec.caller.producer_binding is None


@pytest.mark.parametrize("revision_race", [False, True])
def test_retained_cancel_preserves_physical_adapter_lock_order_and_rechecks_revision(tmp_path, monkeypatch, revision_race):
    with BusinessJournal(tmp_path / "journal") as journal:
        caller, scope = caller_and_scope()
        fixture = setup(journal, monkeypatch, caller=caller)
        fixture.port.dispatch(request(), caller=caller)
        session = fixture.coordinator.sessions()[0]
        task = dispatch_local_task_projection(fixture.port, operation="local.standard_task.list", scope=scope,
            payload={"schema_version": 1, "limit": 10})["tasks"][0]
        control = {"reference": {"schema_version": 1, "provider_id": task["provider_id"],
            "type_id": task["type_id"], "task_ref": task["task_ref"]},
            "expected_revision": task["revision"], "caller_idempotency_key": "physical-cancel", "action": "cancel"}
        acquired, physical_calls = Event(), []

        def physical_cancel(owner, token):
            physical_calls.append((owner, token))

            def observe_original_lock():
                with session.changed:
                    acquired.set()

            observer = Thread(target=observe_original_lock, daemon=True)
            observer.start()
            assert acquired.wait(2), "Physical adapter ran while the session mutation lock was held"
            observer.join(timeout=2)

        session.current_model_token = object()
        fixture.coordinator.provider = SimpleNamespace(cancel=physical_cancel)
        if revision_race:
            original_cancel = fixture.coordinator.cancel

            def advance_then_cancel(target, reason, **options):
                with target.changed:
                    target.owner.publish(expected=target.owner.snapshot().version,
                        command_id="late-original-revision", update=RuntimeTaskUpdate())
                return original_cancel(target, reason, **options)

            monkeypatch.setattr(fixture.coordinator, "cancel", advance_then_cancel)
            with pytest.raises(p.StandardPortProtocolError) as conflict:
                dispatch_local_task_projection(fixture.port, operation="local.standard_task.control", scope=scope, payload=control)
            assert conflict.value.error.code == "standard_task.revision_conflict"
            assert session.owner.snapshot().cancel_ref is None and session.lifecycle.value == "queued"
            assert physical_calls == [] and not acquired.is_set()
            assert len(journal.read(session.execution_id, limit=10).events) == 1
        else:
            cancelled = dispatch_local_task_projection(fixture.port, operation="local.standard_task.control", scope=scope, payload=control)
            assert acquired.is_set() and cancelled["state"] == "cancelling"
            assert len(physical_calls) == 1
        assert len(fixture.coordinator._main_workers.submitted) == 1


@pytest.mark.parametrize("operation", ["get", "control", "report"])
def test_retained_workbench_rejects_foreign_owner_locators_before_lookup_or_control(tmp_path, monkeypatch, operation):
    with BusinessJournal(tmp_path / "journal") as journal:
        caller, scope = caller_and_scope()
        fixture = setup(journal, monkeypatch, caller=caller)
        admitted = fixture.port.dispatch(request(), caller=caller)
        reference = {"schema_version": 1, "provider_id": caller.producer_binding.provider_id,
            "type_id": caller.producer_binding.type_id, "task_ref": admitted.execution_ref, "owner_locator": None}
        task = dispatch_local_task_projection(fixture.port, operation="local.standard_task.get", scope=scope, payload=reference)
        assert task["task_ref"] == admitted.execution_ref and task["owner_locator"] is None
        reference["owner_locator"] = "resource:7"
        payload = {"reference": reference, "expected_revision": task["revision"],
            "caller_idempotency_key": "foreign-locator", "action": "cancel"} if operation == "control" else reference

        def unexpected_lookup():
            pytest.fail("A foreign provider locator reached the original Workbench owner lookup")

        monkeypatch.setattr(fixture.port, "sessions", unexpected_lookup)
        with pytest.raises(ValidationError):
            dispatch_local_task_projection(fixture.port, operation="local.standard_task." + operation,
                scope=scope, payload=payload)
        session = fixture.coordinator.sessions()[0]
        assert session.owner.snapshot().cancel_ref is None
        assert len(journal.read(session.execution_id, limit=10).events) == 1
        assert len(fixture.coordinator._main_workers.submitted) == 1
