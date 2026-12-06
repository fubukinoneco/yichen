from __future__ import annotations

from dataclasses import replace
from datetime import timedelta
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator

from core.beichen_hub import (
    AgentConfig,
    AgentRunner,
    AgentSession,
    CapabilitiesConfig,
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    CapabilityExecutor,
    CapabilityRegistry,
    FoundationCapabilityProvider,
    JsonPersonaStateStore,
    LogicalWorkThreadRef,
    PromptManager,
    RuntimeStateConfig,
    RuntimeStateService,
)
from core.beichen_hub.agent.runner import _handoff_disclosure_scope_sha256
from core.beichen_hub.capabilities.yichen_gateway import (
    DESCRIBE_OPERATION,
    INVOKE_OPERATION,
    PREPARE_OPERATION,
    WORKBENCH_TASK_BIND_OPERATION,
    WORKBENCH_TASK_SUBMIT_TOOL_ID,
    YichenGatewayCapabilityProvider,
)
from core.beichen_hub.contracts import (
    AgentSafeBoundaryCheckpoint,
    CapabilityInvocationTarget,
    ControlMode,
    HubRunPhase,
    HubRunState,
    HubRunStatus,
    RunDirectiveKind,
    new_invocation_id,
    new_run_id,
    utc_now,
)
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.contracts.capability import build_typed_invocation_projection
from core.beichen_hub.information_control import (
    GovernanceProjection,
    IdentityProjection,
    LegacyInboundEventAdapter,
    ModelProjectionDescription,
    ModelRole,
    ProjectionEvidence,
    ProjectionStatus,
    build_final_inbound,
    build_model_visible_information,
)
from core.beichen_hub.processor import RunContext
from core.llm_core import ChatOutput, ToolCall, ToolCallOutputItem

from .runtime_factories import message_event
from .test_agent_runner import FakeGateway, RecordingRecorder, final_output
from .test_yichen_gateway_capabilities import FakeBridge


def _event(name, *, actor_id="user-1", workspace_id="workspace-1"):
    event = message_event(name, actor_id=actor_id)
    return event.model_copy(
        update={
            "source": event.source.model_copy(
                update={"metadata": {"workspace_id": workspace_id}}
            )
        }
    )


def _information(event):
    now = utc_now()
    final = build_final_inbound(
        LegacyInboundEventAdapter().adapt(event),
        received_at=now,
        experience_order=1,
        standardized_at=now,
        identity=IdentityProjection(
            status=ProjectionStatus.RESOLVED,
            revision="identity-1",
            evidence=(ProjectionEvidence(provider="test", evidence_id="identity-1"),),
            canonical_subject_id="person-1",
            permission_group_id="group-1",
        ),
        governance=GovernanceProjection(
            status=ProjectionStatus.RESOLVED,
            revision="governance-1",
            evidence=(ProjectionEvidence(provider="test", evidence_id="governance-1"),),
            governance_revision=1,
        ),
        source_revision="source-1",
    )
    return build_model_visible_information(
        projection_id="projection-1",
        source=final,
        role=ModelRole.USER,
        content=final.content,
        projection=ModelProjectionDescription(
            projection_version="test-1",
            purpose="handoff-test",
            selected_part_ids=tuple(part.part_id for part in final.content),
        ),
    )


def _context(event, *, run_id=None, thread=None, **callbacks):
    state = HubRunState.create(event.event_id, run_id=run_id).transition(
        HubRunStatus.RUNNING, phase=HubRunPhase.LOADING_CONTEXT
    )
    return RunContext(
        run_state=state,
        root_event=event,
        trigger_event=event,
        generation=1,
        model_visible_information=_information(event),
        logical_work_thread=thread,
        _advance_phase=lambda phase, invocation_id: state.advance_phase(
            phase, current_invocation_id=invocation_id
        ),
        _publish=lambda *args: None,
        _is_cancelled=lambda: False,
        **callbacks,
    )


