from __future__ import annotations

from dataclasses import replace
from datetime import timedelta
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator
from pydantic import ValidationError, create_model

from core.beichen_hub import FoundationCapabilityProvider, JsonPersonaStateStore
from core.beichen_hub.application import BeichenApplication
from core.beichen_hub.automation_event_policy import (
    is_registered_automation_trigger_event,
    is_trusted_automation_trigger_event,
)
from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.capabilities.execution_evidence import ToolExecutionCallerBinding, ToolExecutionOriginKind
from core.beichen_hub.capabilities.provider import GovernanceCallerBinding
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.contracts import (
    CapabilityDefinition,
    CapabilityPolicyOutcome,
    ConfirmationGrant,
    EventType,
    HubRunPhase,
    HubRunStatus,
    InteractionDecision,
    InteractionKind,
    InteractionResponsePayload,
    PendingInteraction,
    ScheduleKind,
    ScheduleOccurrenceStatus,
    ScheduledTask,
    ToolExecutionRequest,
    canonical_json_hash,
    new_event_id,
    new_run_id,
    new_tool_call_id,
    new_wait_id,
    utc_now,
)
from core.beichen_hub.contracts.common import ContractModel
from core.beichen_hub.errors import HUB_SCHEDULE_AUTHORITY_CONFIRMATION_REQUIRED, HUB_SCHEDULE_CONFLICT, HubRuntimeError
from core.beichen_hub.governance.contracts import CORE_ADMIN_GROUP_ID, HardPermission
from core.beichen_hub.information_control.contracts import ProjectionStatus
from core.beichen_hub.scheduling import ScheduleEventSource, ScheduleService, SchedulerConfig
from core.beichen_hub.scheduling.event_factory import event_for_occurrence, notification_event_for_occurrence
from core.beichen_hub.scheduling.service import SCHEDULE_AUTHORITY_DENIED, SCHEDULE_AUTHORITY_NOT_CURRENT

from .runtime_factories import message_event
from .test_scheduling import RecordingSubmitter, state_service, task, tool_context_for


@pytest.fixture
def state(tmp_path):
    service = state_service(tmp_path)
    service.start()
    try:
        yield service
    finally:
        service.stop()


def _model_context(event):
    context = tool_context_for(event)
    return replace(context, root_event=event, trigger_event=event, caller_binding=ToolExecutionCallerBinding(
        origin_kind=ToolExecutionOriginKind.MODEL,
        run_id=context.run_id, invocation_id=context.invocation_id,
        source_adapter=event.source.adapter, source_instance_id=event.source.instance_id,
    ))


def _claim_model_run(state, context):
    generation = context.runtime_generation
    lease_id = f"synthetic-live-lease-{context.run_id}"
    runs = state.run_repository
    runs.claim_for_execution(context.run_id, generation=generation, lease_id=lease_id)
    runs.advance_phase(context.run_id, HubRunPhase.EXECUTING_TOOL, current_invocation_id=context.invocation_id,
                       generation=generation, lease_id=lease_id)


def _admit_model_run(state, event):
    seed = _model_context(event)
    admission = state.run_repository.register_event(
        event, scheduling_key=event.session.session_id, confirmation_policy=SameActorConfirmationPolicy(),
    )
    binding = seed.caller_binding.model_copy(update={"run_id": admission.run_id})
    context = replace(seed, run_id=admission.run_id, caller_binding=binding)
    _claim_model_run(state, context)
    return context


def _local_context(state):
    root = message_event("approval-seed", actor_id="native-account", session_id="desktop-session")
    root = root.model_copy(update={
        "direct_user_interaction": True,
        "source": root.source.model_copy(update={
            "adapter": "native_frontend", "instance_id": "native-default", "module_id": "native.interaction.main",
            "metadata": {
                "source": {"metadata": {"workspace_id": "my-workspace"}},
                "beichen_trusted_host_scope": {
                    "owner_id": "local-owner", "principal_id": "native-account", "workspace_id": "my-workspace",
                    "desktop_session_id": "desktop-session", "desktop_worker_generation": 1,
                    "host_command_operator": True,
                },
            },
        }),
    })
    context = _admit_model_run(state, root)
    return replace(context, governance_caller_binding=GovernanceCallerBinding(
        context.run_id, "PID_person", CORE_ADMIN_GROUP_ID, 10,
    ))


def _original_information(state, event_id, run_id):
    assert state.run_repository.get(run_id).root_event.event_id == event_id
    return SimpleNamespace(
        identity=SimpleNamespace(status=ProjectionStatus.RESOLVED, canonical_subject_id="PID_person",
                                 permission_group_id=CORE_ADMIN_GROUP_ID),
        governance=SimpleNamespace(status=ProjectionStatus.RESOLVED, governance_revision=10),
    )


