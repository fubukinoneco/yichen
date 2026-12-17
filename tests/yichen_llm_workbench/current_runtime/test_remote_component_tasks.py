"""Finite member scope, original-owner recovery and restricted tool contracts.

Providers/workers are synthetic. No native browser, model, PostgreSQL or App is
started. These contracts do not certify the eventual remote wire/renderer gate.
"""
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2 import standard_port_contracts as p
from core.yichen_llm_workbench.v2.business_journal import BusinessJournal, RootJournalWriter
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.remote_component_task_scope import (
    REMOTE_COMPONENT_TASK_PORT_NAME, REMOTE_COMPONENT_TASK_PORT_REF, remote_component_task_grant,
)
from core.yichen_llm_workbench.v2.sidecar_runtime import (
    SIDECAR_COMPONENT_TASK_PORT_REF, SIDECAR_TASK_PORT_REF, _SidecarComponentOriginAuthority,
)
from core.yichen_llm_workbench.v2.task_runtime_history import CurrentTaskHistoryPort
from core.yichen_llm_workbench.v2.task_runtime_ports import CurrentTaskPortService
from tests.yichen_llm_workbench.current_runtime.test_task_runtime_admission import (
    NOW, request as original_request, setup,
)


def scope(*, member="a" * 32, instance="current-instance", component="yichen.entry_wordbook",
          published="published-workspace", source="host-workspace"):
    return {"scope_kind": "remote_component_member.v1", "person_id": "host-person",
        "native_principal_id": "host-principal", "workspace_id": source,
        "member_workspace_id": published, "member_id": member, "component_id": component,
        "instance_id": instance,
        "producer_binding": {"schema_version": 1, "provider_id": component,
            "type_id": component + ".answer", "type_version": 1, "owner_adapter": "workbench.component.v2",
            "principal_id": "host-principal", "workspace_id": source, "source_id": source,
            "component_id": component, "component_version": "0.2.0", "instance_id": instance,
            "catalog": {"generation": 1, "catalog_hash": "b" * 64}}}


def grant(**options):
    return remote_component_task_grant(scope(**options), authentication_context_ref="auth:private-session")


def submit(key="member-key"):
    return {**original_request(key), "task_port_ref": REMOTE_COMPONENT_TASK_PORT_REF}


def status(key="member-key"):
    return {"schema_version": "2.0", "operation": "llm.task.admission-status",
        "task_port_ref": REMOTE_COMPONENT_TASK_PORT_REF, "caller_idempotency_key": key}


def page(port, caller, cursor=None, limit=25):
    return port.dispatch({"schema_version": "2.0", "operation": "llm.task.list",
        "limit": limit, "cursor": cursor}, caller=caller)


def test_remote_task_grant_preserves_host_owner_and_stable_member_scope_only():
    current, later = grant(), grant(instance="new-device-instance")
    local = _SidecarComponentOriginAuthority("s" * 64).grant({"person_id": "host-person",
        "component_id": "yichen.entry_wordbook", "instance_id": "current-instance"})
    assert current.origin.owner == local.origin.owner
    assert current.origin.caller_ref != local.origin.caller_ref
    assert current.origin.caller_ref == later.origin.caller_ref
    assert current.allowed_task_port_refs == (REMOTE_COMPONENT_TASK_PORT_REF,)
    assert current.producer_binding.principal_id == "host-principal"
    assert current.remote_provenance.member_id == "a" * 32
    assert current.remote_provenance.originating_instance_id != later.remote_provenance.originating_instance_id
    for options in ({"member": "c" * 32}, {"component": "yichen.inspiration_generator"},
                    {"published": "other-published-source"}, {"source": "other-host-source"}):
        assert current.origin.caller_ref != grant(**options).origin.caller_ref
    assert current.origin.beichen_consultation_allowed is False