@pytest.fixture
def disclosure_scope(tmp_path):
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    state.start()
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    event = _event("handoff-source")
    mode = persona.resolve_work_mode("handoff-test")
    definition = CapabilityDefinition(
        capability_id="example.read", llm_name="example_read", description="Read."
    )
    catalog = CapabilityCatalogSnapshot.create(
        generation=7,
        work_mode_id=mode.definition.mode_id,
        control_mode=ControlMode.PROJECT,
        capabilities=[definition],
    )
    thread = LogicalWorkThreadRef()
    source_run_id = new_run_id()
    receipt = state.capability_disclosures.issue_definition_receipt(
        definition=definition,
        catalog_generation=catalog.generation,
        catalog_hash=catalog.catalog_hash,
        work_mode=mode,
        control_mode=ControlMode.PROJECT,
        run_id=source_run_id,
        invocation_id=new_invocation_id(),
        logical_work_thread=thread,
        expires_at=utc_now() + timedelta(seconds=25),
    )
    scope = SimpleNamespace(
        state=state, repo=state.capability_disclosures,
        persona=persona, event=event, mode=mode, definition=definition,
        catalog=catalog, thread=thread, source_run_id=source_run_id, receipt=receipt,
    )
    try:
        yield scope
    finally:
        state.stop()


def _reissue(scope, *, target_run_id=None, catalog=None, thread=None, now=None):
    return scope.repo.reissue_handoff_definition_receipts(
        source_run_id=scope.source_run_id,
        run_id=target_run_id or new_run_id(),
        receipt_ids=(scope.receipt.receipt_id,),
        logical_work_thread=thread or scope.thread,
        catalog=catalog or scope.catalog,
        now=now,
    )


def test_handoff_reissues_d2_once_without_extending_promotion_window(disclosure_scope):
    scope = disclosure_scope
    target_run_id = new_run_id()
    first = _reissue(scope, target_run_id=target_run_id)[0]
    later = _reissue(
        scope, target_run_id=target_run_id,
        now=first.issued_at + timedelta(seconds=2),
    )[0]
    assert first == later
    assert first.receipt_id != scope.receipt.receipt_id
    assert first.origin_run_id == target_run_id
    assert first.expires_at == scope.receipt.expires_at
    assert first.issued_at < first.expires_at
    assert scope.repo.lookup_invocation_grant(
        invocation_id=first.origin_invocation_id, llm_name=first.llm_name
    ) is None
    assert _reissue(scope, now=scope.receipt.expires_at) == ()
    third_run_id = new_run_id()
    again = scope.repo.reissue_handoff_definition_receipts(
        source_run_id=target_run_id, run_id=third_run_id,
        receipt_ids=(first.receipt_id,), logical_work_thread=scope.thread,
        catalog=scope.catalog,
    )[0]
    assert again.expires_at == scope.receipt.expires_at
    assert scope.repo.list_eligible_definition_receipts(
        run_id=new_run_id(), logical_work_thread=scope.thread,
        work_mode_id=scope.catalog.work_mode_id, control_mode=scope.catalog.control_mode,
        catalog_generation=scope.catalog.generation, catalog_hash=scope.catalog.catalog_hash,
    ) == ()


@pytest.mark.parametrize("mismatch", ["generation", "catalog_hash", "definition", "mode", "control", "thread", "thread_generation"])
def test_handoff_requires_current_catalog_mode_and_exact_thread(disclosure_scope, mismatch):
    scope = disclosure_scope
    catalog = scope.catalog
    thread = scope.thread
    if mismatch == "thread":
        thread = LogicalWorkThreadRef()
    elif mismatch == "thread_generation":
        thread = thread.model_copy(update={"generation": thread.generation + 1})
    elif mismatch == "definition":
        catalog = catalog.model_copy(
            update={"capabilities": [scope.definition.model_copy(update={"description": "Changed."})]}
        )
    else:
        field, value = {
            "generation": ("generation", catalog.generation + 1),
            "catalog_hash": ("catalog_hash", "f" * 64),
            "mode": ("work_mode_id", catalog.work_mode_id + 1),
            "control": ("control_mode", ControlMode.WORKSPACE),
        }[mismatch]
        catalog = catalog.model_copy(update={field: value})
    assert _reissue(scope, catalog=catalog, thread=thread) == ()


@pytest.mark.parametrize("status", ["consumed", "revoked", "expired"])
def test_handoff_does_not_revive_terminated_source_or_target_d2(disclosure_scope, status):
    scope = disclosure_scope
    target_run_id = new_run_id()
    target = _reissue(scope, target_run_id=target_run_id)[0]
    with scope.state._database.transaction() as connection:
        connection.execute(
            "UPDATE capability_definition_receipts SET status = ? WHERE receipt_id = ?",
            (status, target.receipt_id),
        )
    assert _reissue(scope, target_run_id=target_run_id) == ()
    with scope.state._database.transaction() as connection:
        connection.execute(
            "UPDATE capability_definition_receipts SET status = ? WHERE receipt_id = ?",
            (status, scope.receipt.receipt_id),
        )
    assert _reissue(scope) == ()