def _service(state, **overrides):
    options = dict(
        native_operator=lambda _: True, authority_revalidator=lambda *args: True,
        find_run=state.run_repository.get,
        original_information=lambda event_id, run_id: _original_information(state, event_id, run_id),
    )
    return ScheduleService(state.schedules, **(options | overrides))


def _arguments():
    return {
        "name_zh": "Daily review", "name_en": "daily-review", "kind": "once",
        "run_at": (utc_now() - timedelta(seconds=1)).isoformat(),
        "content": "Make a local note after reading, only when permitted.",
        "goal": "review changes", "planner": "audit text is not identity",
        "registered_permissions": ["workspace.write"],
    }


def _request(context, arguments):
    return ToolExecutionRequest(
        run_id=context.run_id, invocation_id=context.invocation_id,
        tool_call_id=new_tool_call_id(), item_index=0, capability_id="beichen.schedule.create",
        llm_name="beichen_schedule_create", arguments=arguments,
        arguments_hash=canonical_json_hash(arguments), catalog_generation=1, catalog_hash="a" * 64,
    )


def _confirmed(state, context, request):
    grant = ConfirmationGrant(
        run_id=context.run_id, interaction_id=new_wait_id(), tool_call_id=request.tool_call_id,
        capability_id=request.capability_id, arguments_hash=request.arguments_hash,
        catalog_generation=request.catalog_generation, catalog_hash=request.catalog_hash,
        work_mode_id=1, control_mode=context.control_mode, session_id=context.session.session_id,
        run_revision=0, expires_at=utc_now() + timedelta(minutes=1),
    )
    event = context.root_event.model_copy(update={
        "event_id": new_event_id(), "event_type": EventType.INTERACTION_RESPONSE, "execution": None,
        "deduplication_key": f"approval:{grant.interaction_id}",
        "payload": InteractionResponsePayload(
            run_id=context.run_id, interaction_id=grant.interaction_id,
            interaction_kind=InteractionKind.CONFIRMATION, decision=InteractionDecision.ACCEPTED,
        ),
    })
    runs = state.run_repository
    record = runs.get(context.run_id)
    waiting = record.state.transition(HubRunStatus.WAITING_FOR_CONFIRMATION, pending_interaction=PendingInteraction(
        interaction_id=grant.interaction_id, kind=InteractionKind.CONFIRMATION,
        requested_by_invocation_id=context.invocation_id, prompt="Confirm the exact plan", subject="plan",
        expires_at=grant.expires_at,
    ))
    runs.replace_state(context.run_id, expected_revision=record.state.revision, state=waiting,
                       generation=record.execution_generation, lease_id=record.execution_lease_id)
    submission = runs.register_event(
        event, scheduling_key=event.session.session_id, confirmation_policy=SameActorConfirmationPolicy(),
    )
    assert submission.resumed
    _claim_model_run(state, context)
    return replace(context, trigger_event=event, confirmation_grant=grant,
                   current_execution_request=request, current_execution_id=request.execution_id)


def _create_registered(state, service):
    context = _local_context(state)
    arguments = _arguments()
    request = _request(context, arguments)
    return service.create(arguments, _confirmed(state, context, request))


@pytest.mark.parametrize("changes", [None, "arguments_changed", "auto", "remote_response", "revoked",
                                     "pid_rebound", "group_changed", "revision_regressed"])
