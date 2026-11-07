from __future__ import annotations

from dataclasses import replace
from datetime import timedelta
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityDefinition,
    CapabilityExecutor,
    CapabilityRegistration,
    CapabilityRegistry,
    FoundationCapabilityProvider,
    JsonPersonaStateStore,
    RuntimeStateConfig,
    RuntimeStateService,
    ScheduleEventSource,
    ScheduleKind,
    ScheduleOccurrence,
    ScheduleOccurrenceStatus,
    ScheduleService,
    ScheduleStatus,
    SchedulerConfig,
    StaticCapabilityProvider,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionStatus,
    WorkModeDefinition,
    WorkModeSelectionSource,
    work_mode_scope_key,
)
from core.beichen_hub.application import (
    BeichenApplication,
    _CurrentBeichenScriptAuthorizer,
)
from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.capabilities import GovernanceCallerBinding
from core.beichen_hub.automation_event_policy import is_trusted_automation_trigger_event
from core.beichen_hub.contracts import (
    new_invocation_id,
    new_run_id,
    occurrence_key_for,
    utc_now,
)
from core.beichen_hub.governance import (
    BEICHEN_SOFTWARE_PRINCIPAL,
    CORE_ADMIN_GROUP_ID,
    USER_GROUP_ID,
    EffectAuthorizationRequest,
    GovernanceService,
    HardPermission,
    InMemoryGovernanceRepository,
    PrincipalRef,
)
from core.automation.free_plan_script_port import FreePlanScriptPort
from core.beichen_hub.scheduling.capability_script_runner import CapabilityFreePlanScriptRunner
from core.beichen_hub.scheduling.event_factory import event_for_occurrence
from core.beichen_hub.scheduling.service import FREE_PLAN_REQUEST_AUTHORITY_PROMPT
from core.beichen_hub.sequence_protocol.guidance_reader import StandardGuidanceReader
from core.beichen_hub.sequence_protocol.guidance import BEICHEN_OPERATING_GUIDE_ID

from .runtime_factories import message_event
from .test_capability_executor import FunctionHandler, RecordingRecorder
from .test_governance_domain import core_admin, person
from .test_scheduling import RecordingSubmitter, task


