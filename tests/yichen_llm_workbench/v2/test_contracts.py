from __future__ import annotations

import copy
import json
import math
from types import MappingProxyType
from typing import Annotated, ClassVar, Literal, Self

import pytest
from pydantic import Field, TypeAdapter, ValidationError, model_validator

from core.yichen_llm_workbench.v2.contracts import WorkbenchV2Contract

from core.yichen_llm_workbench.v2 import (
    AcceptanceContract,
    AgentExecutionOwner,
    AgentIdentity,
    AgentIdentityRef,
    AgentKind,
    AgentLogicalState,
    AgentNameCategory,
    AgentNameSnapshot,
    AgentSession,
    AgentSessionState,
    BudgetDecision,
    BudgetGrant,
    BudgetGrantKind,
    BudgetSummary,
    BudgetVector,
    CHILD_FRAMEWORK_USAGE_METHOD_V4,
    CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3,
    ChildAssignment,
    ChildContributionSummary,
    ChildDeliveryState,
    ChildResourceState,
    ChildResultRecord,
    ChildWorkDisposition,
    CleanupCompletion,
    CleanupContinuation,
    CleanupContinuationState,
    CleanupReceipt,
    CleanupReceiptDisposition,
    CleanupTarget,
    CleanupTargetKind,
    ConsultationDeadlinePolicy,
    ConsultationReply,
    ConsultationRequest,
    ContinuationProposal,
    DisplayLanguage,
    ErrorEnvelope,
    FinalLedgerErrorSummary,
    FinalLedgerRecord,
    FinalMainAgentSnapshot,
    InternalBeichenOriginEnvelope,
    MainAgent,
    NameLease,
    NameLeaseKind,
    NameLeaseReleaseReason,
    NameLeaseState,
    OwnerRef,
    ParentReviewDisposition,
    ParallelPlanGroup,
    PlanAcceptanceCoverage,
    PlanEvidenceRequirement,
    PlanItem,
    PlanItemState,
    PlanRevision,
    PlanUnknown,
    ProposalFailureClass,
    Step,
    StepOutcome,
    StepState,
    TaskExecution,
    TaskCancelDisposition,
    TaskCancelResponse,
    TaskGetResponse,
    TaskLifecycleState,
    TaskListResponse,
    TaskLookupDisposition,
    TaskOriginEnvelope,
    TaskOriginKind,
    TaskPhase,
    TaskSubmitRequest,
    TaskSubmitDisposition,
    TaskSubmitResponse,
    TerminalDisposition,
    TitleSourcePolicySnapshot,
    ToolAttempt,
    ToolAttemptState,
    ToolEffectSummary,
    ToolExecutionDisposition,
    ToolResultEnvelope,
    canonical_json_bytes,
    canonical_sha256,
    split_agent_id,
    validate_child_terminal_measurement,
    validate_english_name_key,
    validate_hlc_wire,
)
from core.yichen_llm_workbench.v2.measurements import (
    FRAMEWORK_BUDGET_DIMENSIONS,
    MeasuredBudgetVector,
    PROVIDER_OBSERVATION_DIMENSIONS,
)


SHA = "a" * 64
AUTHORITY = "person-01/workbench"
MAIN_HLC = "20260824T071530123456Z-000042"
CHILD_HLC = "20260824T071530123457Z-000000"


def _wire_validate(model_type, payload: dict[str, object]):
    return model_type.model_validate_json(
        json.dumps(payload, ensure_ascii=False, separators=(",", ":"))
    )


def _main_identity() -> AgentIdentity:
    return AgentIdentity(
        agent_authority_namespace=AUTHORITY,
        agent_id=f"bootes@{MAIN_HLC}",
        agent_kind=AgentKind.MAIN,
        english_name_key="bootes",
        durable_hlc_time=MAIN_HLC,
    )


def _child_identity() -> AgentIdentity:
    return AgentIdentity(
        agent_authority_namespace=AUTHORITY,
        agent_id=f"sirius@{CHILD_HLC}",
        agent_kind=AgentKind.CHILD,
        english_name_key="sirius",
        durable_hlc_time=CHILD_HLC,
    )


def _main_name() -> AgentNameSnapshot:
    return AgentNameSnapshot(
        name_ref="constellation:bootes",
        english_name_key="bootes",
        zh_cn="牧夫座",
        en="Boötes",
        category=AgentNameCategory.CONSTELLATION,
        source_authority="iau|cn-astronomy-authority",
        source_version="2026.1",
        catalog_revision="catalog-17",
    )


def _child_name() -> AgentNameSnapshot:
    return AgentNameSnapshot(
        name_ref="star:sirius",
        english_name_key="sirius",
        zh_cn="天狼星",
        en="Sirius",
        category=AgentNameCategory.STAR,
        source_authority="iau",
        source_version="2026.1",
        catalog_revision="catalog-17",
    )


def _main_lease(*, released: bool = False) -> NameLease:
    payload = {
        "lease_id": "name-lease-main-1",
        "lease_kind": NameLeaseKind.MAIN,
        "agent": _main_identity().as_ref(),
        "name_snapshot": _main_name(),
        "task_execution_id": "task-1",
        "state": NameLeaseState.RELEASED if released else NameLeaseState.RESERVED,
        "reserved_at_unix_ms": 0,
        "reserved_sequence": 0,
    }
    if released:
        payload.update(
            {
                "released_at_unix_ms": 2,
                "released_sequence": 2,
                "release_reason": NameLeaseReleaseReason.FINAL_LEDGER_CLEANUP_COMPLETE,
            }
        )
    return NameLease.model_validate(payload)


def _child_lease(*, released: bool = False) -> NameLease:
    payload = {
        "lease_id": "name-lease-child-1",
        "lease_kind": NameLeaseKind.CHILD,
        "agent": _child_identity().as_ref(),
        "name_snapshot": _child_name(),
        "task_execution_id": "task-1",
        "parent_main_agent": _main_identity().as_ref(),
        "assignment_id": "assignment-1",
        "state": NameLeaseState.RELEASED if released else NameLeaseState.RESERVED,
        "reserved_at_unix_ms": 1,
        "reserved_sequence": 2,
    }
    if released:
        payload.update(
            {
                "released_at_unix_ms": 20,
                "released_sequence": 20,
                "release_reason": NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED,
            }
        )
    return NameLease.model_validate(payload)


def _title() -> TitleSourcePolicySnapshot:
    return TitleSourcePolicySnapshot(
        task_port_ref="port:direct-user",
        title_source_policy_ref="title-policy:direct-user",
        title_policy_version="3",
        canonicalizer_version="2",
        title_source_sha256=canonical_sha256({"public_goal": "核对合同。然后给出结论。"}),
        title_excerpt="核对合同。然后给出结论。",
        placeholder_used=False,
    )


def _acceptance() -> AcceptanceContract:
    return AcceptanceContract(
        summary="完成已注册任务的验收。",
        criteria=("输出满足已注册 schema。", "保留证据引用。"),
    )


def _owner() -> OwnerRef:
    return OwnerRef(owner_namespace=AUTHORITY, owner_id="owner-1")


def _origin(
    kind: TaskOriginKind = TaskOriginKind.WORKBENCH_USER,
    *,
    consultation: bool = False,
) -> TaskOriginEnvelope:
    return TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=kind,
        owner=_owner(),
        caller_ref="caller-1",
        authenticated=True,
        authentication_context_ref="auth-1",
        beichen_consultation_allowed=consultation,
    )


def _main_owner() -> AgentExecutionOwner:
    return AgentExecutionOwner(
        task_execution_id="task-1",
        identity=_main_identity(),
    )


def _submit_payload() -> dict[str, object]:
    return {
        "schema_version": "2.0",
        "operation": "llm.task.submit",
        "caller_idempotency_key": "caller-key-1",
        "external_task_ref": "external-task-1",
        "task_port_ref": "port:direct-user",
        "goal": "完成一次有限任务。",
        "acceptance_contract": _acceptance().model_dump(mode="json"),
        "context": {"public": "context"},
        "business_input": {"record_ref": "business-1"},
    }


def _queued_task() -> TaskExecution:
    return TaskExecution(
        schema_version="2.0",
        execution_id="task-1",
        caller_idempotency_key="caller-key-1",
        task_port_ref="port:direct-user",
        owner=_owner(),
        origin=_origin(),
        agent_authority_namespace=AUTHORITY,
        main_agent_identity=_main_identity(),
        admission_task_settings_sha256=canonical_sha256({"settings": "test"}),
        goal="完成一次有限任务。",
        acceptance_contract=_acceptance(),
        lifecycle_state=TaskLifecycleState.QUEUED,
        phase=TaskPhase.INITIALIZING,
        generation=0,
        ledger_sequence=1,
        created_at_unix_ms=1,
        updated_at_unix_ms=1,
    )