def test_registration_requires_exact_current_native_consent(state, changes):
    remote_checks = []
    service = _service(
        state,
        authority_revalidator=lambda binding, permission: remote_checks.append((binding, permission)) is None
        and changes != "revoked",
    )
    arguments, context = _arguments(), _local_context(state)
    request = _request(context, arguments)
    decision = service.evaluate_creation(request, context)
    assert decision.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
    assert decision.code == HUB_SCHEDULE_AUTHORITY_CONFIRMATION_REQUIRED
    assert all(text in decision.confirmation_subject for text in (
        arguments["content"], "workspace.write", "review changes", arguments["run_at"],
    ))
    assert service.count() == 0 and not remote_checks
    confirmed = _confirmed(state, context, request)
    if changes == "arguments_changed":
        arguments = {**arguments, "content": "different contents"}
    elif changes == "auto":
        confirmed = replace(confirmed, automatic_confirmation_approved=True)
    elif changes == "remote_response":
        response = confirmed.trigger_event.model_copy(update={"source": message_event("remote").source})
        confirmed = replace(confirmed, trigger_event=response)
    elif changes in {"pid_rebound", "group_changed", "revision_regressed"}:
        identity_changes = {"pid_rebound": {"principal_id": "PID_other"},
                            "group_changed": {"permission_group_id": "another-group"},
                            "revision_regressed": {"governance_revision": 9}}
        confirmed = replace(confirmed, governance_caller_binding=replace(
            confirmed.governance_caller_binding, **identity_changes[changes],
        ))
    if changes is not None:
        with pytest.raises(HubRuntimeError) as error:
            service.create(arguments, confirmed)
        assert error.value.code == (SCHEDULE_AUTHORITY_NOT_CURRENT if changes == "revoked" else SCHEDULE_AUTHORITY_DENIED)
        assert service.count() == 0
        assert bool(remote_checks) == (changes == "revoked")
        return
    saved = service.create(arguments, confirmed)
    grant = saved.registered_authority
    assert grant.person_id == context.governance_caller_binding.principal_id
    assert grant.native_principal_id == context.actor.external_id
    assert grant.workspace_id == "my-workspace"
    assert remote_checks == [(grant, HardPermission.WORKSPACE_WRITE)]
    assert state.schedules.get(saved.schedule_id).registered_authority == grant


@pytest.mark.parametrize("changes", [{"registered_permissions": []}, {"registered_permissions": ["automation.manage"]},
                                      {"notify_beichen": True, "notification_prompt": "Do work again."},
                                      {"execution_mode": "automation_script", "script": {"capability_id": "x", "arguments": {}}}])
def test_only_reviewable_non_script_wakeups_can_register(state, changes):
    service = _service(state)
    context, arguments = _local_context(state), {**_arguments(), **changes}
    with pytest.raises(HubRuntimeError):
        service.evaluate_creation(_request(context, arguments), context)
    assert service.count() == 0


@pytest.mark.parametrize("missing", ["find_run", "original_information", "native_operator"])
def test_registration_cannot_begin_without_the_authoritative_local_run_and_identity(state, missing):
    service = _service(state, **{missing: None})
    context, arguments = _local_context(state), _arguments()
    with pytest.raises(HubRuntimeError) as error:
        service.evaluate_creation(_request(context, arguments), context)
    assert error.value.code == SCHEDULE_AUTHORITY_DENIED
    assert not service.count()


def _admit_occurrence(state, saved, *, receipt=True):
    occurrence = state.schedules.claim_due(saved.schedule_id, utc_now())
    event = event_for_occurrence(saved, occurrence)
    assert event.reply_target is None and not event.direct_user_interaction
    context = _admit_model_run(state, event)
    if receipt:
        state.schedules.mark_submitted(occurrence, trigger_event_id=event.event_id, run_id=context.run_id)
    return occurrence, context


def _check_effect(policy, context, permission):
    definition = CapabilityDefinition(
        capability_id="test.plan.effect", llm_name="test_plan_effect", description="Test effect",
        input_schema={"type": "object"}, canonical_action_ref=permission.value if permission is not None else None,
    )
    request = _request(context, {}).model_copy(update={
        "capability_id": definition.capability_id, "llm_name": definition.llm_name,
    })
    return policy.evaluate(request, definition, context)


@pytest.mark.parametrize("has_receipt", [False, True])
def test_registered_wakeup_uses_real_run_and_has_no_software_fallback(state, has_receipt):
    current, software_checks = [True], []
    service = _service(state, authority_revalidator=lambda *args: current[0])
    registered = _create_registered(state, service)
    occurrence, context = _admit_occurrence(state, registered, receipt=has_receipt)
    event = context.root_event
    assert is_registered_automation_trigger_event(event) and not is_trusted_automation_trigger_event(event)
    assert "registered_authority" not in event.model_dump_json()
    assert service.resolve_autonomous_model_run(context).schedule_id == registered.schedule_id
    assert service.allows_autonomous_model_run(context)
    notification = notification_event_for_occurrence(registered, occurrence)
    assert service.resolve_autonomous_model_run(_model_context(notification)) is None
    policy = BeichenAuthorizationCapabilityPolicy(
        beichen_effect_authorizer=lambda permission: software_checks.append(permission) is None,
        scheduled_effect_policy=service.evaluate_scheduled_effect,
    )
    assert _check_effect(policy, context, HardPermission.WORKSPACE_WRITE).outcome == CapabilityPolicyOutcome.ALLOW
    assert _check_effect(policy, context, HardPermission.SYSTEM_MAINTENANCE).outcome == CapabilityPolicyOutcome.DENY
    wrong_run = new_run_id()
    forged = replace(context, run_id=wrong_run,
                     caller_binding=context.caller_binding.model_copy(update={"run_id": wrong_run}))
    assert _check_effect(policy, forged, HardPermission.WORKSPACE_WRITE).outcome == CapabilityPolicyOutcome.DENY
    current[0] = False
    assert not service.allows_autonomous_model_run(context)
    assert _check_effect(policy, context, HardPermission.WORKSPACE_WRITE).code == SCHEDULE_AUTHORITY_NOT_CURRENT
    assert _check_effect(policy, context, None).code == SCHEDULE_AUTHORITY_NOT_CURRENT
    current[0] = True
    service.cancel(registered.schedule_id)
    assert service.resolve_autonomous_model_run(context) is None
    assert _check_effect(policy, context, HardPermission.WORKSPACE_WRITE).outcome == CapabilityPolicyOutcome.DENY
    assert not software_checks