def test_remote_task_private_scope_rejects_override_and_false_native_producer():
    for override in ({"person": "member"}, {"allowed_task_port_refs": [SIDECAR_TASK_PORT_REF]},
                     {"device_id": "device"}, {"member_id": "0" * 32},
                     {"member_id": "member-display-name"}, {"scope_kind": "local"}):
        with pytest.raises(ValueError):
            remote_component_task_grant({**scope(), **override}, authentication_context_ref="auth:private-session")
    for field in ("principal_id", "workspace_id", "source_id", "component_id", "instance_id", "owner_adapter"):
        wrong = scope()
        wrong["producer_binding"][field] = "another-owner"
        with pytest.raises(ValueError):
            remote_component_task_grant(wrong, authentication_context_ref="auth:private-session")


def test_remote_task_same_key_after_new_instance_is_one_original_dispatch_and_provenance(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "journal") as journal:
        first, later = grant(), grant(instance="later-instance")
        fixture = setup(journal, monkeypatch, caller=first)
        admitted = fixture.port.dispatch(submit(), caller=first)
        repeated = fixture.port.dispatch(submit(), caller=later)
        assert repeated.execution_ref == admitted.execution_ref
        assert fixture.port.dispatch(status(), caller=later).execution_ref == admitted.execution_ref
        assert len(fixture.coordinator._main_workers.submitted) == 1
        session = fixture.coordinator.sessions()[0]
        assert session.submission_sha256 == canonical_sha256(p.StandardTaskSubmitRequest.model_validate(submit(), strict=False))
        head = journal.read(session.execution_id, limit=1, scan_limit=1).events[0]
        assert head.payload["remote_provenance"] == first.remote_provenance.model_dump(mode="json")
        assert head.payload["producer_binding"]["instance_id"] == "current-instance"
        for other in (grant(member="c" * 32), grant(component="yichen.inspiration_generator"),
                      grant(published="other-published-source")):
            assert fixture.port.dispatch({"schema_version": "2.0", "operation": "llm.task.get",
                "execution_ref": admitted.execution_ref}, caller=other).task is None
        with pytest.raises(p.StandardPortProtocolError) as conflict:
            fixture.port.dispatch({**submit(), "goal": "changed request"}, caller=later)
        assert conflict.value.error.code == "task_idempotency_conflict"
        fixture.port.authenticate_origin = lambda origin: None
        with pytest.raises(p.StandardPortAuthorizationError):
            fixture.port.dispatch(status(), caller=later)
        assert len(fixture.coordinator._main_workers.submitted) == 1


def test_remote_recovery_has_scan_budget_empty_page_cursor_and_no_history_fallback(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "journal") as journal:
        ours, other = grant(), grant(member="c" * 32)
        fixture = setup(journal, monkeypatch, caller=ours)
        fixture.port.history_port = SimpleNamespace(sessions=lambda: pytest.fail("discovery swept History"))
        for number in range(26):
            fixture.port.dispatch(submit("other-" + str(number)), caller=other)
        limits, real_catalog = [], journal.catalog

        def catalog(**kwargs):
            limits.append(kwargs["limit"])
            return real_catalog(**kwargs)

        monkeypatch.setattr(journal, "catalog", catalog)
        first = page(fixture.port, ours)
        assert first.tasks == first.admissions == () and first.next_cursor is not None
        assert first.source_incomplete is False
        second = page(fixture.port, ours, first.next_cursor)
        assert second.tasks == second.admissions == () and second.next_cursor is None
        assert limits == [25, 25]
        with pytest.raises(p.StandardPortProtocolError):
            page(fixture.port, other, first.next_cursor)
        assert len(fixture.coordinator._main_workers.submitted) == 26