@pytest.mark.parametrize("terminal", ["consumed", "revoked", "expired"])
def test_handoff_capture_excludes_exhausted_and_abnormally_revoked_d3(disclosure_scope, terminal):
    scope = disclosure_scope
    grant = scope.repo.issue_invocation_grant(
        receipt_id=scope.receipt.receipt_id,
        invocation_id=new_invocation_id(), provider_id="test-channel", model_id="test-model",
        model_generation=1, configuration_revision=3,
    )
    assert scope.repo.list_handoff_definition_receipt_ids(
        run_id=scope.source_run_id, logical_work_thread=scope.thread, catalog=scope.catalog,
    ) == (scope.receipt.receipt_id,)
    with scope.state._database.transaction() as connection:
        connection.execute(
            "UPDATE capability_invocation_grants SET status = ? WHERE grant_id = ?",
            (terminal, grant.grant_id),
        )
    assert scope.repo.list_handoff_definition_receipt_ids(
        run_id=scope.source_run_id, logical_work_thread=scope.thread, catalog=scope.catalog,
    ) == ()


def test_definition_receipt_absolute_expiry_is_only_an_upper_bound(disclosure_scope):
    scope = disclosure_scope
    parameters = dict(
        definition=scope.definition,
        catalog_generation=scope.catalog.generation, catalog_hash=scope.catalog.catalog_hash,
        work_mode=scope.mode, control_mode=ControlMode.PROJECT,
        run_id=scope.source_run_id, invocation_id=new_invocation_id(), logical_work_thread=scope.thread,
    )
    receipt = scope.repo.issue_definition_receipt(
        **parameters, expires_at=utc_now() + timedelta(hours=1)
    )
    assert receipt.expires_at - receipt.issued_at == timedelta(minutes=5)
    with pytest.raises(HubRuntimeError, match="expired"):
        scope.repo.issue_definition_receipt(**parameters, expires_at=utc_now() - timedelta(seconds=1))


def test_new_host_disclosure_does_not_revive_the_old_exhausted_typed_grant(disclosure_scope):
    scope = disclosure_scope
    definition = CapabilityDefinition(
        capability_id="beichen.yichen.invoke_tool",
        llm_name="yichen_invoke_tool", description="Invoke a typed host tool.",
    )
    catalog = CapabilityCatalogSnapshot.create(
        generation=scope.catalog.generation, work_mode_id=scope.catalog.work_mode_id,
        control_mode=scope.catalog.control_mode, capabilities=[definition],
    )
    targets = tuple(
        CapabilityInvocationTarget(
            tool_id=f"yichen.example.{suffix}", definition_hash="b" * 64,
            catalog_generation=1, catalog_hash="a" * 64,
            input_schema={"type": "object"},
        )
        for suffix in ("first", "second")
    )

    def issue(target):
        return scope.repo.issue_definition_receipt(
            definition=definition, catalog_generation=catalog.generation,
            catalog_hash=catalog.catalog_hash, work_mode=scope.mode,
            control_mode=scope.catalog.control_mode, run_id=scope.source_run_id,
            invocation_id=new_invocation_id(), logical_work_thread=scope.thread,
            invocation_target=target,
        )

    receipts = tuple(issue(target) for target in targets)
    grant = scope.repo.issue_invocation_grant(
        receipt_id=receipts[0].receipt_id, invocation_id=new_invocation_id(),
        provider_id="test-channel", model_id="test-model",
        model_generation=1, configuration_revision=3,
        invocation_projection=build_typed_invocation_projection(
            definition=definition, targets=targets
        ),
    )
    with scope.state._database.transaction() as connection:
        connection.execute(
            "UPDATE capability_invocation_grants SET status = 'consumed', used_count = max_uses WHERE grant_id = ?",
            (grant.grant_id,),
        )
    assert scope.repo.list_handoff_definition_receipt_ids(
        run_id=scope.source_run_id, logical_work_thread=scope.thread, catalog=catalog,
    ) == ()
    fresh = issue(targets[1])
    assert fresh.issued_at > grant.issued_at
    assert scope.repo.list_handoff_definition_receipt_ids(
        run_id=scope.source_run_id, logical_work_thread=scope.thread, catalog=catalog,
    ) == (fresh.receipt_id,)