def test_hlc_and_agent_key_are_strict_canonical_wire() -> None:
    assert len(MAIN_HLC) == 29
    assert validate_hlc_wire(MAIN_HLC) == MAIN_HLC
    assert validate_english_name_key("alpha-centauri") == "alpha-centauri"
    assert split_agent_id(f"bootes@{MAIN_HLC}") == ("bootes", MAIN_HLC)
    assert _main_identity().agent_id == f"bootes@{MAIN_HLC}"

    invalid_hlc = (
        "20260230T071530123456Z-000042",
        "20260824T071530123456z-000042",
        "20260824T071530123456Z-42",
        "20260824T071530123456Z-1000000",
    )
    for value in invalid_hlc:
        with pytest.raises(ValueError):
            validate_hlc_wire(value)

    for value in ("Bootes", "alpha--centauri", "alpha_1", "牧夫座", "a" * 129):
        with pytest.raises(ValueError):
            validate_english_name_key(value)

    bad = _main_identity().model_dump(mode="json")
    bad["agent_id"] = f"orion@{MAIN_HLC}"
    with pytest.raises(ValidationError):
        _wire_validate(AgentIdentity, bad)


def test_bilingual_name_and_title_are_frozen_snapshots_not_derived_values() -> None:
    name = _main_name()
    assert DisplayLanguage.ZH_CN.value == "zh-CN"
    assert name.source_authority == "iau|cn-astronomy-authority"
    assert name.display_name() == "牧夫座"
    assert name.display_name(DisplayLanguage.EN) == "Boötes"
    assert name.english_name_key == "bootes"

    main = MainAgent(
        schema_version="2.0",
        task_execution_id="task-1",
        task_port_ref="port:direct-user",
        identity=_main_identity(),
        name_lease=_main_lease(),
        title_snapshot=_title(),
        state=AgentLogicalState.READY,
        current_generation=0,
        created_at_unix_ms=1,
        updated_at_unix_ms=1,
    )
    assert main.display_title() == "牧夫座：核对合同。然后给出结论。"
    assert main.display_title(DisplayLanguage.EN) == "Boötes：核对合同。然后给出结论。"
    assert main.title_snapshot.title_excerpt == "核对合同。然后给出结论。"
    assert "title_source_text" not in main.model_dump(mode="json")["title_snapshot"]

    released_name = main.model_dump(mode="json")
    released_name["name_lease"] = _main_lease(released=True).model_dump(mode="json")
    with pytest.raises(ValidationError):
        _wire_validate(MainAgent, released_name)

    title_payload = _title().model_dump(mode="json")
    title_payload["title_source_text"] = "受保护原文"
    with pytest.raises(ValidationError):
        _wire_validate(TitleSourcePolicySnapshot, title_payload)


@pytest.mark.parametrize(
    ("forbidden_field", "value"),
    (
        ("channel_id", "channel-1"),
        ("model_id", "model-1"),
        ("provider_id", "provider-1"),
        ("model_option_ref", "model-option-1"),
        ("budget", {"wall_time_ms": 1}),
        ("tool_budget", 64),
        ("tools", [{"name": "web.search"}]),
        ("tool_packages", [{"path": "package"}]),
        ("child", {"count": 3}),
        ("profile", "profile-1"),
        ("cookie", "secret"),
        ("agent_authority_namespace", AUTHORITY),
        ("agent_id", f"bootes@{MAIN_HLC}"),
        ("agent_name", "牧夫座"),
        ("title", "caller title"),
        ("title_source_policy", "caller-policy"),
        ("is_public", True),
        ("display_language", "en"),
        ("max_concurrent", 5),
        ("retry_count", 3),
    ),
)
def test_external_task_submit_rejects_runtime_and_identity_control(
    forbidden_field: str,
    value: object,
) -> None:
    payload = _submit_payload()
    payload[forbidden_field] = value
    with pytest.raises(ValidationError):
        _wire_validate(TaskSubmitRequest, payload)


def test_external_task_submit_accepts_only_registered_port_business_shape() -> None:
    request = _wire_validate(TaskSubmitRequest, _submit_payload())
    assert request.operation == "llm.task.submit"
    assert request.schema_version == "2.0"
    assert request.task_port_ref == "port:direct-user"

    payload = _submit_payload()
    payload["unexpected"] = True
    with pytest.raises(ValidationError):
        _wire_validate(TaskSubmitRequest, payload)

    missing_version = _submit_payload()
    missing_version.pop("schema_version")
    with pytest.raises(ValidationError):
        _wire_validate(TaskSubmitRequest, missing_version)


@pytest.mark.parametrize("separator", ("\n", "\n\n", "\r\n", "\t"))
def test_task_goal_formatting_survives_internal_json_roundtrip(separator: str) -> None:
    goal = f"Produce the result.{separator}Preserve its evidence."
    payload = {**_submit_payload(), "goal": goal}
    request = _wire_validate(TaskSubmitRequest, payload)
    restored_request = TaskSubmitRequest.model_validate_json(canonical_json_bytes(request))
    task_payload = {
        **_queued_task().model_dump(mode="json"),
        "goal": restored_request.goal,
    }
    task = _wire_validate(TaskExecution, task_payload)
    restored_task = TaskExecution.model_validate_json(canonical_json_bytes(task))
    assert request.goal == restored_request.goal == task.goal == restored_task.goal == goal


@pytest.mark.parametrize(
    "goal",
    (
        "", " \t\r\n", " leading", "trailing\n",
        "a\x00b", "a\x1fb", "a\x7fb", "a\x85b", "a\x9fb",
    ),
)
def test_task_goal_rejects_blank_untrimmed_and_unsafe_controls(goal: str) -> None:
    with pytest.raises(ValidationError):
        _wire_validate(TaskSubmitRequest, {**_submit_payload(), "goal": goal})
    with pytest.raises(ValidationError):
        _wire_validate(
            TaskExecution, {**_queued_task().model_dump(mode="json"), "goal": goal}
        )


@pytest.mark.parametrize("field_name", ("caller_idempotency_key", "task_port_ref"))
def test_task_goal_formatting_does_not_relax_internal_identifiers(field_name: str) -> None:
    with pytest.raises(ValidationError):
        _wire_validate(TaskSubmitRequest, {**_submit_payload(), field_name: "first\nsecond"})
    with pytest.raises(ValidationError):
        _wire_validate(
            TaskExecution,
            {**_queued_task().model_dump(mode="json"), field_name: "first\nsecond"},
        )


def test_contracts_are_strict_and_copy_finite_json_at_validation() -> None:
    source_context = {"nested": {"value": 1.5, "items": [1, 2]}}
    source_business_input = {"record": {"status": "ready"}}
    request = TaskSubmitRequest(
        schema_version="2.0",
        operation="llm.task.submit",
        caller_idempotency_key="copy-test",
        task_port_ref="port:direct-user",
        goal="验证输入隔离。",
        acceptance_contract=_acceptance(),
        context=source_context,
        business_input=source_business_input,
    )
    source_context["nested"]["value"] = 9.5
    source_business_input["record"]["status"] = "mutated"
    assert request.context == {"nested": {"value": 1.5, "items": [1, 2]}}
    assert request.business_input == {"record": {"status": "ready"}}
    frozen_digest = canonical_sha256(request)

    with pytest.raises(TypeError):
        request.context["nested"]["value"] = 7.5
    with pytest.raises(AttributeError):
        request.context["nested"]["items"].append(3)
    with pytest.raises(TypeError):
        request.business_input["record"]["status"] = "changed"
    with pytest.raises(TypeError):
        dict.__setitem__(request.context, "injected", True)
    with pytest.raises(TypeError):
        list.append(request.context["nested"]["items"], 3)
    assert canonical_sha256(request) == frozen_digest

    restored_request = TaskSubmitRequest.model_validate_json(canonical_json_bytes(request))
    assert restored_request == request
    assert canonical_sha256(restored_request) == frozen_digest
    with pytest.raises(TypeError):
        list.append(restored_request.context["nested"]["items"], 4)

    error = ErrorEnvelope(
        code="bounded_error",
        message="只保留受限诊断。",
        retryable=False,
        details={"nested": {"items": ["one"]}},
    )
    with pytest.raises(TypeError):
        list.append(error.details["nested"]["items"], "two")

    with pytest.raises(ValidationError):
        TaskSubmitRequest(
            schema_version="2.0",
            operation="llm.task.submit",
            caller_idempotency_key="nan-test",
            task_port_ref="port:direct-user",
            goal="拒绝非有限数。",
            acceptance_contract=_acceptance(),
            context={"invalid": math.nan},
        )

    with pytest.raises(ValidationError):
        TaskOriginEnvelope(
            envelope_kind="trusted_task_origin",
            origin_kind=TaskOriginKind.BEICHEN,
            owner=_owner(),
            caller_ref="caller-1",
            authenticated=1,
            authentication_context_ref="auth-1",
            beichen_consultation_allowed=True,
        )

    with pytest.raises(ValidationError):
        request.model_copy(update={"context": {"invalid": math.inf}})
    with pytest.raises(ValidationError):
        _origin(TaskOriginKind.BEICHEN, consultation=True).model_copy(
            update={"authenticated": 1}
        )
    with pytest.raises(ValidationError):
        _main_identity().model_copy(update={"agent_id": f"orion@{MAIN_HLC}"})