def test_remote_recovery_ram_unknown_and_complete_head_are_not_duplicate_jobs(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "journal") as journal:
        caller = grant()
        fixture = setup(journal, monkeypatch, caller=caller)
        real_append = RootJournalWriter.append

        def fail(writer, **kwargs):
            if kwargs["payload"]["request"]["caller_idempotency_key"] == "full-head":
                real_append(writer, **kwargs)
            raise OSError("admission append uncertain")

        with monkeypatch.context() as fault:
            fault.setattr(RootJournalWriter, "append", fail)
            for key in ("no-head", "full-head"):
                with pytest.raises(p.StandardPortProtocolError):
                    fixture.port.dispatch(submit(key), caller=caller)
        discovered = page(fixture.port, grant(instance="new-instance"))
        assert sorted(item.caller_idempotency_key for item in discovered.admissions) == ["full-head", "no-head"]
        assert discovered.tasks == ()
        assert discovered.source_incomplete is True
        assert all(item.state == "unavailable" and item.dispatch_phase == "not_attempted" for item in discovered.admissions)
        assert len({item.execution_ref for item in discovered.admissions}) == 2
        assert fixture.coordinator._main_workers.submitted == []
    with BusinessJournal(tmp_path / "journal") as journal:
        fixture = setup(journal, monkeypatch, caller=grant(instance="reopened-instance"))
        discovered = page(fixture.port, fixture.caller)
        assert [item.caller_idempotency_key for item in discovered.admissions] == ["full-head"]
        assert discovered.source_incomplete is True
        assert discovered.admissions[0].state == "historical"
        assert discovered.admissions[0].worker_submitted is None
        assert fixture.port.dispatch(status("no-head"), caller=fixture.caller).state == "unknown"
        for key in ("no-head", "full-head"):
            with pytest.raises(p.StandardPortProtocolError):
                fixture.port.dispatch(submit(key), caller=fixture.caller)
        assert fixture.coordinator._main_workers.submitted == []


def test_remote_terminal_history_keeps_member_audit_without_execution_authority(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "journal") as journal:
        caller = grant()
        fixture = setup(journal, monkeypatch, caller=caller)
        admitted = fixture.port.dispatch(submit(), caller=caller)
        session = fixture.coordinator.sessions()[0]
        final = {"disposition": "completed", "summary": "Original member result", "finalized_at": NOW.isoformat(),
            "artifacts": [], "errors": [], "evidence": [], "acceptance_coverage_verified": True,
            "required_evidence_committed": True, "structured_self_review_committed": True,
            "open_responsibilities": 0}
        fixture.coordinator._append(session, "task_terminal", final)
    with BusinessJournal(tmp_path / "journal") as journal:
        fixture = setup(journal, monkeypatch, caller=grant(instance="new-instance"))
        history = CurrentTaskHistoryPort(journal=journal, clock=lambda: NOW)
        fixture.port.history_port = history
        recovered = page(fixture.port, fixture.caller)
        assert recovered.admissions[0].execution_ref == admitted.execution_ref
        assert recovered.admissions[0].state == "historical" and recovered.tasks == ()
        detail = fixture.port.dispatch({"schema_version": "2.0", "operation": "llm.task.get",
            "execution_ref": admitted.execution_ref}, caller=fixture.caller)
        assert detail.task.lifecycle_state.value == "terminal"
        stored = history.sessions()[0]
        assert stored.owner is None and stored.spec.caller.remote_provenance == caller.remote_provenance
        historical_report = CurrentTaskPortService.report(stored)
        assert historical_report.result_summary == "Original member result"
        pulled = fixture.port.dispatch({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull",
            "execution_ref": admitted.execution_ref, "limit": 1}, caller=fixture.caller)
        assert pulled.reports == ()
        acked = fixture.port.dispatch({"schema_version": "2.0", "operation": "llm.task.terminal-report.ack",
            "caller_idempotency_key": "member-ack", "report_ref": historical_report.report_ref,
            "disposition": "accepted"}, caller=fixture.caller)
        assert not acked.acknowledged and acked.acknowledged_at_unix_ms is None
        assert acked.error.code == "terminal_report_not_found"
        audit = journal.read(stored.spec.root_execution_id)
        assert audit.next_offset is None and not audit.diagnostics
        assert all(event.location.kind != "terminal_report_ack" for event in audit.events)
        assert fixture.coordinator.sessions() == ()
        assert fixture.coordinator._main_workers.submitted == []


def test_local_task_list_stays_original_typed_shape_without_remote_recovery_fields(tmp_path, monkeypatch):
    with BusinessJournal(tmp_path / "journal") as journal:
        fixture = setup(journal, monkeypatch)
        fixture.port.dispatch(original_request(), caller=fixture.caller)
        listed = page(fixture.port, fixture.caller)
        assert type(listed) is p.StandardTaskListResponse and len(listed.tasks) == 1
        assert "admissions" not in listed.model_dump()