@pytest.mark.parametrize(
    "mismatch",
    ["actor", "workspace", "path", "instance", "subject", "group", "identity_revision", "governance_revision", "unresolved_identity", "unresolved_governance", "missing_identity", "missing_workspace", "conflicting_workspace", "malformed_host_scope", "host_owner", "host_principal", "host_workspace", "host_session", "host_generation", "thread", "thread_generation", "missing_thread", "ordinary_session", "checkpoint"],
)
def test_runner_restores_only_a_trusted_matching_scope(mismatch):
    thread = LogicalWorkThreadRef()
    event = _event("scope-source")
    host_scope = {
        "owner_id": "owner-1", "principal_id": event.actor.external_id,
        "workspace_id": "workspace-1", "desktop_session_id": "desktop-1",
        "desktop_worker_generation": 1,
    }
    event = event.model_copy(
        update={"source": event.source.model_copy(update={"metadata": {**event.source.metadata, "beichen_trusted_host_scope": host_scope}})}
    )
    source = _context(event, thread=thread)
    target_event = event.model_copy(update={"event_id": _event("target-id").event_id})
    target = _context(target_event, thread=thread)
    seed = AgentSession(
        run_id=target.run_state.run_id, root_event_id=target_event.event_id,
        handoff_source_run_id=source.run_state.run_id,
        handoff_disclosure_scope_sha256=_handoff_disclosure_scope_sha256(source),
        handoff_disclosure_work_thread=thread,
        handoff_disclosure_receipt_ids=("capd2_" + "1" * 32,),
        safe_boundary_checkpoint=AgentSafeBoundaryCheckpoint(
            source_run_id=source.run_state.run_id, source_event_id=event.event_id,
        ),
    )
    assert AgentRunner._can_restore_handoff_disclosures(target, seed)
    if mismatch in {"actor", "workspace", "path", "instance", "missing_workspace", "conflicting_workspace", "malformed_host_scope"} or mismatch.startswith("host_"):
        changes = {}
        if mismatch == "actor":
            changes["actor"] = event.actor.model_copy(update={"external_id": "other-user"})
        elif mismatch == "path":
            changes["session"] = event.session.model_copy(update={"session_id": "other-session"})
        else:
            metadata = dict(event.source.metadata)
            source_changes = {"metadata": metadata}
            if mismatch == "workspace":
                metadata["workspace_id"] = "other-workspace"
            elif mismatch == "missing_workspace":
                metadata.pop("workspace_id")
            elif mismatch == "conflicting_workspace":
                metadata["source"] = {"metadata": {"workspace_id": "other-workspace"}}
            elif mismatch == "malformed_host_scope":
                metadata["beichen_trusted_host_scope"] = {"workspace_id": "workspace-1"}
            elif mismatch == "instance":
                source_changes["instance_id"] = "other-instance"
            else:
                field = {
                    "host_owner": "owner_id", "host_principal": "principal_id",
                    "host_workspace": "workspace_id", "host_session": "desktop_session_id",
                    "host_generation": "desktop_worker_generation",
                }[mismatch]
                metadata["beichen_trusted_host_scope"] = {**host_scope, field: 2 if field.endswith("generation") else "other"}
            changes["source"] = event.source.model_copy(update=source_changes)
        changed_event = target_event.model_copy(update=changes)
        target = _context(changed_event, run_id=target.run_state.run_id, thread=thread)
    elif mismatch in {"thread", "thread_generation", "missing_thread"}:
        changed_thread = (
            None if mismatch == "missing_thread" else
            thread.model_copy(update={"generation": thread.generation + 1}) if mismatch == "thread_generation" else
            LogicalWorkThreadRef()
        )
        target = replace(target, logical_work_thread=changed_thread)
    elif mismatch == "ordinary_session":
        seed = AgentSession(run_id=target.run_state.run_id, root_event_id=target_event.event_id)
    elif mismatch == "checkpoint":
        seed = seed.model_copy(update={"safe_boundary_checkpoint": None})
    elif mismatch == "missing_identity":
        target = replace(target, model_visible_information=None)
    else:
        information = target.model_visible_information
        if mismatch == "unresolved_governance":
            projection = information.governance.model_copy(update={"status": ProjectionStatus.UNRESOLVED})
            information = information.model_copy(update={"governance": projection})
        elif mismatch == "governance_revision":
            information = information.model_copy(update={"governance": information.governance.model_copy(update={"governance_revision": 2})})
        else:
            field, value = {
                "subject": ("canonical_subject_id", "other-person"),
                "group": ("permission_group_id", "other-group"),
                "identity_revision": ("revision", "identity-2"),
                "unresolved_identity": ("status", ProjectionStatus.UNRESOLVED),
            }[mismatch]
            information = information.model_copy(update={"identity": information.identity.model_copy(update={field: value})})
        target = replace(target, model_visible_information=information)
    assert not AgentRunner._can_restore_handoff_disclosures(target, seed)