def test_readonly_json_mapping_uses_proxy_index_and_preserves_mapping_semantics() -> None:
    context = {"z": {"items": [2, 3]}, "a": 1}
    payload = _submit_payload()
    payload["context"] = context
    request = TaskSubmitRequest.model_validate_json(json.dumps(payload))
    mapping = request.context

    assert isinstance(mapping._mapping, MappingProxyType)
    with pytest.raises(TypeError):
        mapping._mapping["z"] = {}
    with pytest.raises(TypeError):
        mapping["new"] = "value"

    assert mapping["z"] == {"items": [2, 3]}
    assert list(mapping) == list(context)
    assert type(mapping.items()) is type(mapping._mapping.items())
    assert type(mapping.values()) is type(mapping._mapping.values())
    assert list(mapping.items()) == list(context.items())
    assert list(mapping.values()) == list(context.values())
    assert mapping == context
    assert context == mapping
    assert dict(mapping) == context
    assert copy.copy(mapping) is mapping
    assert copy.deepcopy(mapping) is mapping
    assert canonical_json_bytes(mapping) == b'{"a":1,"z":{"items":[2,3]}}'


def test_task_port_responses_close_admission_lookup_list_and_cancel() -> None:
    admitted = TaskSubmitResponse(
        schema_version="2.0",
        operation="llm.task.submit.result",
        caller_idempotency_key="caller-key-1",
        task_port_ref="port:direct-user",
        disposition=TaskSubmitDisposition.ADMITTED,
        admitted=True,
        idempotency_key_bound=True,
        retryable=False,
        retry_after_unix_ms=None,
        execution_id="task-1",
        main_agent_identity=_main_identity(),
        main_name_snapshot=_main_name(),
        title_snapshot=_title(),
        error=None,
    )
    assert admitted.idempotency_key_bound is True

    exhausted = TaskSubmitResponse(
        schema_version="2.0",
        operation="llm.task.submit.result",
        caller_idempotency_key="caller-key-2",
        task_port_ref="port:direct-user",
        disposition=TaskSubmitDisposition.AGENT_NAME_POOL_EXHAUSTED,
        admitted=False,
        idempotency_key_bound=False,
        retryable=True,
        retry_after_unix_ms=10_000,
        execution_id=None,
        main_agent_identity=None,
        main_name_snapshot=None,
        title_snapshot=None,
        error=ErrorEnvelope(
            code="agent_name_pool_exhausted",
            message="当前名称池没有可租用名称。",
            retryable=True,
        ),
    )
    assert exhausted.execution_id is None

    active = _queued_task()
    lookup = TaskGetResponse(
        schema_version="2.0",
        operation="llm.task.get.result",
        execution_id=active.execution_id,
        disposition=TaskLookupDisposition.ACTIVE,
        active_task=active,
        final_record=None,
        error=None,
    )
    listed = TaskListResponse(
        schema_version="2.0",
        operation="llm.task.list.result",
        active_tasks=(active,),
        final_records=(),
        next_cursor=None,
    )
    cancelled = TaskCancelResponse(
        schema_version="2.0",
        operation="llm.task.cancel.result",
        caller_idempotency_key="cancel-key-1",
        execution_id=active.execution_id,
        disposition=TaskCancelDisposition.CANCELLING,
        idempotency_key_bound=True,
        lifecycle_state=TaskLifecycleState.CANCELLING,
        final_record_id=None,
        error=None,
    )
    assert lookup.active_task == active
    assert listed.active_tasks == (active,)
    assert cancelled.lifecycle_state is TaskLifecycleState.CANCELLING


def test_task_lifecycle_enforces_owner_identity_terminal_and_waiting_invariants() -> None:
    assert {phase.value for phase in TaskPhase} == {
        "initializing",
        "planning",
        "executing",
        "reviewing",
        "reconciling",
    }
    base = {
        "schema_version": "2.0",
        "execution_id": "task-1",
        "caller_idempotency_key": "caller-key-1",
        "task_port_ref": "port:direct-user",
        "owner": _owner(),
        "origin": _origin(),
        "agent_authority_namespace": AUTHORITY,
        "main_agent_identity": _main_identity(),
        "admission_task_settings_sha256": canonical_sha256({"settings": "test"}),
        "goal": "完成一次有限任务。",
        "acceptance_contract": _acceptance(),
        "lifecycle_state": TaskLifecycleState.QUEUED,
        "phase": TaskPhase.INITIALIZING,
        "generation": 0,
        "ledger_sequence": 1,
        "created_at_unix_ms": 1,
        "updated_at_unix_ms": 1,
    }
    queued = TaskExecution.model_validate(base)
    assert queued.terminal_disposition is None
    missing_admission_settings = dict(base)
    del missing_admission_settings["admission_task_settings_sha256"]
    with pytest.raises(ValidationError):
        TaskExecution.model_validate(missing_admission_settings)
    requeued = queued.model_copy(
        update={"generation": 4, "updated_at_unix_ms": 2}
    )
    assert requeued.lifecycle_state is TaskLifecycleState.QUEUED
    assert requeued.generation == 4

    queued_before_activation_cancel = queued.model_copy(
        update={
            "lifecycle_state": TaskLifecycleState.CANCELLING,
            "phase": TaskPhase.RECONCILING,
            "updated_at_unix_ms": 2,
        }
    )
    assert queued_before_activation_cancel.generation == 0

    never_activated_terminal = queued.model_copy(
        update={
            "lifecycle_state": TaskLifecycleState.TERMINAL,
            "terminal_disposition": TerminalDisposition.CANCELLED,
            "final_ledger_record_id": "final-before-activation",
            "phase": TaskPhase.RECONCILING,
            "updated_at_unix_ms": 3,
        }
    )
    assert never_activated_terminal.generation == 0

    with pytest.raises(ValidationError):
        queued.model_copy(
            update={
                "lifecycle_state": TaskLifecycleState.ACTIVE,
                "phase": TaskPhase.PLANNING,
            }
        )

    legacy_intake = queued.model_dump(mode="json")
    legacy_intake["phase"] = "intake"
    with pytest.raises(ValidationError):
        _wire_validate(TaskExecution, legacy_intake)

    waiting = dict(base)
    waiting.update(
        {
            "origin": _origin(TaskOriginKind.BEICHEN, consultation=True),
            "lifecycle_state": TaskLifecycleState.WAITING_FOR_BEICHEN,
            "phase": TaskPhase.RECONCILING,
            "generation": 4,
            "open_consultation_request_id": "consultation-1",
        }
    )
    assert TaskExecution.model_validate(waiting).generation == 4

    ordinary_wait = dict(waiting)
    ordinary_wait["origin"] = _origin()
    with pytest.raises(ValidationError):
        TaskExecution.model_validate(ordinary_wait)

    terminal = dict(base)
    terminal.update(
        {
            "lifecycle_state": TaskLifecycleState.TERMINAL,
            "phase": TaskPhase.RECONCILING,
            "generation": 4,
            "terminal_disposition": TerminalDisposition.COMPLETED,
        }
    )
    with pytest.raises(ValidationError):
        TaskExecution.model_validate(terminal)

    wrong_owner = dict(base)
    wrong_owner["owner"] = OwnerRef(owner_namespace=AUTHORITY, owner_id="other")
    with pytest.raises(ValidationError):
        TaskExecution.model_validate(wrong_owner)


def test_agent_session_owner_and_generation_are_fenced() -> None:
    with pytest.raises(ValidationError):
        MainAgent(
            schema_version="2.0",
            task_execution_id="task-1",
            task_port_ref="port:direct-user",
            identity=_main_identity(),
            name_lease=_main_lease(),
            title_snapshot=_title(),
            state=AgentLogicalState.FINALIZING,
            current_session_id="session-1",
            current_generation=0,
            created_at_unix_ms=1,
            updated_at_unix_ms=2,
        )

    child_owner_payload = {
        "task_execution_id": "task-1",
        "identity": _child_identity(),
    }
    with pytest.raises(ValidationError):
        AgentExecutionOwner.model_validate(child_owner_payload)

    session = AgentSession(
        schema_version="2.0",
        session_id="session-1",
        owner=_main_owner(),
        generation=2,
        lease_id="session-lease-1",
        lease_generation=2,
        lease_owner_ref="runtime-1",
        lease_deadline_unix_ms=10_000,
        state=AgentSessionState.RUNNING,
        last_committed_sequence=5,
        created_at_unix_ms=1,
    )
    assert session.generation == session.lease_generation

    bad = session.model_dump(mode="json")
    bad["lease_generation"] = 3
    with pytest.raises(ValidationError):
        _wire_validate(AgentSession, bad)

    partial_lease = session.model_dump(mode="json")
    partial_lease["lease_owner_ref"] = None
    with pytest.raises(ValidationError):
        _wire_validate(AgentSession, partial_lease)

    premature_loss = session.model_dump(mode="json")
    premature_loss["state"] = AgentSessionState.LOST
    premature_loss["ended_at_unix_ms"] = 9_999
    with pytest.raises(ValidationError):
        _wire_validate(AgentSession, premature_loss)