def test_unregistered_native_identity_is_not_borrowed_and_software_permission_stays_live(state):
    switches = [False]
    service = ScheduleService(state.schedules, find_run=state.run_repository.get,
                              authority_revalidator=lambda *args: pytest.fail("old plans do not owe a human grant"))
    old = state.schedules.create(task(kind=ScheduleKind.ONCE, next_fire_at=utc_now()))
    _, context = _admit_occurrence(state, old)
    assert is_trusted_automation_trigger_event(context.root_event)
    assert service.allows_autonomous_model_run(context)
    policy = BeichenAuthorizationCapabilityPolicy(
        beichen_effect_authorizer=lambda _: switches[0], scheduled_effect_policy=service.evaluate_scheduled_effect,
    )
    assert _check_effect(policy, context, HardPermission.SYSTEM_MAINTENANCE).outcome == CapabilityPolicyOutcome.DENY
    switches[0] = True
    assert _check_effect(policy, context, HardPermission.SYSTEM_MAINTENANCE).outcome == CapabilityPolicyOutcome.ALLOW


def test_revoked_registered_occurrence_settles_without_submitting_and_leaves_ordinary_work_running(state, tmp_path):
    current = [True]
    service = _service(state, authority_revalidator=lambda *args: current[0])
    registered = _create_registered(state, service)
    ordinary = state.schedules.create(task(kind=ScheduleKind.ONCE, next_fire_at=utc_now()))
    current[0] = False
    sink = RecordingSubmitter()
    scheduler = ScheduleEventSource(state.schedules, config=SchedulerConfig(),
                                    registered_wakeup_is_current=service.registered_wakeup_is_current)
    scheduler._submit, scheduler._get_run, scheduler._startup_reconciled = sink.submit, sink.get_run, True
    scheduler._tick()
    denied = state.schedules.latest_occurrences([registered.schedule_id])[registered.schedule_id]
    assert denied.status == ScheduleOccurrenceStatus.FAILED and denied.run_id is None
    assert "no Run was submitted" in denied.result_summary
    assert len(sink.events) == 1 and sink.events[0].payload.schedule_id == ordinary.schedule_id
    registration = next(
        tool for tool in FoundationCapabilityProvider(
            JsonPersonaStateStore(tmp_path / "persona.json"), schedule_service=service,
        ).load() if tool.definition.capability_id == "beichen.schedule.list"
    )
    response = registration.handler.execute({}, None)
    Draft202012Validator(registration.definition.output_schema).validate(response)
    rows = {item["schedule_id"]: item for item in response["schedules"]}
    assert rows[registered.schedule_id]["status"] == "completed"
    assert rows[registered.schedule_id]["last_result"] == {
        "scheduled_for": denied.scheduled_for.isoformat(),
        "status": "failed", "run_id": None, "run_status": None,
    }
    assert rows[ordinary.schedule_id]["last_result"]["status"] == "submitted"