class _WorkbenchBridge(FakeBridge):
    def __init__(self):
        super().__init__("ready")
        self.drift = None
        self.disclosures = 0

    def request(self, run_id, operation, payload):
        if operation == WORKBENCH_TASK_BIND_OPERATION:
            self.calls.append((run_id, operation, payload))
            return {
                "local_task_id": "agent-task-1",
                "caller_idempotency_key": "caller-task-1",
                "external_task_ref": "external-task-1",
            }
        response = super().request(run_id, operation, payload)
        if operation == DESCRIBE_OPERATION:
            self.disclosures += 1
            response["receipt"]["disclosure_id"] = f"disclosure-{self.disclosures}"
            if self.drift == "schema":
                response["definition"]["input_schema"] = {"type": "object", "properties": {"changed": {"type": "boolean"}}}
            elif self.drift == "definition":
                response["receipt"]["definition_hash"] = "d" * 64
        if self.drift == "catalog" and operation.endswith("search"):
            response["catalog"]["generation"] += 1
        if operation == INVOKE_OPERATION and len([item for item in self.calls if item[1] == INVOKE_OPERATION]) > 1:
            response["output"] = {
                "operation": "llm.task.submit.result", "local_task_id": "agent-task-1",
                "disposition": "submitted", "admitted": True, "retryable": False,
                "retry_after_unix_ms": None, "lifecycle_state": "queued",
                "display": "Accepted.", "error": None,
            }
        return response