def test_plan_and_continuation_are_main_proposals_not_hard_envelope_mutations() -> None:
    plan = PlanRevision(
        schema_version="2.0",
        plan_revision_id="plan-1",
        task_execution_id="task-1",
        proposed_by=_main_owner(),
        generation_fence=2,
        committed_by_controller=True,
        revision=1,
        reason="根据目标建立首个可执行计划。",
        goal_sha256=canonical_sha256("完成一次有限任务。"),
        acceptance_contract_sha256=canonical_sha256(_acceptance()),
        items=(
            PlanItem(
                item_id="item-1",
                objective="收集受信合同证据。",
                acceptance_criteria=("证据引用可追溯。",),
                state=PlanItemState.READY,
                delegation_candidate=False,
            ),
            PlanItem(
                item_id="item-2",
                objective="根据证据完成验收。",
                acceptance_criteria=("全部验收项闭合。",),
                depends_on=("item-1",),
                state=PlanItemState.CANDIDATE,
                delegation_candidate=True,
            ),
            PlanItem(
                item_id="item-3",
                objective="并行核对输出格式边界。",
                acceptance_criteria=("格式约束已验证。",),
                state=PlanItemState.READY,
                delegation_candidate=False,
            ),
        ),
        goal_coverage_item_ids=("item-1", "item-2", "item-3"),
        acceptance_coverage=(
            PlanAcceptanceCoverage(
                acceptance_criterion_sha256=canonical_sha256(_acceptance().criteria[0]),
                plan_item_ids=("item-1", "item-2"),
                evidence_requirement_ids=("evidence-1",),
            ),
            PlanAcceptanceCoverage(
                acceptance_criterion_sha256=canonical_sha256(_acceptance().criteria[1]),
                plan_item_ids=("item-1",),
                evidence_requirement_ids=("evidence-1",),
            ),
        ),
        unknowns=(
            PlanUnknown(
                unknown_id="unknown-1",
                description="现有证据是否覆盖全部验收边界。",
                related_plan_item_ids=("item-2",),
                blocking=False,
            ),
        ),
        evidence_requirements=(
            PlanEvidenceRequirement(
                requirement_id="evidence-1",
                description="保留可追溯的合同证据。",
                required_for_plan_item_ids=("item-1",),
                minimum_independent_sources=1,
            ),
        ),
        parallel_groups=(
            ParallelPlanGroup(
                group_id="parallel-1",
                plan_item_ids=("item-1", "item-3"),
            ),
        ),
        child_candidate_item_ids=("item-2",),
        stop_conditions=("全部验收条件已覆盖且未知项已收束。",),
        committed_sequence=3,
        committed_at_unix_ms=3,
    )
    assert plan.committed_by_controller is True
    active_task = _queued_task().model_copy(
        update={
            "lifecycle_state": TaskLifecycleState.ACTIVE,
            "phase": TaskPhase.PLANNING,
            "generation": 2,
            "updated_at_unix_ms": 2,
        }
    )
    assert plan.validate_for_commit(task_execution=active_task) is plan

    stale_plan = plan.model_copy(update={"generation_fence": 1})
    assert stale_plan.generation_fence == 1
    with pytest.raises(ValueError):
        stale_plan.validate_for_commit(task_execution=active_task)

    advanced_plan_head = active_task.model_copy(
        update={"current_plan_revision_id": "plan-previous"}
    )
    with pytest.raises(ValueError):
        plan.validate_for_commit(task_execution=advanced_plan_head)

    proposal = ContinuationProposal(
        schema_version="2.0",
        proposal_id="proposal-1",
        task_execution_id="task-1",
        proposed_by=_main_owner(),
        generation=2,
        plan_revision_id=plan.plan_revision_id,
        completed_plan_item_ids=("item-1",),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("完成剩余验收。",),
        requested_tranche=BudgetVector(wall_time_ms=2_000, active_time_ms=5_000),
        stop_conditions=("验收项全部闭合后停止。",),
        submitted_at_unix_ms=10,
    )
    assert proposal.proposed_by.identity.agent_kind is AgentKind.MAIN
    no_renewal = ContinuationProposal.model_validate(
        {
            **proposal.model_dump(),
            "proposal_id": "proposal-no-renewal",
            "requested_tranche": BudgetVector(),
        }
    )
    assert no_renewal.requested_tranche.is_zero()

    forbidden = proposal.model_dump(mode="json")
    forbidden["hard_envelope"] = {"wall_time_ms": 999_999_999}
    with pytest.raises(ValidationError):
        _wire_validate(ContinuationProposal, forbidden)

    grant = BudgetGrant(
        schema_version="2.0",
        grant_id="grant-2",
        task_execution_id="task-1",
        grantee=_main_owner(),
        grant_kind=BudgetGrantKind.CONTINUATION,
        decision=BudgetDecision.REDUCED,
        source_proposal_id=proposal.proposal_id,
        hard_envelope_sha256=SHA,
        granted_tranche=BudgetVector(wall_time_ms=1_000, active_time_ms=2_500),
        root_remaining_after=BudgetVector(wall_time_ms=4_000, active_time_ms=10_000),
        decision_reason="在 root envelope 内缩减批准。",
        settings_revision=2,
        committed_sequence=11,
        committed_at_unix_ms=11,
        committed_by_controller=True,
    )
    assert grant.committed_by_controller is True


def test_step_and_tool_attempt_freeze_and_close_the_same_attempt() -> None:
    step = Step(
        schema_version="2.0",
        step_id="step-1",
        owner=_main_owner(),
        session_id="session-1",
        generation=2,
        sequence=12,
        state=StepState.CLOSED,
        phase=TaskPhase.EXECUTING,
        plan_revision_id="plan-1",
        model_option_ref="model-option-main",
        settings_revision=2,
        private_route_fingerprint=SHA,
        reasoning_option_ref="reasoning:high",
        context_revision=3,
        compaction_revision=1,
        tool_catalog_sha256=SHA,
        capability_envelope_sha256=SHA,
        budget_grant_id="grant-2",
        outcome=StepOutcome.COMPLETED,
        created_at_unix_ms=12,
        closed_at_unix_ms=15,
    )
    result = ToolResultEnvelope(
        tool_attempt_id="tool-attempt-1",
        attempt_state=ToolAttemptState.SUCCEEDED,
        disposition=ToolExecutionDisposition.EXECUTED_NO_EFFECT,
        requested=True,
        executed=True,
        effect=False,
        effect_ref=None,
        outcome_known=True,
        idempotency_key="tool-idempotency-1",
        retryable=False,
        retry_after_unix_ms=None,
        measured_cost=BudgetVector(tool_cost_units=1),
        receipt_ref=None,
        ledger_projection={"disposition": "no_change", "metrics": {"count": 1}},
        model_projection={
            "summary": "No business change was required.",
            "sections": [{"name": "result"}],
        },
        error=None,
    )
    attempt = ToolAttempt(
        schema_version="2.0",
        tool_attempt_id=result.tool_attempt_id,
        step_id=step.step_id,
        owner=_main_owner(),
        generation=2,
        sequence=13,
        call_id="call-1",
        idempotency_key="tool-idempotency-1",
        tool_descriptor_ref="tool:web-open",
        tool_catalog_sha256=SHA,
        arguments_sha256=SHA,
        state=ToolAttemptState.SUCCEEDED,
        result=result,
        requested_at_unix_ms=13,
        closed_at_unix_ms=14,
    )
    assert attempt.result is not None
    assert attempt.result.disposition is ToolExecutionDisposition.EXECUTED_NO_EFFECT
    with pytest.raises(TypeError):
        result.ledger_projection["metrics"]["count"] = 2
    with pytest.raises(TypeError):
        list.append(result.model_projection["sections"], {"name": "mutated"})

    effect_summary = ToolEffectSummary(
        tool_attempt_id=result.tool_attempt_id,
        owner=_main_owner(),
        state=result.attempt_state,
        disposition=result.disposition,
        requested=True,
        executed=True,
        effect=False,
        effect_ref=None,
        outcome_known=True,
        idempotency_key=result.idempotency_key,
        retryable=False,
        retry_after_unix_ms=None,
        measured_cost=result.measured_cost,
        receipt_ref=None,
    )
    assert effect_summary.owner.identity.agent_kind is AgentKind.MAIN

    impossible_success = effect_summary.model_dump(mode="json")
    impossible_success["disposition"] = ToolExecutionDisposition.NOT_EXECUTED
    impossible_success["executed"] = False
    with pytest.raises(ValidationError):
        _wire_validate(ToolEffectSummary, impossible_success)

    mismatch = attempt.model_dump(mode="json")
    mismatch["state"] = ToolAttemptState.FAILED
    with pytest.raises(ValidationError):
        _wire_validate(ToolAttempt, mismatch)