@pytest.mark.parametrize("has_claim", [False, True])
@pytest.mark.parametrize("batch_size", [1, 100])
def test_native_service_startup_neither_loses_nor_replays_the_registered_occurrence(state, has_claim, batch_size):
    ready = [False]
    service = _service(state)
    registered = _create_registered(state, service)
    if has_claim:
        state.schedules.claim_due(registered.schedule_id, utc_now())
    ordinary = state.schedules.create(task(kind=ScheduleKind.ONCE, next_fire_at=utc_now()))
    sink = RecordingSubmitter()
    scheduler = ScheduleEventSource(
        state.schedules, config=SchedulerConfig(due_batch_size=batch_size), registered_wakeup_ready=lambda: ready[0],
        registered_wakeup_is_current=service.registered_wakeup_is_current,
    )
    scheduler._submit, scheduler._get_run, scheduler._startup_reconciled = sink.submit, sink.get_run, True
    scheduler._tick()
    assert [event.payload.schedule_id for event in sink.events] == [ordinary.schedule_id]
    before = state.schedules.list_occurrences(registered.schedule_id)
    assert [item.status for item in before] == ([ScheduleOccurrenceStatus.CLAIMED] if has_claim else [])
    ready[0] = True
    scheduler._tick()
    assert [event.payload.schedule_id for event in sink.events] == [ordinary.schedule_id, registered.schedule_id]
    after, = state.schedules.list_occurrences(registered.schedule_id)
    assert after.status == ScheduleOccurrenceStatus.SUBMITTED and after.scheduled_for == registered.next_fire_at
    if has_claim:
        assert before[0].occurrence_key == after.occurrence_key


def test_plan_storage_preserves_the_legacy_shape_and_refuses_unsafe_downgrade(state):
    legacy = create_model("LegacyScheduledTaskShape", __base__=ContractModel, **{
        name: (field.annotation, field) for name, field in ScheduledTask.model_fields.items()
        if name not in {"schema_version", "registered_authority", "calendar_rule"}
    }, calendar_rule=(object, None))
    old_task = task(kind=ScheduleKind.ONCE, next_fire_at=utc_now())
    state.schedules.create(old_task)
    service = _service(state)
    registered = _create_registered(state, service)
    for saved in (old_task, registered):
        row = state.schedules._database.read_one("SELECT * FROM scheduled_tasks WHERE schedule_id = ?", (saved.schedule_id,))
        payload = state.schedules._decode_payload(row)
        assert ScheduledTask.model_validate(payload) == saved
        if saved.registered_authority is None:
            assert "registered_authority" not in payload
            assert legacy.model_validate(payload).schedule_id == saved.schedule_id
        else:
            projection = BeichenApplication._scheduled_task_payload(saved)
            assert projection["registered_permissions"] == ["workspace.write"]
            assert {"person_id", "owner_id", "native_principal_id", "registered_authority"}.isdisjoint(projection)
            with pytest.raises(ValidationError, match="registered_authority"):
                legacy.model_validate(payload)
            with pytest.raises(HubRuntimeError) as error:
                service.update(saved.schedule_id, {"content": "this was never approved"})
            assert error.value.code == HUB_SCHEDULE_CONFLICT


def test_cold_plans_deliver_only_messages_and_the_model_can_finish_without_a_tool(tmp_path):
    from .test_agent_runner import build_runtime, final_output, wait_until

    first = state_service(tmp_path / "plans")
    first.start()
    try:
        registered = _create_registered(first, _service(first))
        ordinary = first.schedules.create(task(kind=ScheduleKind.ONCE, next_fire_at=utc_now()))
    finally:
        first.stop()

    second = state_service(tmp_path / "plans")
    second.start()
    runtime, gateway, recorder, _, _ = build_runtime(
        tmp_path, [final_output("Read the reminder."), final_output("No further work needed.")],
        primary_route_provider=lambda: {"channel_id": "fixture", "model_id": "fixture"},
    )
    runtime.start()
    try:
        plans = {plan.schedule_id: plan for plan in second.schedules.list_tasks()}
        assert plans == {p.schedule_id: p for p in (registered, ordinary)}
        source = ScheduleEventSource(second.schedules, config=SchedulerConfig(),
            registered_wakeup_ready=lambda: True, registered_wakeup_is_current=_service(second).registered_wakeup_is_current)
        source._submit, source._get_run, source._startup_reconciled = runtime.submit_event, runtime.get_run, True
        source._tick()
        for plan in plans.values():
            occurrence, = second.schedules.list_occurrences(plan.schedule_id)
            assert occurrence.run_id is not None
            wait_until(lambda: runtime.get_run(occurrence.run_id).status == HubRunStatus.COMPLETED, timeout=6)
            event = runtime.get_run_record(occurrence.run_id).root_event
            assert event.reply_target is None and event.actor != plan.actor
            assert event.session.session_id == "automation:" + plan.schedule_id
            assert event.payload.content == plan.content
            assert "registered_authority" not in event.model_dump_json()
        source._tick()
        assert len(gateway.requests) == 2 and not recorder.results
        prompt = " ".join(part.text or "" for request in gateway.requests
                          for message in request.input.messages for part in message.content)
        assert all(plan.content[0].text in prompt for plan in plans.values())
        assert all(len(second.schedules.list_occurrences(plan.schedule_id)) == 1 for plan in plans.values())
    finally:
        runtime.stop()
        second.stop()