@pytest.mark.parametrize("drift", [None, "schema", "definition", "catalog"])
def test_current_handoff_restart_freezes_new_typed_grant_and_executes_only_fresh_host_target(tmp_path, drift):
    bridge = _WorkbenchBridge()
    task_records = []
    tasks = SimpleNamespace(
        create_waiting_task=lambda **values: (task_records.append(values) or SimpleNamespace(task_id=values["task_id"])),
        mark_submission_failed=lambda *args, **kwargs: None,
    )
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    source_event = _event("joint-source")
    target_event = _event("joint-target")
    source_run_id, target_run_id = new_run_id(), new_run_id()
    thread = LogicalWorkThreadRef()
    boundary = {"reason": None}
    recorder = RecordingRecorder()

    class HandoffGateway(FakeGateway):
        def invoke(self, request, **kwargs):
            outcome = super().invoke(request, **kwargs)
            if kwargs["run_id"] == source_run_id and len(self.requests) == 2:
                boundary["reason"] = "later_same_path_input"
            return outcome

    gateway = HandoffGateway([
        ChatOutput(items=[ToolCallOutputItem(tool_call=ToolCall(call_id="current-1", name="yichen_current_capabilities", arguments={}))]),
        final_output("stale source candidate"),
        ChatOutput(items=[ToolCallOutputItem(tool_call=ToolCall(
            call_id="submit-1", name="yichen_invoke_tool",
            arguments={"call": {"tool_id": WORKBENCH_TASK_SUBMIT_TOOL_ID, "arguments": {"goal": "Inspect one bounded task."}}},
        ))]),
        final_output("accepted target task"),
    ])

    def start_components():
        state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
        state.start()
        registry = CapabilityRegistry(
            providers=(FoundationCapabilityProvider(persona), YichenGatewayCapabilityProvider(
                bridge, disclosure_repository_provider=lambda: state.capability_disclosures,
                agent_task_registry_provider=lambda: tasks,
            )),
            persona_store=persona, config=CapabilitiesConfig(),
        )
        registry.start()
        executor = CapabilityExecutor(registry=registry, recorder=recorder, repository=state.tool_executions)
        executor.start()
        manager = PromptManager(persona_store=persona, tool_navigation_provider=registry, disclosure_repository=state.capability_disclosures)
        runner = AgentRunner(
            prompt_manager=manager, gateway=gateway, capability_executor=executor,
            recorder=recorder, config=AgentConfig(max_active_seconds=30),
            session_repository=state.agent_sessions,
            primary_route_provider=lambda: {"channel_id": "test-channel", "model_id": "test-model", "configuration_revision": 3},
        )
        return state, registry, executor, manager, runner

    state, registry, executor, manager, runner = start_components()
    try:
        source = _context(
            source_event, run_id=source_run_id, thread=thread,
            _safe_boundary_reason=lambda: boundary["reason"],
            _next_later_input=lambda: (target_run_id, target_event.event_id),
            _inherit_later_input_work_thread=lambda run_id: thread if run_id == target_run_id else None,
        )
        directive = runner.process(source)
        assert directive.kind == RunDirectiveKind.COMPLETE, recorder.errors
        assert directive.safe_boundary_reason == "later_same_path_input"
        seed = state.agent_sessions.get(target_run_id)
        assert seed.handoff_disclosure_receipt_ids
        assert any(message.role == "tool" for message in seed.prior_history)
        assert "yichen_invoke_tool" in {tool.name for tool in gateway.requests[1].tools}
        source_catalog = manager.resolve_capability_context(
            root_event=source_event, trigger_event=source_event
        )[3]
        source_receipts = state.capability_disclosures.list_eligible_definition_receipts(
            run_id=source_run_id, logical_work_thread=thread,
            work_mode_id=source_catalog.work_mode_id,
            control_mode=ControlMode.PROJECT,
            catalog_generation=source_catalog.generation,
            catalog_hash=source_catalog.catalog_hash,
        )
        source_invoke = next(receipt for receipt in source_receipts if receipt.invocation_target is not None)
    finally:
        executor.stop()
        registry.stop()
        state.stop()
    bridge.drift = drift
    state, registry, executor, manager, runner = start_components()
    try:
        target = _context(target_event, run_id=target_run_id, thread=thread)
        assert AgentRunner._can_restore_handoff_disclosures(target, state.agent_sessions.get(target_run_id))
        native_before = len([item for item in bridge.calls if item[1] == INVOKE_OPERATION])
        prepare_before = len([item for item in bridge.calls if item[1] == PREPARE_OPERATION])
        directive = runner.process(target)
        assert directive.kind == RunDirectiveKind.COMPLETE, recorder.errors
        first_tools = {tool.name: tool for tool in gateway.requests[2].tools}
        assert "yichen_search_tools" in first_tools
        assert "yichen_invoke_tool" in first_tools
        validator = Draft202012Validator(first_tools["yichen_invoke_tool"].parameters)
        assert not list(validator.iter_errors({"call": {"tool_id": WORKBENCH_TASK_SUBMIT_TOOL_ID, "arguments": {"goal": "bounded"}}}))
        assert list(validator.iter_errors({"call": {"tool_id": "yichen.unapproved.tool", "arguments": {}}}))
        target_receipts = state.capability_disclosures.list_eligible_definition_receipts(
            run_id=target_run_id, logical_work_thread=thread,
            work_mode_id=source_invoke.work_mode_id, control_mode=ControlMode.PROJECT,
            catalog_generation=source_invoke.catalog_generation, catalog_hash=source_invoke.catalog_hash,
        )
        renewed = next(receipt for receipt in target_receipts if receipt.invocation_target == source_invoke.invocation_target)
        assert renewed.expires_at == source_invoke.expires_at
        assert renewed.receipt_id != source_invoke.receipt_id
        assert len([item for item in bridge.calls if item[1] == INVOKE_OPERATION]) == native_before + (drift is None)
        assert len([item for item in bridge.calls if item[1] == PREPARE_OPERATION]) == prepare_before + (drift is None)
        if drift is None:
            assert len(task_records) == 1
            assert task_records[0]["owner_run_id"] == target_run_id
            assert task_records[0]["logical_work_thread_ref"] == thread
            submitted = next(result for result, _ in recorder.results if result.llm_name == "yichen_invoke_tool")
            assert submitted.output["output"]["local_task_id"] == "agent-task-1"
            last_text = str(gateway.requests[3].input.messages)
            assert "agent-task-1" in last_text
            prepare_payload = next(payload for run_id, operation, payload in bridge.calls if run_id == target_run_id and operation == PREPARE_OPERATION)
            assert prepare_payload["disclosure"]["disclosure_id"] != "disclosure-1"
        else:
            assert task_records == []
            denied = next(result for result, _ in recorder.results if result.llm_name == "yichen_invoke_tool")
            assert denied.error_code == "beichen.capability_disclosure_stale"
    finally:
        executor.stop()
        registry.stop()
        state.stop()