def test_v4_child_terminal_contracts_require_unreported_provider_usage() -> None:
    framework_values = {
        dimension: (3 if dimension == "database_write_bytes" else 0)
        for dimension in FRAMEWORK_BUDGET_DIMENSIONS
    }
    valid = MeasuredBudgetVector.from_framework_usage(
        **framework_values,
    )
    validate_child_terminal_measurement(
        measured_usage=valid,
        measurement_method_ref=CHILD_FRAMEWORK_USAGE_METHOD_V4,
    )
    assert valid.unknown_dimensions() == ()
    assert not set(valid.model_fields_set) & set(PROVIDER_OBSERVATION_DIMENSIONS)
    assert not set(valid.model_dump(mode="json")) & set(PROVIDER_OBSERVATION_DIMENSIONS)

    for dimension in PROVIDER_OBSERVATION_DIMENSIONS:
        provider_reported = MeasuredBudgetVector.from_provider_observation(
            physically_started=True,
            **framework_values,
            **{dimension: 1},
        )
        with pytest.raises(
            ValueError,
            match="provider observations to remain omitted",
        ):
            validate_child_terminal_measurement(
                measured_usage=provider_reported,
                measurement_method_ref=CHILD_FRAMEWORK_USAGE_METHOD_V4,
            )

        provider_unreported = MeasuredBudgetVector.from_provider_observation(
            physically_started=True,
            **framework_values,
        )
        with pytest.raises(
            ValueError,
            match="provider observations to remain omitted",
        ):
            validate_child_terminal_measurement(
                measured_usage=provider_unreported,
                measurement_method_ref=CHILD_FRAMEWORK_USAGE_METHOD_V4,
            )

    # V3 remains readable for historical durable records, including provider
    # observations that V4 must not use as lifecycle facts.
    legacy = MeasuredBudgetVector.known_zero(input_tokens=1, total_tokens=1)
    validate_child_terminal_measurement(
        measured_usage=legacy,
        measurement_method_ref=CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3,
    )


def test_child_assignment_uses_three_axes_and_durable_result_before_release() -> None:
    result = ChildResultRecord(
        schema_version="2.0",
        child_result_record_id="child-result-1",
        assignment_id="assignment-1",
        task_execution_id="task-1",
        parent_main_agent=_main_identity().as_ref(),
        child_identity=_child_identity(),
        child_name_snapshot=_child_name(),
        terminal_disposition=ChildWorkDisposition.COMPLETED,
        report_missing=False,
        conclusion_summary="子任务已经完成并提交结构化结论。",
        parent_plan_recommendations=("继续执行主计划第二项。",),
        budget_consumed=BudgetVector(wall_time_ms=500),
        budget_refunded=BudgetVector(wall_time_ms=100),
        resource_state=ChildResourceState.RELEASED,
        committed_sequence=18,
        committed_at_unix_ms=18,
        committed_by_controller=True,
    )
    assignment = ChildAssignment(
        schema_version="2.0",
        created_by_controller=True,
        assignment_id=result.assignment_id,
        task_execution_id="task-1",
        parent_main_agent=_main_identity(),
        child_identity=_child_identity(),
        child_name_lease=_child_lease(released=True),
        delegated_objective="独立核对一个明确合同子项。",
        completion_contract=_acceptance(),
        capability_subset_sha256=SHA,
        budget_grant_id="child-grant-1",
        model_option_ref="model-option-child",
        model_selection_reason="该逻辑模型满足受限子任务能力。",
        private_route_fingerprint=SHA,
        work_disposition=ChildWorkDisposition.COMPLETED,
        delivery_state=ChildDeliveryState.CONSUMED,
        resource_state=ChildResourceState.RELEASED,
        current_generation=1,
        current_session_id=None,
        child_result_record_id=result.child_result_record_id,
        report_missing=False,
        parent_review=ParentReviewDisposition.ACCEPTED,
        created_at_unix_ms=2,
        updated_at_unix_ms=20,
    )
    assert assignment.delivery_state is ChildDeliveryState.CONSUMED
    assert assignment.resource_state is ChildResourceState.RELEASED
    assert assignment.child_name_lease.state is NameLeaseState.RELEASED
    assert result.validate_against_assignment(assignment=assignment) is result

    with pytest.raises(ValueError):
        result.model_copy(update={"task_execution_id": "task-other"}).validate_against_assignment(
            assignment=assignment
        )

    other_parent = AgentIdentityRef(
        agent_authority_namespace=AUTHORITY,
        agent_id=f"orion@{MAIN_HLC}",
    )
    with pytest.raises(ValueError):
        result.model_copy(update={"parent_main_agent": other_parent}).validate_against_assignment(
            assignment=assignment
        )

    other_child = AgentIdentity(
        agent_authority_namespace=AUTHORITY,
        agent_id=f"vega@{CHILD_HLC}",
        agent_kind=AgentKind.CHILD,
        english_name_key="vega",
        durable_hlc_time=CHILD_HLC,
    )
    other_child_name = AgentNameSnapshot(
        name_ref="star:vega",
        english_name_key="vega",
        zh_cn="织女星",
        en="Vega",
        category=AgentNameCategory.STAR,
        source_authority="iau",
        source_version="2026.1",
        catalog_revision="catalog-17",
    )
    with pytest.raises(ValueError):
        result.model_copy(
            update={
                "child_identity": other_child,
                "child_name_snapshot": other_child_name,
            }
        ).validate_against_assignment(assignment=assignment)

    cleaned_before_name_release = assignment.model_dump(mode="json")
    cleaned_before_name_release["child_name_lease"] = _child_lease(
        released=False
    ).model_dump(mode="json")
    durable_cleanup = _wire_validate(ChildAssignment, cleaned_before_name_release)
    assert durable_cleanup.resource_state is ChildResourceState.RELEASED
    assert durable_cleanup.child_name_lease.state is NameLeaseState.RESERVED

    premature_name_release = assignment.model_dump(mode="json")
    premature_name_release["resource_state"] = ChildResourceState.RELEASING
    with pytest.raises(ValidationError):
        _wire_validate(ChildAssignment, premature_name_release)