@pytest.fixture
def plan_runtime(tmp_path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    repository = InMemoryGovernanceRepository()
    core_person, ordinary_person = person(1), person(2)
    repository.assign_person_group(core_person.principal_id, CORE_ADMIN_GROUP_ID)
    repository.upsert_external_core_admin(core_admin(core_person))
    repository.assign_person_group(ordinary_person.principal_id, USER_GROUP_ID)
    governance = GovernanceService(repository)
    authorization_calls = []
    requester_verifications = []

    def authorize_person(binding, permission):
        authorization_calls.append(("person", permission))
        return governance.authorize_effect(EffectAuthorizationRequest(
            principal=PrincipalRef.person(binding.principal_id), permission=permission,
        ))

    def authorize_beichen(permission):
        authorization_calls.append(("beichen", permission))
        return governance.authorize_effect(EffectAuthorizationRequest(
            principal=BEICHEN_SOFTWARE_PRINCIPAL, permission=permission,
        ))

    def verify_requester(binding):
        requester_verifications.append(binding)
        return (
            repository.person_group_id(binding.principal_id) == binding.permission_group_id
            and repository.governance_revision() >= binding.governance_revision
        )

    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    persona.upsert_work_mode(WorkModeDefinition(mode_id=2, title="Daily"))
    schedules = ScheduleService(state.schedules)
    read_handler = FunctionHandler(lambda arguments, context: {"ok": True})
    write_handler = FunctionHandler(lambda arguments, context: {"ok": True})
    targets = tuple(CapabilityRegistration(
        definition=CapabilityDefinition(
            capability_id=f"test.plan.{action}", llm_name=f"test_plan_{action}",
            description=action, input_schema={"type": "object", "additionalProperties": False},
            output_schema={"type": "object"},
            canonical_action_ref=HardPermission.WORKSPACE_WRITE.value if action == "write" else None,
        ), handler=handler,
    ) for action, handler in (("read", read_handler), ("write", write_handler)))
    registry = CapabilityRegistry(
        providers=(FoundationCapabilityProvider(persona, schedule_service=schedules),
                   StaticCapabilityProvider("plan-targets", targets)),
        persona_store=persona, config=CapabilitiesConfig(),
    )
    registry.start()
    policy = BeichenAuthorizationCapabilityPolicy(
        effect_authorizer=authorize_person, beichen_effect_authorizer=authorize_beichen,
        requester_revalidator=verify_requester,
    )
    executor = CapabilityExecutor(
        registry=registry, recorder=RecordingRecorder(), policy=policy,
        repository=state.tool_executions,
    )
    executor.start()
    runtime = SimpleNamespace(
        state=state, repository=repository, persona=persona, schedules=schedules,
        registry=registry, executor=executor, policy=policy,
        authorize_beichen=authorize_beichen, authorization_calls=authorization_calls,
        requester_verifications=requester_verifications,
        read_handler=read_handler, write_handler=write_handler,
        core_person=core_person, ordinary_person=ordinary_person,
    )
    try:
        yield runtime
    finally:
        executor.stop()
        registry.stop()
        state.stop()


def self_event():
    # The scheduler owner builds this from an already-admitted durable plan,
    # not from fields supplied by a model or an incoming human message.
    seed = task(kind=ScheduleKind.ONCE, next_fire_at=utc_now() + timedelta(minutes=5))
    key = occurrence_key_for(seed.schedule_id, seed.next_fire_at)
    occurrence = ScheduleOccurrence(
        occurrence_key=key, schedule_id=seed.schedule_id,
        scheduled_for=seed.next_fire_at, deduplication_key=f"schedule:{key}",
        status=ScheduleOccurrenceStatus.CLAIMED,
    )
    event = event_for_occurrence(seed, occurrence)
    assert is_trusted_automation_trigger_event(event)
    return event


def context_for(runtime, requester, *, mode_id=1, event=None):
    event = event or (self_event() if requester == "self" else message_event("plan:request"))
    scope = work_mode_scope_key(event)
    if mode_id != 1:
        runtime.persona.switch_work_mode(scope, mode_id, source=WorkModeSelectionSource.USER_ACTION)
    mode = runtime.persona.resolve_work_mode(scope)
    catalog = runtime.registry.snapshot(mode, event.execution.control_mode)
    run_id = new_run_id()
    principal = runtime.core_person if requester == "core" else runtime.ordinary_person
    binding = None if requester in {"self", "missing", "conflict"} else GovernanceCallerBinding(
        run_id=run_id, principal_id=principal.principal_id,
        permission_group_id=CORE_ADMIN_GROUP_ID if requester == "core" else USER_GROUP_ID,
        governance_revision=runtime.repository.governance_revision(),
    )
    return ToolExecutionContext(
        run_id=run_id, invocation_id=new_invocation_id(), event_id=event.event_id,
        source=event.source, actor=event.actor, session=event.session,
        control_mode=event.execution.control_mode, work_mode=mode,
        work_mode_scope_key=scope, catalog_snapshot=catalog,
        reply_target=event.reply_target, cancellation_check=lambda: False,
        execution_context=event.execution, root_event=event,
        governance_caller_binding=binding,
    )


def arguments_for(kind, *, when=None, script=None):
    when = when or utc_now() + timedelta(minutes=2)
    arguments = {
        "name_zh": "Bounded schedule", "name_en": "bounded-schedule",
        "content": "synthetic task", "goal": "verify a bounded occurrence",
        "kind": kind, "execution_mode": "automation_script" if script else "non_automation_script",
        "make_up": False, "notify_beichen": False,
        "planner": {"id": "beichen", "display_name": "untrusted planner text"},
    }
    if kind == "once":
        arguments["run_at"] = when.isoformat()
    elif kind == "interval":
        arguments.update(interval_seconds=60, first_run_at=when.isoformat())
    else:
        arguments["calendar_rule"] = {
            "frequency": "daily", "local_time": "22:34", "timezone": "Asia/Shanghai",
        }
    if script:
        arguments["script"] = {"capability_id": script, "arguments": {}}
    return arguments


def create(runtime, context, kind="once", **arguments):
    return runtime.executor.execute_ordered(
        [ToolCallItem(tool_name="beichen_schedule_create", arguments=arguments_for(kind, **arguments))],
        catalog=context.catalog_snapshot, context=context,
    ).results[0]


@pytest.mark.parametrize("kind", ["once", "interval", "calendar"])
@pytest.mark.parametrize(("requester", "enabled", "allowed", "authorizer"), [
    ("core", False, True, "person"),
    ("core", True, True, "person"),
    ("ordinary", False, False, "beichen"),
    ("ordinary", True, True, "beichen"),
    ("self", False, True, None),
    ("self", True, True, None),
    ("missing", True, False, None),
    ("conflict", True, False, None),
])
def test_creation_uses_real_request_authority(plan_runtime, kind, requester, enabled, allowed, authorizer):
    runtime = plan_runtime
    runtime.repository.set_beichen_core_enabled(enabled)
    context = context_for(runtime, requester)
    result = create(runtime, context, kind)
    assert result.status == (ToolExecutionStatus.SUCCEEDED if allowed else ToolExecutionStatus.DENIED)
    assert runtime.authorization_calls == ([] if authorizer is None else [(authorizer, HardPermission.AUTOMATION_MANAGE)])
    assert runtime.requester_verifications == ([context.governance_caller_binding] if requester == "ordinary" else [])
    assert runtime.schedules.count() == int(allowed)
    if allowed:
        saved = runtime.state.schedules.get(result.output["schedule_id"])
        assert saved.created_by_run_id == context.run_id
        assert saved.source == context.source and saved.actor == context.actor
    elif requester in {"missing", "conflict"}:
        assert result.error_code == "beichen_automation_requester_unverified"
    else:
        assert result.error_code == "beichen_core_disabled"


@pytest.mark.parametrize("action", ["cancel", "update", "delete"])
@pytest.mark.parametrize(("requester", "enabled", "allowed", "authorizer"), [
    ("core", False, True, "person"),
    ("core", True, True, "person"),
    ("ordinary", False, False, "beichen"),
    ("ordinary", True, True, "beichen"),
    ("self", False, True, None),
    ("self", True, True, None),
    ("missing", True, False, None),
    ("conflict", True, False, None),
])
def test_plan_mutations_use_the_same_request_authority(plan_runtime, action, requester, enabled, allowed, authorizer):
    runtime = plan_runtime
    seed = create(runtime, context_for(runtime, "core"))
    schedule_id = seed.output["schedule_id"]
    original = runtime.state.schedules.get(schedule_id)
    runtime.authorization_calls.clear()
    runtime.repository.set_beichen_core_enabled(enabled)
    context = context_for(runtime, requester)
    arguments = {"schedule_id": schedule_id}
    if action == "update":
        arguments["goal"] = "updated bounded goal"
    result = runtime.executor.execute_ordered(
        [ToolCallItem(tool_name=f"beichen_schedule_{action}", arguments=arguments)],
        catalog=context.catalog_snapshot, context=context,
    ).results[0]
    assert result.status == (ToolExecutionStatus.SUCCEEDED if allowed else ToolExecutionStatus.DENIED)
    assert runtime.authorization_calls == ([] if authorizer is None else [(authorizer, HardPermission.AUTOMATION_MANAGE)])
    if not allowed:
        assert runtime.state.schedules.get(schedule_id) == original
    elif action == "update":
        assert runtime.state.schedules.get(schedule_id).goal == arguments["goal"]
    else:
        assert runtime.state.schedules.get(schedule_id).status == {
            "cancel": ScheduleStatus.CANCELLED, "delete": ScheduleStatus.DELETED,
        }[action]


@pytest.mark.parametrize("failure", ["unavailable", "group_changed", "conflict"])
def test_delegation_requires_a_current_requester_even_when_switch_is_on(plan_runtime, failure):
    runtime = plan_runtime
    runtime.repository.set_beichen_core_enabled(True)
    context = context_for(runtime, "ordinary")
    if failure == "unavailable":
        runtime.policy._requester_revalidator = None
    elif failure == "group_changed":
        runtime.repository.assign_person_group(runtime.ordinary_person.principal_id, CORE_ADMIN_GROUP_ID)
    else:
        def conflict(_binding):
            raise RuntimeError("current exact account binding conflicts")
        runtime.policy._requester_revalidator = conflict
    result = create(runtime, context)
    assert result.status == ToolExecutionStatus.DENIED
    assert result.error_code == "beichen_automation_requester_not_current"
    assert runtime.authorization_calls == [] and runtime.schedules.count() == 0


@pytest.mark.parametrize("mode_id", [1, 2])
def test_work_state_cannot_change_identity_or_authority(plan_runtime, mode_id):
    runtime = plan_runtime
    context = context_for(runtime, "ordinary", mode_id=mode_id)
    before = runtime.persona.resolve_work_mode(context.work_mode_scope_key)
    result = create(runtime, context)
    assert result.status == ToolExecutionStatus.DENIED
    assert runtime.persona.resolve_work_mode(context.work_mode_scope_key) == before
    assert runtime.schedules.count() == 0
    assert runtime.authorization_calls == [("beichen", HardPermission.AUTOMATION_MANAGE)]


@pytest.mark.parametrize("spoof", ["markers", "owner_actor", "event_id", "context", "planner"])
def test_copied_markers_or_planner_never_turn_a_request_into_self_origin(plan_runtime, spoof):
    runtime = plan_runtime
    event = message_event("plan:spoof")
    if spoof == "markers":
        event = event.model_copy(update={"metadata": {"trusted_internal_event": True, "beichen_automation_task": True}})
    elif spoof == "owner_actor":
        original = self_event()
        event = event.model_copy(update={"actor": original.actor, "metadata": original.metadata})
    elif spoof == "event_id":
        original = self_event()
        event = original.model_copy(update={"event_id": "evt_" + "0" * 32})
    context = context_for(runtime, "ordinary", event=event)
    if spoof == "context":
        original = self_event()
        context = replace(context, root_event=original)
    result = create(runtime, context)
    assert result.status == ToolExecutionStatus.DENIED
    assert runtime.schedules.count() == 0


def test_default_switch_and_retired_local_policy_never_grant_authority(tmp_path):
    repository = InMemoryGovernanceRepository()
    assert repository.beichen_core_enabled() is False
    legacy = tmp_path / "free_plan_policy.json"
    legacy.write_text('{"allow_non_core_admin_requests": true}', encoding="utf-8")
    application = object.__new__(BeichenApplication)
    application.automation_settings_path = tmp_path / "automation-settings.json"
    policy = application.free_plan_request_policy()
    assert policy == {"prompt": FREE_PLAN_REQUEST_AUTHORITY_PROMPT}
    assert not hasattr(application, "set_free_plan_request_policy")
    assert "日常" in policy["prompt"] and "默认关闭" in policy["prompt"]


def test_three_created_kinds_survive_restart_and_submit_bounded_work(plan_runtime):
    runtime = plan_runtime
    ids = []
    for kind in ("once", "interval", "calendar"):
        result = create(runtime, context_for(runtime, "core"), kind)
        assert result.status == ToolExecutionStatus.SUCCEEDED
        ids.append(result.output["schedule_id"])
    runtime.state.stop()
    runtime.state.start()
    submitter = RecordingSubmitter()
    scheduler = ScheduleEventSource(runtime.state.schedules, config=SchedulerConfig())
    scheduler._submit, scheduler._get_run = submitter.submit, submitter.get_run
    scheduler._startup_reconciled = True
    due = utc_now() - timedelta(seconds=1)
    for schedule_id in ids:
        saved = runtime.state.schedules.get(schedule_id)
        runtime.state.schedules.update(saved.model_copy(update={
            "next_fire_at": due, "revision": saved.revision + 1, "updated_at": utc_now(),
        }))
    scheduler._tick()
    assert len(submitter.events) == 3
    assert all(is_trusted_automation_trigger_event(event) for event in submitter.events)
    for run_id in list(submitter.states):
        submitter.complete(run_id)
    scheduler._tick()
    assert runtime.state.schedules.get(ids[0]).status == ScheduleStatus.COMPLETED
    settled = runtime.state.schedules.latest_occurrences(ids)
    assert all(settled[schedule_id].status == ScheduleOccurrenceStatus.COMPLETED for schedule_id in ids)
    assert all(not scheduler._run_active(runtime.state.schedules.get(schedule_id), submitter.get_run) for schedule_id in ids)


def test_frozen_read_needs_no_admin_switch_but_target_write_uses_live_authority(plan_runtime):
    runtime = plan_runtime
    due = utc_now() - timedelta(seconds=1)
    read = create(runtime, context_for(runtime, "core"), script="test.plan.read", when=due)
    write = create(runtime, context_for(runtime, "core"), script="test.plan.write", when=due)
    assert read.status == write.status == ToolExecutionStatus.SUCCEEDED
    runtime.authorization_calls.clear()
    port = FreePlanScriptPort(
        runner=CapabilityFreePlanScriptRunner(registry=runtime.registry, executor=runtime.executor, persona_store=runtime.persona),
        authorizer=_CurrentBeichenScriptAuthorizer(runtime.authorize_beichen),
    )
    scheduler = ScheduleEventSource(runtime.state.schedules, config=SchedulerConfig(), script_runner=port)
    submitter = RecordingSubmitter()
    scheduler._submit, scheduler._get_run = submitter.submit, submitter.get_run
    scheduler._startup_reconciled = True
    scheduler._tick()
    assert runtime.read_handler.calls == 1
    assert runtime.write_handler.calls == 0
    assert runtime.authorization_calls == [("beichen", HardPermission.WORKSPACE_WRITE)]
    read_result = runtime.state.schedules.latest_occurrences([read.output["schedule_id"]])
    write_result = runtime.state.schedules.latest_occurrences([write.output["schedule_id"]])
    assert read_result[read.output["schedule_id"]].status == ScheduleOccurrenceStatus.COMPLETED
    assert write_result[write.output["schedule_id"]].status == ScheduleOccurrenceStatus.FAILED
    assert write_result[write.output["schedule_id"]].receipt["reason_code"] == "beichen_core_disabled"
    # A denied effect settles its occurrence and cannot block independent work.
    assert scheduler.health()["last_error"] is None
    another = create(runtime, context_for(runtime, "core"), script="test.plan.read", when=due)
    assert another.status == ToolExecutionStatus.SUCCEEDED
    scheduler._tick()
    assert runtime.read_handler.calls == 2


def test_each_frozen_occurrence_rechecks_the_live_target_permission(plan_runtime):
    runtime = plan_runtime
    due = utc_now() - timedelta(seconds=1)
    plan = create(runtime, context_for(runtime, "core"), "interval", script="test.plan.write", when=due)
    schedule_id = plan.output["schedule_id"]
    runtime.authorization_calls.clear()
    port = FreePlanScriptPort(
        runner=CapabilityFreePlanScriptRunner(registry=runtime.registry, executor=runtime.executor, persona_store=runtime.persona),
        authorizer=_CurrentBeichenScriptAuthorizer(runtime.authorize_beichen),
    )
    scheduler = ScheduleEventSource(runtime.state.schedules, config=SchedulerConfig(), script_runner=port)
    submitter = RecordingSubmitter()
    scheduler._submit, scheduler._get_run = submitter.submit, submitter.get_run
    scheduler._startup_reconciled = True
    runtime.repository.set_beichen_core_enabled(True)
    scheduler._tick()
    assert runtime.write_handler.calls == 1
    assert runtime.state.schedules.latest_occurrences([schedule_id])[schedule_id].status == ScheduleOccurrenceStatus.COMPLETED
    runtime.repository.set_beichen_core_enabled(False)
    saved = runtime.state.schedules.get(schedule_id)
    runtime.state.schedules.update(saved.model_copy(update={
        "next_fire_at": due + timedelta(microseconds=1), "revision": saved.revision + 1,
        "updated_at": utc_now(),
    }))
    scheduler._tick()
    assert runtime.write_handler.calls == 1
    assert runtime.authorization_calls == [("beichen", HardPermission.WORKSPACE_WRITE)] * 2
    assert runtime.state.schedules.latest_occurrences([schedule_id])[schedule_id].status == ScheduleOccurrenceStatus.FAILED


def test_scheduling_guide_and_tool_disclosure_share_the_real_authority_contract(plan_runtime):
    runtime = plan_runtime
    context = context_for(runtime, "core")
    definition = next(item for item in context.catalog_snapshot.capabilities if item.capability_id == "beichen.schedule.create")
    assert FREE_PLAN_REQUEST_AUTHORITY_PROMPT in definition.description
    guide = StandardGuidanceReader().read(BEICHEN_OPERATING_GUIDE_ID, "scheduling")
    text = str(guide)
    assert "planner" in text and "canonical_action_ref" in text
    assert "日常" in text and "默认关闭" in text