def test_remote_member_provenance_is_only_in_trusted_host_projection(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2.task_runtime_projection import LocalTaskProjectionScope, dispatch_local_task_projection

    with BusinessJournal(tmp_path / "journal") as journal:
        caller = grant()
        fixture = setup(journal, monkeypatch, caller=caller)
        admitted = fixture.port.dispatch(submit(), caller=caller)
        host_scope = LocalTaskProjectionScope(principal_id=caller.producer_binding.principal_id,
            workspace_id=caller.producer_binding.workspace_id, source_id=caller.producer_binding.source_id,
            owner=caller.origin.owner)
        projected = dispatch_local_task_projection(fixture.port, operation="local.standard_task.list",
            scope=host_scope, payload={"schema_version": 1, "limit": 25})["tasks"][0]
        assert projected["presentation_provenance"] == caller.remote_provenance.model_dump(mode="json", exclude={"schema_version"})
        assert projected["presentation_provenance"]["member_id"] == "a" * 32
        assert fixture.coordinator.sessions()[0].spec.caller.origin.owner == caller.origin.owner
        public = fixture.port.dispatch({"schema_version": "2.0", "operation": "llm.task.get",
            "execution_ref": admitted.execution_ref}, caller=grant(instance="new-instance"))
        assert "presentation_provenance" not in public.task.model_dump() and "remote_provenance" not in public.task.model_dump()
        foreign = page(fixture.port, grant(member="c" * 32))
        assert foreign.tasks == foreign.admissions == () and foreign.source_incomplete is False


def test_remote_registered_port_freezes_original_envelope_and_rejects_global_handlers(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2 import kernel as kernel_module
    from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
    from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
    from core.yichen_llm_workbench.v2.task_runtime_kernel import CurrentTaskProductionKernel
    from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeTaskRegistry, RuntimeValueRef, RuntimeDataRef, RuntimeAttemptKind
    from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentTaskToolRuntime
    from core.yichen_llm_workbench.v2.tools.child_coordination import CHILD_COORDINATION_DESCRIPTOR_REF
    from core.yichen_llm_workbench.v2.tools.data_chart import DATA_CHART_DESCRIPTOR_REF
    from core.yichen_llm_workbench.v2.tools.registry import TaskToolEnvelopeRequest, ToolEnvelopeViolation
    from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF
    from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _runtime, _seed_provider_catalog
    from ..channel_fixture import seed_fixture_model_choices
    from tests.yichen_llm_workbench.v2.test_unified_tools import _owner, EXECUTION_ID, NOW as TOOL_NOW

    runtime, _, _, _, captured = _runtime(tmp_path, configured=False)
    _seed_provider_catalog(runtime, select=False)
    model_ref = provider_model_option_ref("yichen_local", "local_chat")
    seed_fixture_model_choices(runtime._roots, model_ref, child_refs=(model_ref,))
    runtime.start()
    options = {key: value for key, value in captured.items() if key != "ocr_managers"}
    options["roots"] = replace(options["roots"], resource_root=Path(__file__).resolve().parents[3])
    assert options["task_callers"][REMOTE_COMPONENT_TASK_PORT_NAME].allowed_task_port_refs == (REMOTE_COMPONENT_TASK_PORT_REF,)
    assert options["task_port_non_web_tool_refs"][REMOTE_COMPONENT_TASK_PORT_REF] == ()
    assert options["task_port_web_enabled"][REMOTE_COMPONENT_TASK_PORT_REF] is False
    host = prepare_workbench_v2_production_host(**options, checked_at_unix_ms=TOOL_NOW)
    try:
        config = host._assembly.composition
        route = config.route_registry._routes[REMOTE_COMPONENT_TASK_PORT_REF]
        assert route.capability.allowed_tool_refs == tuple(sorted((CHILD_COORDINATION_DESCRIPTOR_REF, DATA_CHART_DESCRIPTOR_REF)))
        assert WEB_OPEN_DESCRIPTOR_REF in config.route_registry._routes[SIDECAR_COMPONENT_TASK_PORT_REF].capability.allowed_tool_refs
        registry = config.tool_registry
        descriptors = registry.management_snapshot.descriptors
        child = next(item for item in descriptors if item.descriptor_ref == CHILD_COORDINATION_DESCRIPTOR_REF)
        authorized = tuple(item for item in descriptors if item.descriptor_ref in route.capability.allowed_tool_refs)
        denied = tuple(item for item in descriptors if item.descriptor_ref not in route.capability.allowed_tool_refs)
        assert denied and {WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF} <= {item.descriptor_ref for item in denied}
        envelope = registry.freeze_task_envelope(TaskToolEnvelopeRequest(created_by_controller=True,
            execution_id=EXECUTION_ID, generation=1, management_registry_sha256=registry.management_snapshot.registry_sha256,
            allowed_tool_refs=route.capability.allowed_tool_refs,
            allowed_capability_refs=tuple(sorted({ref for item in authorized for ref in item.required_capability_refs})),
            allowed_permission_refs=tuple(sorted({ref for item in authorized for ref in item.security.permission_refs})),
            policy_ref="policy:remote-contract", frozen_at_unix_ms=TOOL_NOW))
        disclosure = registry.disclose_step_tools(envelope=envelope, step_id="step-1",
            descriptor_refs=(child.descriptor_ref,), policy_receipt_ref="policy-receipt", disclosed_at_unix_ms=TOOL_NOW)
        # The issuer stand-in only isolates the original tool runtime's negative
        # dispatch gate; it is not a production kernel authentication certificate.
        kernel = object.__new__(CurrentTaskProductionKernel)
        owned = []
        monkeypatch.setattr(kernel_module, "_kernel_is_issued", lambda value: value is kernel)
        monkeypatch.setattr(CurrentTaskProductionKernel, "_owns_current_tool_runtime", lambda self, value: self is kernel and value in owned)
        monkeypatch.setattr(CurrentTaskProductionKernel, "_authorize_current_tool_scope", lambda self, *args: self is kernel)
        monkeypatch.setattr(CurrentTaskProductionKernel, "_current_task_tool_bundle", lambda self, execution_id: None)
        states = RuntimeTaskRegistry()
        owner = states.admit(execution_id=EXECUTION_ID, command_id="admit", admission=RuntimeValueRef("input", ()))
        calls = []
        tools = CurrentTaskToolRuntime(kernel=kernel, registry=states,
            backends={item.descriptor_ref: SimpleNamespace(execute=lambda *args, **kwargs: calls.append(True)) for item in denied},
            projector=SimpleNamespace(project=lambda **kwargs: pytest.fail("denied tool projection")),
            monotonic_ns=lambda: 0, clock=lambda: TOOL_NOW)
        owned.append(tools)
        tools.bind_task(owner=owner, envelope=envelope, agent_owner=_owner())
        token = owner.claim_attempt(expected=owner.snapshot().version, command_id="claim", attempt_id="remote-denied-attempt",
            kind=RuntimeAttemptKind.TOOL, request_ref=RuntimeDataRef("request")).attempt
        for descriptor in denied:
            with pytest.raises(ToolEnvelopeViolation):
                registry.disclose_step_tools(envelope=envelope, step_id="step-1", descriptor_refs=(descriptor.descriptor_ref,),
                    policy_receipt_ref="policy-receipt", disclosed_at_unix_ms=TOOL_NOW)
            result = tools.execute(owner=owner, expected=owner.snapshot().version, token=token, disclosure=disclosure,
                step_id="step-1", call_ref="forged-global-call", descriptor_ref=descriptor.descriptor_ref,
                arguments={"message": "browser/screen/native"}, idempotency_key="same-denied-key", deadline_unix_ms=TOOL_NOW + 1000)
            assert result.error_code == "tool_scope_rejected" and not result.dispatched
        assert calls == []
    finally:
        host.stop()
        runtime.stop()