def test_consultation_is_internal_authenticated_beichen_main_only() -> None:
    origin = InternalBeichenOriginEnvelope(
        envelope_kind="internal_beichen_origin",
        origin_kind=TaskOriginKind.BEICHEN,
        owner=_owner(),
        caller_ref="beichen-runtime-1",
        authenticated=True,
        consultation_allowed=True,
        authentication_context_ref="beichen-auth-1",
    )
    trusted_origin = TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=TaskOriginKind.BEICHEN,
        owner=origin.owner,
        caller_ref=origin.caller_ref,
        authenticated=True,
        authentication_context_ref=origin.authentication_context_ref,
        beichen_consultation_allowed=True,
    )
    answer_schema = {
        "type": "object",
        "properties": {"decision": {"type": "string"}},
        "required": ["decision"],
        "additionalProperties": False,
    }
    request = ConsultationRequest(
        schema_version="2.0",
        envelope_visibility="internal",
        request_id="consultation-1",
        task_execution_id="task-1",
        origin=origin,
        requested_by=_main_owner(),
        generation_fence=3,
        question="请选择能够解除阻塞的业务决策。",
        blocking_reason="已注册来源之间存在无法自动裁决的业务冲突。",
        known_facts=("两个权威来源给出了冲突结论。",),
        requested_answer_schema=answer_schema,
        answer_schema_sha256=canonical_sha256(answer_schema),
        deadline_policy=ConsultationDeadlinePolicy(
            reply_deadline_unix_ms=2_000,
            on_timeout="block_with_evidence",
            default_resolution_summary="无答复时按已有证据阻塞收束。",
        ),
        child_barrier_closed=True,
        in_flight_tool_attempts=0,
        created_at_unix_ms=1_000,
    )
    assert request.envelope_visibility == "internal"

    active_task = TaskExecution(
        schema_version="2.0",
        execution_id="task-1",
        caller_idempotency_key="caller-key-1",
        task_port_ref="port:direct-user",
        owner=_owner(),
        origin=trusted_origin,
        agent_authority_namespace=AUTHORITY,
        main_agent_identity=_main_identity(),
        admission_task_settings_sha256=canonical_sha256({"settings": "test"}),
        goal="完成一次有限任务。",
        acceptance_contract=_acceptance(),
        lifecycle_state=TaskLifecycleState.ACTIVE,
        phase=TaskPhase.RECONCILING,
        generation=request.generation_fence,
        ledger_sequence=8,
        created_at_unix_ms=1,
        updated_at_unix_ms=900,
    )
    assert request.validate_for_open(task_execution=active_task) is request

    wrong_origin_task = active_task.model_copy(
        update={"origin": _origin(TaskOriginKind.BEICHEN, consultation=True)}
    )
    with pytest.raises(ValueError):
        request.validate_for_open(task_execution=wrong_origin_task)

    stale_request = request.model_copy(
        update={"generation_fence": request.generation_fence + 1}
    )
    with pytest.raises(ValueError):
        stale_request.validate_for_open(task_execution=active_task)

    reply = ConsultationReply(
        schema_version="2.0",
        envelope_visibility="internal",
        request_id=request.request_id,
        task_execution_id=request.task_execution_id,
        origin=origin,
        generation_fence=request.generation_fence,
        answer_schema_sha256=request.answer_schema_sha256,
        answer={"decision": "采用来源 A"},
        resolution_summary="北辰已给出类型化业务决策。",
        replied_at_unix_ms=1_500,
    )
    assert reply.origin.authenticated is True
    with pytest.raises(TypeError):
        reply.answer["decision"] = "修改已冻结答复"

    waiting_task = active_task.model_copy(
        update={
            "lifecycle_state": TaskLifecycleState.WAITING_FOR_BEICHEN,
            "ledger_sequence": 9,
            "open_consultation_request_id": request.request_id,
            "updated_at_unix_ms": 1_100,
        }
    )
    assert reply.validate_for_apply(request=request, task_execution=waiting_task) is reply

    requeued_after_reply = waiting_task.model_copy(
        update={
            "lifecycle_state": TaskLifecycleState.QUEUED,
            "open_consultation_request_id": None,
            "ledger_sequence": 10,
            "updated_at_unix_ms": reply.replied_at_unix_ms,
        }
    )
    assert requeued_after_reply.generation == request.generation_fence

    rotated_reply_origin = InternalBeichenOriginEnvelope(
        envelope_kind="internal_beichen_origin",
        origin_kind=TaskOriginKind.BEICHEN,
        owner=_owner(),
        caller_ref="beichen-runtime-other",
        authenticated=True,
        consultation_allowed=True,
        authentication_context_ref="beichen-auth-other",
    )
    rotated_reply = reply.model_copy(update={"origin": rotated_reply_origin})
    assert (
        rotated_reply.validate_for_apply(
            request=request,
            task_execution=waiting_task,
        )
        is rotated_reply
    )

    different_owner_reply_origin = rotated_reply_origin.model_copy(
        update={
            "owner": OwnerRef(
                owner_namespace=AUTHORITY,
                owner_id="owner-other",
            )
        }
    )
    with pytest.raises(ValueError):
        reply.model_copy(
            update={"origin": different_owner_reply_origin}
        ).validate_for_apply(
            request=request,
            task_execution=waiting_task,
        )

    invalid_answer = ConsultationReply(
        schema_version="2.0",
        envelope_visibility="internal",
        request_id=request.request_id,
        task_execution_id=request.task_execution_id,
        origin=origin,
        generation_fence=request.generation_fence,
        answer_schema_sha256=request.answer_schema_sha256,
        answer={"decision": 7},
        resolution_summary="北辰返回了不符合冻结 schema 的答复。",
        replied_at_unix_ms=1_500,
    )
    with pytest.raises(ValueError):
        invalid_answer.validate_for_apply(request=request, task_execution=waiting_task)

    stale_reply = reply.model_copy(update={"generation_fence": request.generation_fence + 1})
    assert stale_reply.generation_fence == request.generation_fence + 1
    with pytest.raises(ValueError):
        stale_reply.validate_for_apply(request=request, task_execution=waiting_task)

    child_request = request.model_dump(mode="json")
    child_request["requested_by"] = AgentExecutionOwner(
        task_execution_id="task-1",
        identity=_child_identity(),
        parent_main_agent=_main_identity().as_ref(),
        assignment_id="assignment-1",
    ).model_dump(mode="json")
    with pytest.raises(ValidationError):
        _wire_validate(ConsultationRequest, child_request)

    external_shape = request.model_dump(mode="json")
    external_shape["origin"] = _origin(TaskOriginKind.BEICHEN, consultation=True).model_dump(
        mode="json"
    )
    with pytest.raises(ValidationError):
        _wire_validate(ConsultationRequest, external_shape)


def test_final_ledger_is_terminal_non_continuable_and_structurally_closed() -> None:
    main_ref = _main_identity().as_ref()
    cleanup_targets = (
        CleanupTarget(
            target_ref="task-1",
            target_kind=CleanupTargetKind.TASK_EXECUTION,
            task_execution_id="task-1",
            agent_owner=None,
        ),
        CleanupTarget(
            target_ref=_main_identity().agent_id,
            target_kind=CleanupTargetKind.MAIN_AGENT,
            task_execution_id="task-1",
            agent_owner=main_ref,
        ),
        CleanupTarget(
            target_ref="session-1",
            target_kind=CleanupTargetKind.AGENT_SESSION,
            task_execution_id="task-1",
            agent_owner=main_ref,
        ),
        CleanupTarget(
            target_ref="name-lease-main-1",
            target_kind=CleanupTargetKind.NAME_LEASE,
            task_execution_id="task-1",
            agent_owner=main_ref,
        ),
    )
    final = FinalLedgerRecord(
        schema_version="2.0",
        final_record_id="final-1",
        task_execution_id="task-1",
        external_task_ref="external:task-1",
        owner=_owner(),
        origin_kind=TaskOriginKind.WORKBENCH_USER,
        caller_ref="caller-1",
        task_port_ref="port:direct-user",
        main_agent=FinalMainAgentSnapshot(
            task_execution_id="task-1",
            task_port_ref="port:direct-user",
            identity=_main_identity(),
            name_lease_id="name-lease-main-1",
            name_lease_state_at_finalization=NameLeaseState.RESERVED,
            name_snapshot=_main_name(),
            title_snapshot=_title(),
        ),
        lifecycle_state=TaskLifecycleState.TERMINAL,
        terminal_disposition=TerminalDisposition.COMPLETED,
        terminal_reason="全部验收项已经闭合。",
        goal_summary="完成一次有限任务。",
        final_plan_summary="计划已完成并通过控制器验收。",
        budget_summary=BudgetSummary(
            hard_envelope_sha256=SHA,
            total_granted=BudgetVector(wall_time_ms=100),
            total_consumed=BudgetVector(wall_time_ms=75),
            total_refunded=BudgetVector(wall_time_ms=25),
            remaining_at_finalization=BudgetVector(),
            grant_count=1,
            settlement_count=2,
            emergency_fused=False,
        ),
        evidence=(),
        artifacts=(),
        tool_effects=(),
        child_contributions=(),
        errors=(),
        cleanup_continuation_id="cleanup-continuation-1",
        pending_cleanup_targets=cleanup_targets,
        finalization_barrier_committed=True,
        acceptance_coverage_verified=True,
        required_evidence_committed=True,
        structured_self_review_committed=True,
        open_consultation_request_id=None,
        unclosed_child_assignment_ids=(),
        unclosed_tool_attempt_ids=(),
        continuation_allowed=False,
        committed_by_controller=True,
        finalization_barrier_sequence=39,
        finalization_barrier_at_unix_ms=19,
        last_ledger_sequence=40,
        created_at_unix_ms=1,
        finalized_at_unix_ms=20,
    )
    assert final.lifecycle_state is TaskLifecycleState.TERMINAL
    assert final.caller_ref == "caller-1"
    assert final.continuation_allowed is False
    assert final.open_consultation_request_id is None
    assert final.unclosed_child_assignment_ids == ()
    assert final.unclosed_tool_attempt_ids == ()

    finalizing_main = MainAgent(
        schema_version="2.0",
        task_execution_id="task-1",
        task_port_ref="port:direct-user",
        identity=_main_identity(),
        name_lease=_main_lease(),
        title_snapshot=_title(),
        state=AgentLogicalState.FINALIZING,
        current_session_id="session-1",
        current_generation=2,
        created_at_unix_ms=1,
        updated_at_unix_ms=19,
    )
    live_session = AgentSession(
        schema_version="2.0",
        session_id="session-1",
        owner=_main_owner(),
        generation=2,
        lease_id="session-lease-1",
        lease_generation=2,
        lease_owner_ref="runtime-1",
        lease_deadline_unix_ms=10_000,
        state=AgentSessionState.RELEASING,
        last_committed_sequence=39,
        created_at_unix_ms=2,
    )
    terminal_task = TaskExecution(
        schema_version="2.0",
        execution_id="task-1",
        external_task_ref="external:task-1",
        caller_idempotency_key="caller-key-1",
        task_port_ref="port:direct-user",
        owner=_owner(),
        origin=_origin(TaskOriginKind.WORKBENCH_USER),
        agent_authority_namespace=AUTHORITY,
        main_agent_identity=_main_identity(),
        admission_task_settings_sha256=canonical_sha256({"settings": "test"}),
        goal="完成一次有限任务。",
        acceptance_contract=_acceptance(),
        lifecycle_state=TaskLifecycleState.TERMINAL,
        terminal_disposition=TerminalDisposition.COMPLETED,
        phase=TaskPhase.RECONCILING,
        generation=2,
        ledger_sequence=40,
        final_ledger_record_id=final.final_record_id,
        created_at_unix_ms=1,
        updated_at_unix_ms=20,
    )
    assert (
        final.validate_against_task_execution_and_main_agent(
            task_execution=terminal_task,
            main_agent=finalizing_main,
            live_agent_sessions=(live_session,),
        )
        is final
    )

    with pytest.raises(ValueError):
        final.validate_against_task_execution_and_main_agent(
            task_execution=terminal_task.model_copy(
                update={"task_port_ref": "port:other"}
            ),
            main_agent=finalizing_main,
            live_agent_sessions=(live_session,),
        )
    with pytest.raises(ValueError, match="external task reference"):
        final.validate_against_task_execution_and_main_agent(
            task_execution=terminal_task.model_copy(
                update={"external_task_ref": "external:other"}
            ),
            main_agent=finalizing_main,
            live_agent_sessions=(live_session,),
        )
    with pytest.raises(ValueError):
        final.validate_against_task_execution_and_main_agent(
            task_execution=terminal_task.model_copy(
                update={"origin": _origin(TaskOriginKind.MODULE)}
            ),
            main_agent=finalizing_main,
            live_agent_sessions=(live_session,),
        )
    with pytest.raises(ValueError, match="caller"):
        final.validate_against_task_execution_and_main_agent(
            task_execution=terminal_task.model_copy(
                update={
                    "origin": terminal_task.origin.model_copy(
                        update={"caller_ref": "caller-other"}
                    )
                }
            ),
            main_agent=finalizing_main,
            live_agent_sessions=(live_session,),
        )
    with pytest.raises(ValueError):
        final.validate_against_task_execution_and_main_agent(
            task_execution=terminal_task.model_copy(update={"generation": 3}),
            main_agent=finalizing_main,
            live_agent_sessions=(live_session,),
        )

    final_without_session_target = final.model_copy(
        update={
            "pending_cleanup_targets": tuple(
                target
                for target in cleanup_targets
                if target.target_kind is not CleanupTargetKind.AGENT_SESSION
            )
        }
    )
    with pytest.raises(ValueError):
        final_without_session_target.validate_against_task_execution_and_main_agent(
            task_execution=terminal_task,
            main_agent=finalizing_main,
            live_agent_sessions=(live_session,),
        )

    contribution = ChildContributionSummary(
        assignment_id="assignment-1",
        task_execution_id=final.task_execution_id,
        parent_main_agent=final.main_agent.identity.as_ref(),
        child_identity=_child_identity(),
        child_name_snapshot=_child_name(),
        terminal_disposition=ChildWorkDisposition.COMPLETED,
        report_missing=False,
        conclusion_summary="子任务已完成且由父 MainAgent 收束。",
        artifacts=(),
        budget_consumed=BudgetVector(wall_time_ms=500),
        parent_review=ParentReviewDisposition.ACCEPTED,
        delivery_state=ChildDeliveryState.RECONCILED,
        resource_state=ChildResourceState.RELEASED,
    )
    with_child = final.model_dump(mode="json")
    with_child["child_contributions"] = [contribution.model_dump(mode="json")]
    assert _wire_validate(FinalLedgerRecord, with_child).child_contributions == (
        contribution,
    )

    completion_bindings = tuple(
        CleanupCompletion(
            target_ref=target.target_ref,
            cleanup_receipt_id=f"cleanup-receipt-{index}",
        )
        for index, target in enumerate(cleanup_targets, start=1)
    )
    continuation = CleanupContinuation(
        schema_version="2.0",
        cleanup_continuation_id=final.cleanup_continuation_id,
        final_record_id=final.final_record_id,
        final_record_sha256=canonical_sha256(final),
        task_execution_id=final.task_execution_id,
        owner=final.owner,
        post_final_record_commit=True,
        state=CleanupContinuationState.COMPLETED,
        generation=1,
        cleanup_targets=final.pending_cleanup_targets,
        pending_target_refs=(),
        completed_bindings=completion_bindings,
        last_committed_sequence=44,
        created_at_unix_ms=21,
        updated_at_unix_ms=22,
        completed_at_unix_ms=22,
        committed_by_controller=True,
    )
    assert continuation.validate_against_final_record(final_record=final) is continuation
    receipt = CleanupReceipt(
        schema_version="2.0",
        cleanup_receipt_id="cleanup-receipt-3",
        cleanup_continuation_id=continuation.cleanup_continuation_id,
        final_record_id=final.final_record_id,
        task_execution_id=final.task_execution_id,
        target=cleanup_targets[2],
        post_final_record_commit=True,
        disposition=CleanupReceiptDisposition.RELEASED,
        outcome_known=True,
        responsibility_receipt_ref=None,
        error=None,
        committed_sequence=43,
        committed_at_unix_ms=21,
        committed_by_controller=True,
    )
    assert receipt.post_final_record_commit is True
    assert (
        receipt.validate_against_continuation(
            continuation=continuation,
            final_record=final,
        )
        is receipt
    )

    duplicate_receipt_bindings = (
        completion_bindings[0],
        completion_bindings[1].model_copy(
            update={"cleanup_receipt_id": completion_bindings[0].cleanup_receipt_id}
        ),
        *completion_bindings[2:],
    )
    with pytest.raises(ValidationError):
        continuation.model_copy(
            update={"completed_bindings": duplicate_receipt_bindings}
        )

    with pytest.raises(ValidationError):
        CleanupReceipt(
            schema_version="2.0",
            cleanup_receipt_id="cleanup-receipt-internal-unknown",
            cleanup_continuation_id=continuation.cleanup_continuation_id,
            final_record_id=final.final_record_id,
            task_execution_id=final.task_execution_id,
            target=cleanup_targets[2],
            post_final_record_commit=True,
            disposition=CleanupReceiptDisposition.OUTCOME_UNKNOWN,
            outcome_known=False,
            responsibility_receipt_ref="responsibility:runtime-1",
            error=ErrorEnvelope(
                code="cleanup_outcome_unknown",
                message="内部 session 的释放结果未知。",
                retryable=False,
            ),
            committed_sequence=43,
            committed_at_unix_ms=21,
            committed_by_controller=True,
        )

    external_target = CleanupTarget(
        target_ref="tool-attempt-external-1",
        target_kind=CleanupTargetKind.TOOL,
        task_execution_id=final.task_execution_id,
        agent_owner=main_ref,
    )
    external_unknown = CleanupReceipt(
        schema_version="2.0",
        cleanup_receipt_id="cleanup-receipt-external-unknown",
        cleanup_continuation_id=continuation.cleanup_continuation_id,
        final_record_id=final.final_record_id,
        task_execution_id=final.task_execution_id,
        target=external_target,
        post_final_record_commit=True,
        disposition=CleanupReceiptDisposition.OUTCOME_UNKNOWN,
        outcome_known=False,
        responsibility_receipt_ref="responsibility:tool-runtime-1",
        error=ErrorEnvelope(
            code="cleanup_outcome_unknown",
            message="外部工具责任已由受控回执承接。",
            retryable=False,
        ),
        committed_sequence=45,
        committed_at_unix_ms=23,
        committed_by_controller=True,
    )
    assert external_unknown.target.target_kind is CleanupTargetKind.TOOL

    encoded = canonical_json_bytes(final)
    restored = FinalLedgerRecord.model_validate_json(encoded)
    assert canonical_sha256(restored) == canonical_sha256(final)

    unclosed = final.model_dump(mode="json")
    unclosed["unclosed_child_assignment_ids"] = ["assignment-1"]
    detached = _wire_validate(FinalLedgerRecord, unclosed)
    assert detached.unclosed_child_assignment_ids == ("assignment-1",)

    unclosed_failure = dict(unclosed)
    unclosed_failure["terminal_disposition"] = TerminalDisposition.FAILED.value
    with pytest.raises(ValidationError, match="only successful Main completion"):
        _wire_validate(FinalLedgerRecord, unclosed_failure)

    duplicate_settlement = dict(with_child)
    duplicate_settlement["unclosed_child_assignment_ids"] = ["assignment-1"]
    with pytest.raises(ValidationError, match="both settle and defer"):
        _wire_validate(FinalLedgerRecord, duplicate_settlement)

    secret = final.model_dump(mode="json")
    secret["provider_api_key"] = "must-not-enter-ledger"
    with pytest.raises(ValidationError):
        _wire_validate(FinalLedgerRecord, secret)

    sanitized_error = FinalLedgerErrorSummary(
        error_ref="error-1",
        code="provider_unavailable",
        sanitized_summary="调用失败，详细诊断仅保存在受控 artifact。",
        retryable=True,
        cause_ref=None,
        diagnostic_artifact=None,
        redacted_for_final_ledger=True,
    )
    assert "details" not in sanitized_error.model_dump(mode="json")

    unsafe_error = final.model_dump(mode="json")
    unsafe_error["errors"] = [
        ErrorEnvelope(
            code="provider_unavailable",
            message="原始 provider 错误。",
            retryable=True,
            details={"provider_api_key": "must-not-enter-ledger"},
        ).model_dump(mode="json")
    ]
    with pytest.raises(ValidationError):
        _wire_validate(FinalLedgerRecord, unsafe_error)


def test_canonical_serialization_is_order_stable_and_rejects_non_finite_json() -> None:
    left = {"z": [3, 2, 1], "a": {"two": 2, "one": 1}}
    right = {"a": {"one": 1, "two": 2}, "z": [3, 2, 1]}
    assert canonical_json_bytes(left) == canonical_json_bytes(right)
    assert canonical_sha256(left) == canonical_sha256(right)

    with pytest.raises(ValueError):
        canonical_json_bytes({"invalid": math.nan})


@pytest.mark.parametrize(
    "invalid",
    [
        {1: "non-string key"},
        {"nested": [math.inf]},
        {"nested": {"value": -math.inf}},
        {"value": object()},
        {"value": b"not-json-text"},
        {"value": {1, 2}},
        {"value": "\ud800"},
    ],
)
def test_canonical_serialization_preserves_strict_json_boundary(invalid) -> None:
    with pytest.raises(ValueError):
        canonical_json_bytes(invalid)


def test_canonical_serialization_does_not_deepcopy_or_mutate_input(monkeypatch) -> None:
    from core.yichen_llm_workbench.v2 import contracts

    value = {"z": [3, {"a": True}], "a": None}
    nested = value["z"]

    def unexpected_copy(*_args, **_kwargs):
        raise AssertionError("serialization must not deep-copy its input")

    monkeypatch.setattr(contracts.copy, "deepcopy", unexpected_copy)
    assert canonical_json_bytes(value) == b'{"a":null,"z":[3,{"a":true}]}'
    assert value == {"z": [3, {"a": True}], "a": None}
    assert value["z"] is nested


class _Part(WorkbenchV2Contract):
    validations: ClassVar[int] = 0
    count: int = Field(ge=0)

    @model_validator(mode="after")
    def check_count(self) -> Self:
        type(self).validations += 1
        return self


class _Holder(WorkbenchV2Contract):
    part: _Part
    label: str = "initial"


def test_accepted_immutable_contract_reuses_exact_nested_instance() -> None:
    part = _Part(count=2)
    before = _Part.validations
    assert _Holder(part=part).part is part
    assert _Part.model_validate(part) is part
    assert TypeAdapter(_Part | str).validate_python(part) is part
    assert _Part.validations == before


def test_runtime_acceptance_preserves_named_schema_references() -> None:
    schema = _Holder.model_json_schema()
    assert schema["properties"]["part"] == {"$ref": "#/$defs/_Part"}
    assert schema["$defs"]["_Part"]["properties"]["count"]["minimum"] == 0


def test_runtime_acceptance_preserves_strict_json_and_python_channels() -> None:
    from enum import StrEnum

    class Choice(StrEnum):
        FIRST = "first"

    class Choices(WorkbenchV2Contract):
        values: tuple[Choice, ...]

    parsed = Choices.model_validate_json('{"values":["first"]}')
    assert parsed.values == (Choice.FIRST,)
    with pytest.raises(ValidationError):
        Choices.model_validate({"values": ["first"]})
    with pytest.raises(ValidationError):
        Choices.model_validate({"values": ("first",)})
    assert Choices.model_validate(parsed) is parsed


def test_cold_wire_and_dict_inputs_are_fully_validated() -> None:
    good = _Part(count=2)
    before = _Part.validations
    wire_copy = _Part.model_validate_json(canonical_json_bytes(good))
    dict_copy = _Part.model_validate({"count": 2})
    assert wire_copy == dict_copy == good
    assert wire_copy is not good and dict_copy is not good
    assert _Part.validations == before + 2


def test_unaccepted_runtime_instance_does_not_skip_model_after_validator() -> None:
    raw = _Part.model_construct(count=2)
    before = _Part.validations
    assert _Part.model_validate(raw) is raw
    assert _Part.validations == before + 1
    assert _Part.model_validate(raw) is raw
    assert _Part.validations == before + 1


def test_runtime_acceptance_preserves_discriminated_contract_union() -> None:
    class Left(WorkbenchV2Contract):
        kind: Literal["left"] = "left"
        values: tuple[int, ...]

    class Right(WorkbenchV2Contract):
        kind: Literal["right"] = "right"
        label: str

    class Box(WorkbenchV2Contract):
        item: Annotated[Left | Right, Field(discriminator="kind")]

    parsed = Box.model_validate_json(
        '{"item":{"kind":"left","values":[1,2]}}'
    )
    assert isinstance(parsed.item, Left)
    assert parsed.item.values == (1, 2)
    schema = Box.model_json_schema()
    assert schema["properties"]["item"]["discriminator"]["mapping"] == {
        "left": "#/$defs/Left",
        "right": "#/$defs/Right",
    }


def test_runtime_copy_reuses_unchanged_children_but_validates_updates() -> None:
    original = _Holder(part=_Part(count=2))
    before = _Part.validations
    updated = original.model_copy(update={"label": "updated"})
    assert updated is not original
    assert updated.part is original.part
    assert _Part.validations == before
    with pytest.raises(ValidationError):
        original.part.model_copy(update={"count": -1})
    with pytest.raises(ValidationError):
        original.model_copy(update={"part": {"count": "2"}})
    assert original.label == "initial"


def test_runtime_copy_preserves_frozen_defaults_and_sparse_validation() -> None:
    from core.yichen_llm_workbench.v2.standard_port_contracts import (
        StandardControlSettingsPatch,
    )

    current = [7]

    class FrozenDefault(WorkbenchV2Contract):
        label: str
        snapshot: int = Field(default_factory=lambda: current[0])

    original = FrozenDefault(label="initial")
    current[0] = 9
    updated = original.model_copy(update={"label": "updated"})
    assert updated.snapshot == original.snapshot == 7
    assert updated.model_fields_set == original.model_fields_set == {"label"}
    patch = StandardControlSettingsPatch(default_main_model_ref=None)
    copied = patch.model_copy(update={"active_main_slots": 2})
    assert copied.model_fields_set == {"default_main_model_ref", "active_main_slots"}
    with pytest.raises(ValidationError):
        patch.model_copy(update={"active_main_slots": None})


def test_runtime_acceptance_does_not_change_wire_equality_or_hash() -> None:
    accepted = _Part(count=2)
    constructed = _Part.model_construct(count=2)
    assert canonical_json_bytes(accepted) == b'{"count":2}'
    assert canonical_json_bytes(constructed) == canonical_json_bytes(accepted)
    assert canonical_sha256(accepted) == canonical_sha256(constructed)
    assert hash(accepted) == hash(constructed)
    assert accepted == constructed
    assert copy.copy(accepted) == copy.deepcopy(accepted) == accepted
    for candidate in (copy.copy(accepted), copy.deepcopy(accepted), constructed):
        assert _Part.model_validate(candidate) == accepted


def test_accepted_digest_is_computed_once_without_caching_mutable_inputs(monkeypatch) -> None:
    from core.yichen_llm_workbench.v2 import contracts

    original = contracts.canonical_json_bytes
    serialized = []

    def counted(value):
        serialized.append(value)
        return original(value)

    monkeypatch.setattr(contracts, "canonical_json_bytes", counted)
    part = _Part(count=2)
    digest = contracts.canonical_sha256(part)
    assert contracts.canonical_sha256(part) == digest
    assert len(serialized) == 1
    updated = part.model_copy(update={"count": 3})
    assert contracts.canonical_sha256(updated) != digest
    assert len(serialized) == 2
    assert original(part) == b'{"count":2}'
    mutable = {"count": 2}
    assert contracts.canonical_sha256(mutable) == digest
    mutable["count"] = 3
    assert contracts.canonical_sha256(mutable) == contracts.canonical_sha256(updated)
    assert len(serialized) == 4
    cold = _Part.model_validate_json('{"count":2}')
    assert contracts.canonical_sha256(cold) == digest
    assert len(serialized) == 5


def test_polymorphic_contract_reuses_validated_concrete_subclass() -> None:
    class ConcretePart(_Part):
        extra_count: int = Field(ge=0)

    concrete = ConcretePart(count=2, extra_count=3)
    before = ConcretePart.validations
    assert _Holder(part=concrete).part is concrete
    assert WorkbenchV2Contract.model_validate(concrete) is concrete
    assert ConcretePart.validations == before


def test_tool_digest_preserves_legacy_encoding_and_reuses_accepted_models(monkeypatch) -> None:
    import hashlib
    from core.yichen_llm_workbench.v2 import contracts
    from core.yichen_llm_workbench.v2.tools import descriptors

    class AliasedPart(WorkbenchV2Contract):
        internal: int = Field(serialization_alias="external")

    part = AliasedPart(internal=2)
    original = descriptors._tool_json_ready
    conversions = []

    def counted(value):
        conversions.append(value)
        return original(value)

    monkeypatch.setattr(descriptors, "_tool_json_ready", counted)
    tool_digest = descriptors.canonical_tool_sha256(part)
    assert tool_digest == hashlib.sha256(b'{"internal":2}').hexdigest()
    assert contracts.canonical_sha256(part) == hashlib.sha256(b'{"external":2}').hexdigest()
    assert descriptors.canonical_tool_sha256(part) == tool_digest
    assert len(conversions) == 1
    updated = part.model_copy(update={"internal": 3})
    assert descriptors.canonical_tool_sha256(updated) != tool_digest
    assert len(conversions) == 2
    mutable = {"internal": 2}
    assert descriptors.canonical_tool_sha256(mutable) == tool_digest
    mutable["internal"] = 3
    assert descriptors.canonical_tool_sha256(mutable) != tool_digest
    assert part.model_dump(mode="json") == {"internal": 2}
