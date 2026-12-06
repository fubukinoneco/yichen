from __future__ import annotations

from contextlib import contextmanager
from pathlib import Path
import shutil
from types import FunctionType, SimpleNamespace

import pytest

import core.yichen_llm_workbench.v2.provider_runtime as provider_runtime_module
import core.yichen_llm_workbench.v2.child_runtime as child_runtime_module
import core.yichen_llm_workbench.v2.standard_control_port as standard_control_port_module
import core.yichen_llm_workbench.v2.transcript as transcript_module
from core.yichen_llm_workbench.v2.contracts import (
    AgentExecutionOwner,
    AgentLogicalState,
    ArtifactRef,
    BudgetVector,
    ChildAssignment,
    ChildContributionSummary,
    ChildDeliveryState,
    ChildResourceState,
    ChildWorkDisposition,
    ParentReviewDisposition,
    TaskLookupDisposition,
    canonical_json_bytes,
)
from core.yichen_llm_workbench.v2.identity_contracts import (
    AgentIdentity,
    AgentKind,
    AgentNameCategory,
    AgentNameSnapshot,
    DisplayLanguage,
)
from core.yichen_llm_workbench.v2.children import ChildTurnAction
from core.yichen_llm_workbench.v2.provider_runtime import (
    ProviderFailureReceipt,
    ProviderTranscriptFact,
)
from core.yichen_llm_workbench.v2.standard_control_port import (
    CONTROL_COMMAND_DESCRIPTORS,
)
from core.yichen_llm_workbench.v2.standard_port_contracts import (
    ControlTaskScope,
    StandardControlTaskTranscriptResponse,
    StandardControlTaskTranscriptRequest,
    StandardPortAuthorizationError,
    StandardPortProtocolError,
    TranscriptHistoryState,
)
from core.yichen_llm_workbench.v2.standard_task_refs import final_public_task_ref
from core.yichen_llm_workbench.v2.tools.tool_attempt_codec import (
    B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE,
    _B09ReferencedToolAttemptSnapshotFact,
    _B09ToolAttemptAuthorityArtifact,
    ToolTranscriptProjection,
    index_compact_tool_transcript_events,
    read_compact_tool_transcript_projection,
)
from core.yichen_llm_workbench.v2.lifecycle import LifecycleController
from core.yichen_llm_workbench.v2.store import FinalLedgerStore, TaskExecutionStore
from core.yichen_llm_workbench.v2.tools import (
    B03DurableToolAttemptLedger,
    InMemoryToolBudgetAuthority,
    ToolResultProjector,
    UnifiedToolExecutionGateway,
)
from tests.yichen_llm_workbench.v2.test_final_records import (
    _complete_non_name_targets,
    _create_live_task,
    _final_record,
    _reserve_main,
)
from tests.yichen_llm_workbench.v2.test_contracts import (
    _acceptance,
    _child_identity,
    _child_lease,
    _main_identity,
)
from tests.yichen_llm_workbench.v2.test_task_observation import (
    _observer,
    _stack,
)
from tests.yichen_llm_workbench.v2.test_child_runtime_production import (
    _environment as _child_environment,
    _finish as _finish_child,
    _install_turn_provider,
    _request as _child_request,
    _turn_provider_output,
)
from tests.yichen_llm_workbench.v2.test_unified_tools import (
    NOW,
    _Backend,
    _EffectVerifier,
    _artifact_service_for_store,
    _common_descriptor,
    _initialize_execution,
    _invocation,
    _outcome,
    _registry_context,
)


class _ReadOnlyTranscriptStore:
    def __init__(self, *, live: bool) -> None:
        self.live = live

    def has_live_task(self, _execution_id: str) -> bool:
        return self.live

    @contextmanager
    def read_scope(self, _execution_id: str):
        yield


def _request(
    execution_ref: str,
    *,
    cursor: str | None = None,
    limit: int = 50,
) -> StandardControlTaskTranscriptRequest:
    return StandardControlTaskTranscriptRequest(
        schema_version="2.0",
        operation="llm.control.observation.task.transcript",
        execution_ref=execution_ref,
        cursor=cursor,
        limit=limit,
    )


def _candidate(
    source_key: str,
    order: int,
    *,
    summary: str,
    occurred_at: int = 10,
    loaded: list[str] | None = None,
):
    def load():
        if loaded is not None:
            loaded.append(source_key)
        return transcript_module._EventDraft(
            source_key=source_key,
            occurred_at_unix_ms=occurred_at,
            kind=transcript_module.TranscriptEventKind.LIFECYCLE,
            status="active",
            summary=summary,
        )

    return transcript_module._EventCandidate(
        order_key=(order, 0, 0),
        source_key=source_key,
        load=load,
    )


def _child_assignment() -> ChildAssignment:
    return ChildAssignment(
        schema_version="2.0",
        created_by_controller=True,
        assignment_id="assignment-1",
        task_execution_id="task-1",
        parent_main_agent=_main_identity(),
        child_identity=_child_identity(),
        child_name_lease=_child_lease(released=True),
        delegated_objective="核对一个明确合同子项。",
        completion_contract=_acceptance(),
        capability_subset_sha256="a" * 64,
        budget_grant_id="child-grant-1",
        model_option_ref="model-option-child",
        model_selection_reason="使用受限子智能体。",
        private_route_fingerprint="a" * 64,
        work_disposition=ChildWorkDisposition.COMPLETED,
        delivery_state=ChildDeliveryState.CONSUMED,
        resource_state=ChildResourceState.RELEASED,
        current_generation=1,
        current_session_id=None,
        child_result_record_id="child-result-1",
        report_missing=False,
        parent_review=ParentReviewDisposition.ACCEPTED,
        created_at_unix_ms=2,
        updated_at_unix_ms=20,
    )


def test_cleaned_final_is_truthful_and_old_live_cursor_requires_reset() -> None:
    record = _final_record("transcript-cleaned")
    execution_ref = "task:" + "a" * 64
    store = _ReadOnlyTranscriptStore(live=False)
    first = transcript_module.build_task_transcript(
        request=_request(execution_ref, limit=1),
        caller_scope_sha256="b" * 64,
        task_store=store,  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id=record.task_execution_id,
        final_record=record,
        locale=DisplayLanguage.ZH_CN,
    )
    assert first.disposition is TaskLookupDisposition.FINAL
    assert first.history_state is TranscriptHistoryState.CLEANED
    assert first.events[0].kind.value == "history"
    assert first.events[0].status == "source_unavailable"
    assert first.next_cursor is not None

    stale = "cursor:" + first.next_cursor.split(":")[1] + ":" + "f" * 64
    reset = transcript_module.build_task_transcript(
        request=_request(execution_ref, cursor=stale),
        caller_scope_sha256="b" * 64,
        task_store=store,  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id=record.task_execution_id,
        final_record=record,
        locale=DisplayLanguage.ZH_CN,
    )
    assert reset.reset_required is True
    assert reset.history_state is TranscriptHistoryState.CLEANED
    assert any(event.kind.value == "terminal" for event in reset.events)


def test_cleaned_final_retains_real_child_conclusion_without_turn_transcript() -> None:
    record = _final_record("transcript-child")
    child_identity = AgentIdentity(
        agent_authority_namespace=record.main_agent.identity.agent_authority_namespace,
        agent_id="vega@20260907T010203123456Z-000000",
        agent_kind=AgentKind.CHILD,
        english_name_key="vega",
        durable_hlc_time="20260907T010203123456Z-000000",
    )
    contribution = ChildContributionSummary(
        assignment_id="assignment:transcript-child",
        task_execution_id=record.task_execution_id,
        parent_main_agent=record.main_agent.identity.as_ref(),
        child_identity=child_identity,
        child_name_snapshot=AgentNameSnapshot(
            name_ref="star:vega",
            english_name_key="vega",
            zh_cn="织女星",
            en="Vega",
            category=AgentNameCategory.STAR,
            source_authority="test-authority",
            source_version="1",
            catalog_revision="catalog-1",
        ),
        terminal_disposition=ChildWorkDisposition.COMPLETED,
        report_missing=False,
        conclusion_summary="子智能体确认了真实的只读结论。",
        artifacts=(),
        budget_consumed=BudgetVector(wall_time_ms=5),
        parent_review=ParentReviewDisposition.ACCEPTED,
        delivery_state=ChildDeliveryState.RECONCILED,
        resource_state=ChildResourceState.RELEASED,
    )
    record = record.model_copy(
        update={"child_contributions": (contribution,)}
    )
    response = transcript_module.build_task_transcript(
        request=_request("task:" + "9" * 64),
        caller_scope_sha256="8" * 64,
        task_store=_ReadOnlyTranscriptStore(live=False),  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id=record.task_execution_id,
        final_record=record,
        locale=DisplayLanguage.ZH_CN,
    )
    child = next(event for event in response.events if event.kind.value == "child")
    assert child.summary == "子智能体确认了真实的只读结论。"
    assert {fact.key for fact in child.facts} == {
        "terminal_disposition",
        "parent_review",
        "report_missing",
    }


def test_finalized_task_transcript_reopens_retained_history_after_restart(
    tmp_path: Path,
) -> None:
    _allocator, reservation = _reserve_main(tmp_path, "task-1")
    task_store = TaskExecutionStore(tmp_path)
    record = _final_record(
        identity=reservation.identity,
        name_snapshot=reservation.name_lease.name_snapshot,
        name_lease_id=reservation.name_lease.lease_id,
    )
    _create_live_task(
        task_store,
        record,
        main_state=AgentLogicalState.TERMINAL,
    )
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(final_store, record)
    assert final_store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    assert not task_store.has_live_task(record.task_execution_id)

    execution_ref = "task:" + "7" * 64
    restarted_store = TaskExecutionStore(tmp_path)
    restarted_record = FinalLedgerStore(tmp_path).load_record(
        record.task_execution_id
    )
    assert restarted_record == record
    history_root = restarted_store.retained_history_data_root(
        record.task_execution_id
    )
    for runtime_only in (
        history_root / "retained_task_history_v2",
        history_root / "quarantine",
        history_root / "task_state_v2" / ".artifact_locks",
        history_root / "task_state_v2" / ".locks",
        history_root / "task_state_v2" / ".seals",
    ):
        if runtime_only.exists():
            shutil.rmtree(runtime_only)
    archive_before_read = tuple(
        sorted(path.relative_to(history_root) for path in history_root.rglob("*"))
    )
    response = transcript_module.build_task_transcript(
        request=_request(execution_ref),
        caller_scope_sha256="6" * 64,
        task_store=restarted_store,
        lifecycle=LifecycleController(restarted_store),
        execution_id=record.task_execution_id,
        final_record=restarted_record,
        locale=DisplayLanguage.ZH_CN,
    )
    assert tuple(
        sorted(path.relative_to(history_root) for path in history_root.rglob("*"))
    ) == archive_before_read
    assert response.disposition is TaskLookupDisposition.FINAL
    assert response.history_state is TranscriptHistoryState.LIVE
    assert response.events[0].status == "created"
    terminal = next(item for item in response.events if item.kind.value == "terminal")
    terminal_fact_keys = {fact.key for fact in terminal.facts}
    assert "required_evidence_committed" in terminal_fact_keys
    assert "structured_self_review_committed" in terminal_fact_keys
    assert "evidence_verified" not in terminal_fact_keys
    assert "self_review_verified" not in terminal_fact_keys


def test_transcript_cursor_is_bound_to_caller_and_task() -> None:
    record = _final_record("transcript-cursor-scope")
    store = _ReadOnlyTranscriptStore(live=False)
    ref_a = "task:" + "a" * 64
    first = transcript_module.build_task_transcript(
        request=_request(ref_a, limit=1),
        caller_scope_sha256="b" * 64,
        task_store=store,  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id=record.task_execution_id,
        final_record=record,
        locale=DisplayLanguage.EN,
    )
    assert first.next_cursor is not None
    for caller_scope, execution_ref in (
        ("c" * 64, ref_a),
        ("b" * 64, "task:" + "d" * 64),
    ):
        with pytest.raises(StandardPortProtocolError):
            transcript_module.build_task_transcript(
                request=_request(execution_ref, cursor=first.next_cursor),
                caller_scope_sha256=caller_scope,
                task_store=store,  # type: ignore[arg-type]
                lifecycle=object(),  # type: ignore[arg-type]
                execution_id=record.task_execution_id,
                final_record=record,
                locale=DisplayLanguage.EN,
            )


def test_transcript_control_operation_is_private_observer_only(tmp_path: Path) -> None:
    control, _ordinary, _task_store, _final_store = _stack(tmp_path)
    operation = "llm.control.observation.task.transcript"
    assert operation not in {
        descriptor.command_ref for descriptor in CONTROL_COMMAND_DESCRIPTORS
    }
    response = control.dispatch(
        {
            "schema_version": "2.0",
            "operation": operation,
            "execution_ref": "task:" + "7" * 64,
        },
        caller=_observer(),
    )
    assert response.disposition is TaskLookupDisposition.NOT_FOUND
    assert response.history_state is TranscriptHistoryState.UNAVAILABLE
    with pytest.raises(StandardPortAuthorizationError):
        control.dispatch(
            {
                "schema_version": "2.0",
                "operation": operation,
                "execution_ref": "task:" + "7" * 64,
            },
            caller=_observer().model_copy(
                update={"task_scope": ControlTaskScope.OWNER}
            ),
        )


def test_multi_item_transcript_facts_remain_single_line_and_ordered(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    execution_ref = "task:" + "1" * 64
    provider_draft = transcript_module._provider_fact_draft(
        source_prefix="provider:attempt",
        fact=ProviderTranscriptFact(
            kind="protocol_rejected",
            source_sequence=1,
            occurred_at_unix_ms=2,
            status="protocol_invalid",
            failure_category="schema",
            repair_instruction="Return the required fields.",
            field_hints=("first provider hint", "second provider hint"),
        ),
        agent_ref="agent:" + "2" * 64,
        agent_name="Orion",
    )
    provider_event = transcript_module._materialize_event(
        execution_ref,
        1,
        provider_draft,
    )

    assistant_draft = transcript_module._assistant_draft(
        execution_ref=execution_ref,
        source_key="assistant:1",
        occurred_at_unix_ms=3,
        turn={
            "summary": "The bounded check is still in progress.",
            "evidence_refs": [],
            "failure_class": "progress",
            "next_actions": ["first action", "second action"],
            "stop_conditions": ["first stop", "second stop"],
            "child_allocations": [],
            "child_result_reviews": [],
            "tool_call": None,
        },
        agent_ref="agent:" + "2" * 64,
        agent_name="Orion",
    )
    assistant_event = transcript_module._materialize_event(
        execution_ref,
        2,
        assistant_draft,
    )

    child = SimpleNamespace(
        child_result_record_id="child-result:list-projection",
        child_identity=_child_identity(),
        child_name_snapshot=_child_lease(released=True).name_snapshot,
        terminal_disposition=ChildWorkDisposition.COMPLETED,
        report_missing=False,
        conclusion_summary="The delegated check completed.",
        parent_plan_recommendations=("first recommendation", "second recommendation"),
        unresolved_items=("first unresolved", "second unresolved"),
        committed_sequence=4,
        committed_at_unix_ms=4,
    )
    view = SimpleNamespace(
        task_execution=SimpleNamespace(created_at_unix_ms=1),
        child_assignments=(),
        child_results=(child,),
    )
    monkeypatch.setattr(
        transcript_module.B05EventCodec,
        "read_fold",
        lambda _self, _lifecycle, _execution_id: SimpleNamespace(decoded_events=()),
    )
    monkeypatch.setattr(
        transcript_module,
        "_main_identity",
        lambda *_args, **_kwargs: ("agent:" + "2" * 64, "Orion"),
    )
    candidates = transcript_module._live_candidates(
        task_store=SimpleNamespace(read_transactions=lambda _execution_id: ()),
        lifecycle=SimpleNamespace(read_lifecycle_view=lambda _execution_id: view),
        execution_ref=execution_ref,
        execution_id="task:list-projection",
        locale=DisplayLanguage.EN,
    )
    child_draft = next(
        candidate.load()
        for candidate in candidates
        if candidate.source_key == "child:child-result:list-projection"
    )
    child_event = transcript_module._materialize_event(
        execution_ref,
        3,
        child_draft,
    )

    projected = {
        fact.key: fact.value
        for event in (provider_event, assistant_event, child_event)
        for fact in event.facts
        if fact.key
        in {"field_hints", "next_actions", "stop_conditions", "recommendations", "unresolved"}
    }
    assert projected == {
        "field_hints": "first provider hint | second provider hint",
        "next_actions": "first action | second action",
        "stop_conditions": "first stop | second stop",
        "recommendations": "first recommendation | second recommendation",
        "unresolved": "first unresolved | second unresolved",
    }
    assert all(
        not any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in value)
        for value in projected.values()
        if isinstance(value, str)
    )


def test_transcript_read_failure_exposes_only_safe_validation_coordinates(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    control, _ordinary, task_store, _final_store = _stack(tmp_path)
    record = _final_record("task-transcript-read-failure")
    _create_live_task(task_store, record)
    execution_ref = final_public_task_ref(record)

    def invalid_transcript(**_kwargs):
        return transcript_module._materialize_event(
            execution_ref,
            0,
            transcript_module._EventDraft(
                source_key="private-source-key",
                occurred_at_unix_ms=1,
                kind=transcript_module.TranscriptEventKind.PROVIDER,
                status="failed",
                summary="Safe summary.",
                facts=(("field_hints", "PRIVATE-FIRST\nPRIVATE-SECOND"),),
            ),
        )

    monkeypatch.setattr(
        standard_control_port_module,
        "build_task_transcript",
        invalid_transcript,
    )
    response = control.dispatch(
        {
            "schema_version": "2.0",
            "operation": "llm.control.observation.task.transcript",
            "execution_ref": execution_ref,
        },
        caller=_observer(),
    )
    assert response.history_state is TranscriptHistoryState.UNAVAILABLE
    assert response.error is not None
    assert response.error.code == "control_transcript_unavailable"
    assert response.error.retryable is True
    failure = response.read_failure
    assert failure is not None
    assert failure.stage == "transcript.read"
    assert failure.exception_type == "ValidationError"
    assert failure.validation_model == "StandardTranscriptFact"
    assert failure.frame_owner == "core.yichen_llm_workbench.v2.transcript"
    assert failure.frame_function == "_materialize_event"
    assert failure.frame_line > 0
    assert [item.model_dump(mode="json") for item in failure.issues] == [
        {"location": ["value"], "type": "value_error"}
    ]
    encoded = response.model_dump_json()
    for private in (
        "PRIVATE-FIRST",
        "PRIVATE-SECOND",
        "private-source-key",
        str(tmp_path),
    ):
        assert private not in encoded

    valid_event = transcript_module._materialize_event(
        execution_ref,
        0,
        transcript_module._EventDraft(
            source_key="valid-event",
            occurred_at_unix_ms=1,
            kind=transcript_module.TranscriptEventKind.LIFECYCLE,
            status="active",
            summary="Safe summary.",
        ),
    )
    with pytest.raises(ValueError, match="available transcript"):
        StandardControlTaskTranscriptResponse(
            execution_ref=execution_ref,
            disposition=TaskLookupDisposition.ACTIVE,
            history_state=TranscriptHistoryState.LIVE,
            events=(valid_event,),
            next_cursor=None,
            head_event_id=valid_event.event_id,
            reset_required=False,
            error=None,
            read_failure=failure,
        )


def test_transcript_read_failure_redacts_unknown_locations_and_caps_issues() -> None:
    valid = transcript_module._materialize_event(
        "task:" + "3" * 64,
        0,
        transcript_module._EventDraft(
            source_key="diagnostic-bounds",
            occurred_at_unix_ms=1,
            kind=transcript_module.TranscriptEventKind.LIFECYCLE,
            status="active",
            summary="Safe summary.",
        ),
    ).model_dump()
    valid.update({f"private_field_{index}": f"PRIVATE-VALUE-{index}" for index in range(9)})
    try:
        transcript_module.StandardTranscriptEvent.model_validate(valid)
    except BaseException as error:
        failure = transcript_module.safe_transcript_read_failure(error)
    else:
        raise AssertionError("invalid transcript fixture unexpectedly passed")

    assert failure.exception_type == "ValidationError"
    assert failure.validation_model == "StandardTranscriptEvent"
    assert len(failure.issues) == 8
    assert all(item.location == ("field",) for item in failure.issues)
    assert all(item.type == "extra_forbidden" for item in failure.issues)
    encoded = failure.model_dump_json()
    assert "private_field" not in encoded
    assert "PRIVATE-VALUE" not in encoded


def test_transcript_read_failure_allows_only_matching_frozen_module_suffix(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def raise_packaged_provider_failure():
        return ProviderFailureReceipt.model_validate(
            {
                "schema_version": "1.0",
                "failure_class": "protocol_failure",
                "failure_code": "provider_protocol_failed",
                "retryable": False,
            }
        )

    packaged_raise = FunctionType(
        raise_packaged_provider_failure.__code__.replace(
            co_filename=(
                "C:/package-build/core/yichen_llm_workbench/v2/provider_runtime.py"
            )
        ),
        {
            "__name__": "core.yichen_llm_workbench.v2.provider_runtime",
            "ProviderFailureReceipt": provider_runtime_module.ProviderFailureReceipt,
        },
    )
    try:
        packaged_raise()
    except BaseException as error:
        validation_error = error
    else:
        raise AssertionError("invalid provider failure fixture unexpectedly passed")

    monkeypatch.setattr(
        transcript_module,
        "_V2_SOURCE_ROOT",
        tmp_path / "_internal" / "core" / "yichen_llm_workbench" / "v2",
    )
    monkeypatch.setattr(transcript_module, "_FROZEN_RUNTIME", False)
    source_projection = transcript_module.safe_transcript_read_failure(validation_error)
    assert source_projection.frame_owner == "unknown"

    monkeypatch.setattr(transcript_module, "_FROZEN_RUNTIME", True)
    packaged_projection = transcript_module.safe_transcript_read_failure(validation_error)
    assert (
        packaged_projection.frame_owner
        == "core.yichen_llm_workbench.v2.provider_runtime"
    )
    assert packaged_projection.frame_function == "raise_packaged_provider_failure"
    assert packaged_projection.frame_line > 0
    encoded = packaged_projection.model_dump_json()
    assert "package-build" not in encoded
    assert str(tmp_path) not in encoded

    wrong_path_raise = FunctionType(
        raise_packaged_provider_failure.__code__.replace(
            co_filename="C:/package-build/foreign/provider_reader.py"
        ),
        {
            "__name__": "core.yichen_llm_workbench.v2.provider_runtime",
            "ProviderFailureReceipt": provider_runtime_module.ProviderFailureReceipt,
        },
    )
    try:
        wrong_path_raise()
    except BaseException as error:
        wrong_path_error = error
    else:
        raise AssertionError("invalid provider failure fixture unexpectedly passed")
    wrong_path_projection = transcript_module.safe_transcript_read_failure(
        wrong_path_error
    )
    assert wrong_path_projection.frame_owner == "unknown"


def test_transcript_read_diagnostic_is_fail_open(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    control, _ordinary, task_store, _final_store = _stack(tmp_path)
    record = _final_record("task-transcript-read-fail-open")
    _create_live_task(task_store, record)
    execution_ref = final_public_task_ref(record)

    captured = control.dispatch(
        {
            "schema_version": "2.0",
            "operation": "llm.control.observation.task.transcript",
            "execution_ref": execution_ref,
        },
        caller=_observer(),
    )
    assert captured.read_failure is not None
    assert captured.read_failure.exception_type == "LifecycleError"
    assert captured.read_failure.validation_model is None
    assert captured.read_failure.frame_owner == "core.yichen_llm_workbench.v2.transcript"
    assert captured.read_failure.frame_function == "_live_candidates"
    assert captured.read_failure.frame_line > 0
    assert captured.read_failure.issues == ()

    monkeypatch.setattr(
        standard_control_port_module,
        "safe_transcript_read_failure",
        lambda _error: (_ for _ in ()).throw(RuntimeError("PRIVATE-DIAGNOSTIC")),
    )
    response = control.dispatch(
        {
            "schema_version": "2.0",
            "operation": "llm.control.observation.task.transcript",
            "execution_ref": execution_ref,
        },
        caller=_observer(),
    )
    assert response.history_state is TranscriptHistoryState.UNAVAILABLE
    assert response.read_failure is None
    assert response.error is not None
    assert response.error.model_dump(mode="json") == {
        "code": "control_transcript_unavailable",
        "message": "The retained Task transcript is temporarily unavailable.",
        "retryable": True,
    }
    assert "PRIVATE-DIAGNOSTIC" not in response.model_dump_json()
    assert "private-diagnostic-detail-must-not-leak" not in response.model_dump_json()


def test_live_cursor_survives_append_and_equal_timestamps(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    execution_ref = "task:" + "e" * 64
    candidates = [
        _candidate("tool-intent", 1, summary="智能体已请求调用工具。"),
    ]
    monkeypatch.setattr(
        transcript_module,
        "_live_candidates",
        lambda **_kwargs: list(candidates),
    )
    store = _ReadOnlyTranscriptStore(live=True)
    first = transcript_module.build_task_transcript(
        request=_request(execution_ref),
        caller_scope_sha256="f" * 64,
        task_store=store,  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id="task-live-cursor",
        final_record=None,
        locale=DisplayLanguage.ZH_CN,
    )
    assert first.next_cursor is not None

    candidates.append(
        _candidate(
            "tool-terminal",
            2,
            summary="工具执行已结束。",
            occurred_at=10,
        )
    )
    second = transcript_module.build_task_transcript(
        request=_request(execution_ref, cursor=first.next_cursor),
        caller_scope_sha256="f" * 64,
        task_store=store,  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id="task-live-cursor",
        final_record=None,
        locale=DisplayLanguage.ZH_CN,
    )
    assert [event.summary for event in second.events] == ["工具执行已结束。"]
    assert second.events[0].sequence == 2


def test_live_cursor_requires_reset_after_late_prefix_insertion(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    execution_ref = "task:" + "6" * 64
    candidates = [
        _candidate("existing-a", 10, summary="已有事件一"),
        _candidate("existing-b", 20, summary="已有事件二"),
    ]
    monkeypatch.setattr(
        transcript_module,
        "_live_candidates",
        lambda **_kwargs: list(candidates),
    )
    store = _ReadOnlyTranscriptStore(live=True)
    first = transcript_module.build_task_transcript(
        request=_request(execution_ref, limit=1),
        caller_scope_sha256="7" * 64,
        task_store=store,  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id="task-live-insert",
        final_record=None,
        locale=DisplayLanguage.ZH_CN,
    )
    assert first.next_cursor is not None

    candidates.insert(0, _candidate("late-child", 5, summary="迟到的子智能体事件"))
    reset = transcript_module.build_task_transcript(
        request=_request(execution_ref, cursor=first.next_cursor),
        caller_scope_sha256="7" * 64,
        task_store=store,  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id="task-live-insert",
        final_record=None,
        locale=DisplayLanguage.ZH_CN,
    )
    assert reset.reset_required is True
    assert reset.events[0].summary == "迟到的子智能体事件"


def test_same_scope_legacy_event_cursor_requires_reset(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    execution_ref = "task:" + "5" * 64
    candidates = [_candidate("legacy-anchor", 1, summary="旧游标事件")]
    monkeypatch.setattr(
        transcript_module,
        "_live_candidates",
        lambda **_kwargs: list(candidates),
    )
    caller_scope = "4" * 64
    response = transcript_module.build_task_transcript(
        request=_request(execution_ref),
        caller_scope_sha256=caller_scope,
        task_store=_ReadOnlyTranscriptStore(live=True),  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id="task-legacy-cursor",
        final_record=None,
        locale=DisplayLanguage.EN,
    )
    legacy_cursor = (
        "cursor:"
        + transcript_module._cursor_scope_sha256(caller_scope, execution_ref)
        + ":"
        + response.events[0].event_id.removeprefix("event:")
    )
    reset = transcript_module.build_task_transcript(
        request=_request(execution_ref, cursor=legacy_cursor),
        caller_scope_sha256=caller_scope,
        task_store=_ReadOnlyTranscriptStore(live=True),  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id="task-legacy-cursor",
        final_record=None,
        locale=DisplayLanguage.EN,
    )
    assert reset.reset_required is True
    assert [item.summary for item in reset.events] == ["旧游标事件"]


def test_paging_does_not_load_heavy_bodies_beyond_page(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    loaded: list[str] = []
    candidates = [
        _candidate(f"event-{index}", index, summary="安全事件", loaded=loaded)
        for index in range(1, 5)
    ]
    monkeypatch.setattr(
        transcript_module,
        "_live_candidates",
        lambda **_kwargs: list(candidates),
    )
    response = transcript_module.build_task_transcript(
        request=_request("task:" + "1" * 64, limit=1),
        caller_scope_sha256="2" * 64,
        task_store=_ReadOnlyTranscriptStore(live=True),  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        execution_id="task-lazy-page",
        final_record=None,
        locale=DisplayLanguage.EN,
    )
    assert len(response.events) == 1
    assert loaded == ["event-1"]


def test_child_turns_expose_safe_work_and_bounded_stable_chunks() -> None:
    identity = SimpleNamespace(generation=1)
    large = "逐" * 65_536
    turns = (
        SimpleNamespace(
            identity=identity,
            transcript=SimpleNamespace(
                turn_index=0,
                correction=None,
                response_text="RAW-WRAPPER-MUST-NOT-BE-SHOWN",
            ),
            turn=SimpleNamespace(
                action=ChildTurnAction.CONTINUE,
                message=large,
                result=None,
                error=None,
            ),
            protocol_error=None,
        ),
        SimpleNamespace(
            identity=identity,
            transcript=SimpleNamespace(turn_index=1, correction=None),
            turn=SimpleNamespace(
                action=ChildTurnAction.COMPLETE,
                message=None,
                result="子智能体已完成真实核对。",
                error=None,
            ),
            protocol_error=None,
        ),
        SimpleNamespace(
            identity=identity,
            transcript=SimpleNamespace(turn_index=2, correction=None),
            turn=SimpleNamespace(
                action=ChildTurnAction.FAIL,
                message=None,
                result=None,
                error="子智能体报告明确失败。",
            ),
            protocol_error=None,
        ),
    )
    state = SimpleNamespace(turns=turns)
    chunks = []
    for chunk_index in range(8):
        draft = transcript_module._load_child_turn_draft(
            state=state,  # type: ignore[arg-type]
            generation=1,
            turn_index=0,
            chunk_index=chunk_index,
            source_key=f"child-turn-0-{chunk_index}",
            occurred_at_unix_ms=10,
            agent_ref="agent:" + "a" * 64,
            agent_name="Vega",
        )
        event = transcript_module._materialize_event(
            "task:" + "1" * 64,
            chunk_index + 1,
            draft,
        )
        chunks.append(event.summary)
        facts = {item.key: item.value for item in event.facts}
        assert len(event.summary) <= 8_192
        assert event.summary_truncated is True
        assert facts["chunk_index"] == chunk_index
        assert facts["chunk_count"] == 8
    assert "".join(chunks) == large
    assert "RAW-WRAPPER" not in repr(chunks)

    page_candidates = [
        transcript_module._direct_candidate(
            (1, 0, chunk_index),
            transcript_module._load_child_turn_draft(
                state=state,  # type: ignore[arg-type]
                generation=1,
                turn_index=0,
                chunk_index=chunk_index,
                source_key=f"paged-child-turn-0-{chunk_index}",
                occurred_at_unix_ms=10,
                agent_ref="agent:" + "a" * 64,
                agent_name="Vega",
            ),
        )
        for chunk_index in range(8)
    ]
    paged_chunks: list[str] = []
    cursor = None
    while len(paged_chunks) < 8:
        page = transcript_module._page_from_candidates(
            request=_request("task:" + "2" * 64, cursor=cursor, limit=3),
            caller_scope_sha256="3" * 64,
            candidates=page_candidates,
            disposition=TaskLookupDisposition.ACTIVE,
            history_state=TranscriptHistoryState.LIVE,
        )
        paged_chunks.extend(item.summary for item in page.events)
        cursor = page.next_cursor
        assert cursor is not None
    assert "".join(paged_chunks) == large

    completed = transcript_module._load_child_turn_draft(
        state=state,  # type: ignore[arg-type]
        generation=1,
        turn_index=1,
        chunk_index=0,
        source_key="child-complete",
        occurred_at_unix_ms=11,
        agent_ref="agent:" + "a" * 64,
        agent_name="Vega",
    )
    failed = transcript_module._load_child_turn_draft(
        state=state,  # type: ignore[arg-type]
        generation=1,
        turn_index=2,
        chunk_index=0,
        source_key="child-fail",
        occurred_at_unix_ms=12,
        agent_ref="agent:" + "a" * 64,
        agent_name="Vega",
    )
    assert (completed.status, completed.summary) == (
        "completed",
        "子智能体已完成真实核对。",
    )
    assert failed.kind is transcript_module.TranscriptEventKind.ERROR
    assert failed.summary == "子智能体报告明确失败。"


def test_child_chunk_paging_preserves_space_and_newline_boundaries() -> None:
    content = "A" * 8_191 + " " + "\n" + "B" * 8_190
    fact = SimpleNamespace(
        identity=SimpleNamespace(generation=1),
        transcript=SimpleNamespace(turn_index=0, correction=None),
        turn=SimpleNamespace(
            action=ChildTurnAction.CONTINUE,
            message=content,
            result=None,
            error=None,
        ),
        protocol_error=None,
    )
    state = SimpleNamespace(turns=(fact,))
    candidates = [
        transcript_module._direct_candidate(
            (1, 0, chunk_index),
            transcript_module._load_child_turn_draft(
                state=state,  # type: ignore[arg-type]
                generation=1,
                turn_index=0,
                chunk_index=chunk_index,
                source_key=f"boundary-chunk-{chunk_index}",
                occurred_at_unix_ms=10,
                agent_ref="agent:" + "f" * 64,
                agent_name="Vega",
            ),
        )
        for chunk_index in range(2)
    ]
    first = transcript_module._page_from_candidates(
        request=_request("task:" + "f" * 64, limit=1),
        caller_scope_sha256="a" * 64,
        candidates=candidates,
        disposition=TaskLookupDisposition.ACTIVE,
        history_state=TranscriptHistoryState.LIVE,
    )
    assert first.next_cursor is not None
    second = transcript_module._page_from_candidates(
        request=_request(
            "task:" + "f" * 64,
            cursor=first.next_cursor,
            limit=1,
        ),
        caller_scope_sha256="a" * 64,
        candidates=candidates,
        disposition=TaskLookupDisposition.ACTIVE,
        history_state=TranscriptHistoryState.LIVE,
    )
    assert first.events[0].summary.endswith(" ")
    assert second.events[0].summary.startswith("\n")
    assert first.events[0].summary + second.events[0].summary == content


def test_non_chunk_transcript_summary_remains_trimmed() -> None:
    with pytest.raises(ValueError, match="summary must be non-blank and trimmed"):
        transcript_module.StandardTranscriptEvent(
            event_id="event:" + "a" * 64,
            sequence=1,
            occurred_at_unix_ms=1,
            kind=transcript_module.TranscriptEventKind.ASSISTANT,
            status="progress",
            summary=" ordinary summary ",
            summary_truncated=False,
        )


def test_child_protocol_correction_never_exposes_rejected_raw_response() -> None:
    secret = "RAW-INVALID-RESPONSE-WITH-SECRET"
    fact = SimpleNamespace(
        identity=SimpleNamespace(generation=1),
        transcript=SimpleNamespace(
            turn_index=0,
            correction="请按子智能体协议重新提交结构化动作。",
            response_text=secret,
        ),
        turn=None,
        protocol_error="child_turn_protocol_invalid",
    )
    draft = transcript_module._load_child_turn_draft(
        state=SimpleNamespace(turns=(fact,)),  # type: ignore[arg-type]
        generation=1,
        turn_index=0,
        chunk_index=0,
        source_key="child-protocol",
        occurred_at_unix_ms=13,
        agent_ref="agent:" + "b" * 64,
        agent_name="Vega",
    )
    assert draft.kind is transcript_module.TranscriptEventKind.ERROR
    assert draft.status == "protocol_invalid"
    assert draft.summary == "请按子智能体协议重新提交结构化动作。"
    assert secret not in repr(draft)


def test_missing_child_runtime_transcript_read_is_non_creating(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    root = tmp_path / "v2_child_runtime"
    assert child_runtime_module.read_known_child_runtime_transcript_index(
        task_store=store,
        assignment=_child_assignment(),
        generation=1,
    ) is None
    assert not root.exists()


def test_only_manifest_declared_missing_child_runtime_fails_closed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    assignment = _child_assignment()
    expected_key = transcript_module.canonical_sha256(
        {
            "execution_id": assignment.task_execution_id,
            "assignment_id": assignment.assignment_id,
            "generation": 1,
        }
    )
    transaction = SimpleNamespace(
        sequence=2,
        events=(
            SimpleNamespace(
                event_type=transcript_module.CHILD_ASSIGNMENT_SNAPSHOT_EVENT,
                payload={"assignment_id": assignment.assignment_id},
            ),
        ),
    )
    view = SimpleNamespace(
        task_execution=SimpleNamespace(created_at_unix_ms=1),
        child_assignments=(assignment,),
        child_results=(),
    )

    class _RetainedStore:
        def __init__(self, declared: bool) -> None:
            self.declared = declared

        def read_transactions(self, execution_id: str):
            assert execution_id == assignment.task_execution_id
            return (transaction,)

        def _retained_history_declares_auxiliary_item(
            self,
            root_kind: str,
            item_key: str,
        ) -> bool:
            assert root_kind == "v2_child_runtime"
            assert item_key == expected_key
            return self.declared

    lifecycle = SimpleNamespace(read_lifecycle_view=lambda _execution_id: view)
    monkeypatch.setattr(
        transcript_module.B05EventCodec,
        "read_fold",
        lambda _self, _lifecycle, _execution_id: SimpleNamespace(decoded_events=()),
    )
    monkeypatch.setattr(
        transcript_module,
        "_main_identity",
        lambda *_args, **_kwargs: ("agent:" + "a" * 64, "Main"),
    )
    monkeypatch.setattr(
        transcript_module,
        "read_known_child_runtime_transcript_index",
        lambda **_kwargs: None,
    )

    candidates = transcript_module._live_candidates(
        task_store=_RetainedStore(False),  # type: ignore[arg-type]
        lifecycle=lifecycle,  # type: ignore[arg-type]
        execution_ref="task:" + "b" * 64,
        execution_id=assignment.task_execution_id,
        locale=DisplayLanguage.ZH_CN,
    )
    assert [item.source_key for item in candidates] == ["task-created"]

    with pytest.raises(
        child_runtime_module.ChildRuntimeCorruptionError,
        match="immutable manifest is missing",
    ):
        transcript_module._live_candidates(
            task_store=_RetainedStore(True),  # type: ignore[arg-type]
            lifecycle=lifecycle,  # type: ignore[arg-type]
            execution_ref="task:" + "b" * 64,
            execution_id=assignment.task_execution_id,
            locale=DisplayLanguage.ZH_CN,
        )


def test_real_retained_child_runtime_turns_are_readable_without_runtime_observe(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _child_environment(tmp_path, monkeypatch, count=1)
    _install_turn_provider(
        monkeypatch,
        [
            _turn_provider_output({"action": "continue", "message": "真实检查中"}),
            _turn_provider_output({"action": "complete", "result": "真实检查完成"}),
        ],
    )
    try:
        assignment = environment.scheduler.spawn_child(
            _child_request(environment, 0)
        )
        completed = _finish_child(environment, assignment.assignment_id)
        index = child_runtime_module.read_known_child_runtime_transcript_index(
            task_store=environment.graph.composition.task_store,
            assignment=completed,
            generation=1,
        )
        assert index is not None
        state = child_runtime_module.hydrate_known_child_runtime_transcript(
            index=index,
            assignment=completed,
        )
        assert [item.turn.action for item in state.turns] == [
            ChildTurnAction.CONTINUE,
            ChildTurnAction.COMPLETE,
        ]
        assert [
            transcript_module._child_turn_content(item)[1]
            for item in state.turns
        ] == ["真实检查中", "真实检查完成"]
        event_count = len(index.transactions)
        observation_count = len(state.observations)
        reread = child_runtime_module.read_known_child_runtime_transcript_index(
            task_store=environment.graph.composition.task_store,
            assignment=completed,
            generation=1,
        )
        assert reread is not None
        assert len(reread.transactions) == event_count
        assert len(
            child_runtime_module.hydrate_known_child_runtime_transcript(
                index=reread,
                assignment=completed,
            ).observations
        ) == observation_count
        candidates = transcript_module._live_candidates(
            task_store=environment.graph.composition.task_store,
            lifecycle=environment.graph.composition.lifecycle,
            execution_ref="task:" + "d" * 64,
            execution_id=environment.graph.execution_id,
            locale=DisplayLanguage.ZH_CN,
        )
        child_work = [
            transcript_module._materialize_event(
                "task:" + "d" * 64,
                sequence,
                candidate.load(),
            )
            for sequence, candidate in enumerate(
                (
                    item
                    for item in candidates
                    if item.source_key.startswith("b08:")
                ),
                start=1,
            )
        ]
        child_work = [
            item for item in child_work
            if item.agent_name == completed.child_name_lease.name_snapshot.zh_cn
            and item.kind.value in {"assistant", "error", "tool"}
        ]
        assert [item.summary for item in child_work] == [
            "真实检查中",
            "真实检查完成",
        ]
        assert all(item.agent_ref is not None for item in child_work)
    finally:
        environment.close()


def test_child_tool_projection_rejects_cross_child_or_cross_task_event() -> None:
    assignment = _child_assignment()
    intent = SimpleNamespace(
        attempt_ref="child-tool-attempt-1",
        step_id="child-tool-step-1",
        task_generation=1,
        call=SimpleNamespace(tool_ref="tool:test", arguments={"secret": "hidden"}),
    )
    for task_execution_id, agent_owner in (
        ("task-other", assignment.child_identity.as_ref()),
        (assignment.task_execution_id, _main_identity().as_ref()),
    ):
        event = SimpleNamespace(
            event_type="b09.tool_attempt.snapshot",
            task_execution_id=task_execution_id,
            agent_owner=agent_owner,
            payload={"schema_version": "2.0"},
        )
        with pytest.raises(
            transcript_module.ToolGatewayError,
            match="foreign event",
        ):
            transcript_module._child_tool_projection(
                task_store=object(),  # type: ignore[arg-type]
                execution_id=assignment.task_execution_id,
                assignment=assignment,
                intent=intent,
                indexed_events=(event,),  # type: ignore[arg-type]
            )


def test_child_tool_projection_reads_v3_authority_and_rejects_missing_or_foreign(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    assignment = _child_assignment()
    execution_id = assignment.task_execution_id
    attempt_ref = "child-tool-attempt-v3"
    secret_argument = "PRIVATE-CHILD-TOOL-ARGUMENT"
    descriptor = _common_descriptor(
        descriptor_ref="tool:child-transcript-v3",
        display_name="子工具回显",
    )
    _registry, envelope, disclosure = _registry_context(
        descriptor,
        execution_id=execution_id,
    )
    child_owner = AgentExecutionOwner(
        task_execution_id=execution_id,
        identity=assignment.child_identity,
        parent_main_agent=assignment.parent_main_agent.as_ref(),
        assignment_id=assignment.assignment_id,
    )
    intent = SimpleNamespace(
        attempt_ref=attempt_ref,
        step_id="step-1",
        task_generation=1,
        call=SimpleNamespace(
            tool_ref=descriptor.descriptor_ref,
            arguments={"message": secret_argument},
        ),
    )
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
        arguments=intent.call.arguments,
        execution_id=execution_id,
        owner=child_owner,
    )
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, execution_id)
    gateway = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=execution_id,
        ),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(_artifact_service_for_store(store)),
        backends={
            descriptor.descriptor_ref: _Backend(
                descriptor.descriptor_ref,
                _outcome(
                    attempt_ref=attempt_ref,
                    payload="安全投影结果",
                ),
            )
        },
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
    )
    gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    indexed_events = index_compact_tool_transcript_events(
        task_store=store,
        execution_id=execution_id,
    )[attempt_ref]
    static_authority_reads: list[ArtifactRef] = []
    original_read_artifact = store.read_artifact

    def count_static_authority_reads(
        read_execution_id: str,
        artifact: ArtifactRef,
    ) -> bytes:
        if artifact.media_type == B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE:
            static_authority_reads.append(artifact)
        return original_read_artifact(read_execution_id, artifact)

    monkeypatch.setattr(store, "read_artifact", count_static_authority_reads)

    projection = transcript_module._child_tool_projection(
        task_store=store,
        execution_id=execution_id,
        assignment=assignment,
        intent=intent,
        indexed_events=indexed_events,
    )
    assert projection is not None
    assert projection.tool_name == "子工具回显"
    assert "安全投影结果" in (projection.preview or "")
    assert secret_argument not in repr(projection)
    assert len(static_authority_reads) == 1

    record = B03DurableToolAttemptLedger(
        store=store,
        execution_id=execution_id,
    ).read(attempt_ref)
    assert record is not None
    latest = _B09ReferencedToolAttemptSnapshotFact.model_validate_json(
        canonical_json_bytes(indexed_events[-1].payload)
    )
    missing = ArtifactRef(
        artifact_ref="artifact:" + "f" * 64,
        sha256="f" * 64,
        media_type=B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE,
        size_bytes=1,
    )
    missing_fact = _B09ReferencedToolAttemptSnapshotFact.create(
        execution_id=execution_id,
        attempt_ref=attempt_ref,
        expected_record_sha256=latest.expected_record_sha256,
        authority_artifact=missing,
        record=record,
    )
    missing_event = SimpleNamespace(
        event_type="b09.tool_attempt.snapshot",
        task_execution_id=execution_id,
        agent_owner=child_owner.identity.as_ref(),
        payload=missing_fact.model_dump(mode="json"),
    )
    with pytest.raises(
        transcript_module.ToolGatewayError,
        match="authority is unavailable",
    ):
        transcript_module._child_tool_projection(
            task_store=store,
            execution_id=execution_id,
            assignment=assignment,
            intent=intent,
            indexed_events=(missing_event,),
        )

    foreign_values = invocation.model_dump(
        mode="python",
        exclude={"schema_version", "request_sha256"},
    )
    foreign_values["owner"] = AgentExecutionOwner(
        task_execution_id=execution_id,
        identity=assignment.parent_main_agent,
    )
    foreign_invocation = type(invocation).create(**foreign_values)
    foreign_authority = _B09ToolAttemptAuthorityArtifact.from_record(
        record
    ).model_copy(update={"invocation": foreign_invocation})
    foreign_artifact = store.put_artifact(
        execution_id,
        canonical_json_bytes(foreign_authority),
        media_type=B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE,
    )
    foreign_fact = _B09ReferencedToolAttemptSnapshotFact.create(
        execution_id=execution_id,
        attempt_ref=attempt_ref,
        expected_record_sha256=latest.expected_record_sha256,
        authority_artifact=foreign_artifact,
        record=record,
    )
    foreign_event = SimpleNamespace(
        event_type="b09.tool_attempt.snapshot",
        task_execution_id=execution_id,
        agent_owner=child_owner.identity.as_ref(),
        payload=foreign_fact.model_dump(mode="json"),
    )
    with pytest.raises(
        transcript_module.ToolGatewayError,
        match="conflicts with its B08 intent",
    ):
        transcript_module._child_tool_projection(
            task_store=store,
            execution_id=execution_id,
            assignment=assignment,
            intent=intent,
            indexed_events=(foreign_event,),
        )


def test_child_tool_events_show_tool_and_safe_result_without_arguments(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    secret = "PRIVATE-CHILD-TOOL-ARGUMENT"
    raw_result = "RAW-B08-MODEL-RESULT"
    intent = SimpleNamespace(
        turn_index=4,
        attempt_ref="child-tool-attempt-4",
        call=SimpleNamespace(tool_ref="tool:web", arguments={"query": secret}),
    )
    state = SimpleNamespace(
        tool_intents=(SimpleNamespace(
            identity=SimpleNamespace(generation=1),
            intent=intent,
        ),),
        tool_results=(SimpleNamespace(
            identity=SimpleNamespace(generation=1),
            turn_index=4,
            attempt_ref=intent.attempt_ref,
            model_result={"raw": raw_result},
        ),),
    )
    projection = ToolTranscriptProjection(
        tool_name="网页读取",
        descriptor_ref="tool:web",
        status="succeeded",
        detail_available=True,
        preview="经过安全投影的真实结果",
    )
    monkeypatch.setattr(
        transcript_module,
        "_child_tool_projection",
        lambda **_kwargs: projection,
    )
    requested = transcript_module._load_child_tool_intent_draft(
        state=state,  # type: ignore[arg-type]
        generation=1,
        turn_index=4,
        source_key="child-tool-intent",
        occurred_at_unix_ms=20,
        agent_ref="agent:" + "c" * 64,
        agent_name="Vega",
    )
    completed = transcript_module._load_child_tool_result_draft(
        task_store=object(),  # type: ignore[arg-type]
        execution_id="task-1",
        assignment=_child_assignment(),
        state=state,  # type: ignore[arg-type]
        generation=1,
        turn_index=4,
        source_key="child-tool-result",
        occurred_at_unix_ms=21,
        agent_ref="agent:" + "c" * 64,
        agent_name="Vega",
        indexed_events=(),
    )
    encoded = repr((requested, completed))
    assert requested.summary == "子智能体已请求调用工具。"
    assert completed.summary == "子智能体调用工具 网页读取 已完成。"
    assert ("preview", "经过安全投影的真实结果") in completed.facts
    assert secret not in encoded
    assert raw_result not in encoded


def test_child_tool_call_turn_does_not_invent_assistant_text() -> None:
    payload = {
        "turn": {
            "action": "tool_call",
            "tool_call": {
                "tool_ref": "tool:web",
                "arguments": {"query": "hidden"},
            },
        }
    }
    assert transcript_module._indexed_child_turn_content(payload) == ()












def test_assistant_projection_exposes_summary_but_not_tool_arguments(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    secret = "PRIVATE-TOOL-ARGUMENT"
    turn = {
        "summary": "已完成真实检查。",
        "evidence_refs": [],
        "failure_class": "progress",
        "next_actions": ["继续核对。"],
        "stop_conditions": [],
        "child_allocations": [],
        "child_result_reviews": [],
        "tool_call": {
            "descriptor_ref": "tool:test",
            "arguments": {"query": secret},
        },
    }
    bundle = SimpleNamespace(
        model=SimpleNamespace(payload={"work_product": {"assistant_turn": turn}})
    )
    monkeypatch.setattr(
        transcript_module,
        "read_provider_projection_bundle",
        lambda **_kwargs: bundle,
    )
    draft = transcript_module._load_assistant_turn_draft(
        task_store=object(),  # type: ignore[arg-type]
        prepared=SimpleNamespace(activation=SimpleNamespace(execution_id="task:x")),
        cursor=object(),  # type: ignore[arg-type]
        source_key="assistant",
        occurred_at_unix_ms=1,
        agent_ref="agent:" + "a" * 64,
        agent_name="Orion",
    )
    encoded = repr(draft)
    assert draft.summary == "已完成真实检查。"
    assert ("tool_descriptor_ref", "tool:test") in draft.facts
    assert secret not in encoded


def test_tool_projection_keeps_safe_preview_out_of_system_summary(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    result = SimpleNamespace(
        attempt_state=SimpleNamespace(value="succeeded"),
        disposition=SimpleNamespace(value="completed"),
        outcome_known=True,
        retryable=False,
        executed=True,
        effect=False,
        error=None,
    )
    binding = SimpleNamespace(
        ui_projection_artifact=object(),
        projected_result_sha256="a" * 64,
        call_result_pair_sha256="b" * 64,
        result=result,
    )
    projection = ToolTranscriptProjection(
        tool_name="网页读取",
        descriptor_ref="tool:web",
        status="succeeded",
        detail_available=True,
        preview="真实且安全的工具结果",
    )
    monkeypatch.setattr(
        transcript_module,
        "read_compact_tool_transcript_projection",
        lambda **_kwargs: projection,
    )
    draft = transcript_module._load_tool_terminal_draft(
        task_store=object(),  # type: ignore[arg-type]
        execution_id="task:x",
        attempt_ref="attempt:x",
        prepared=SimpleNamespace(step=SimpleNamespace(owner=object())),
        cursor=SimpleNamespace(tool_terminal_binding=binding),
        source_key="tool-terminal",
        occurred_at_unix_ms=2,
        agent_ref="agent:" + "a" * 64,
        agent_name="Orion",
        indexed_events=(),
    )
    assert draft.summary == "工具 网页读取 已执行完成。"
    assert ("preview", "真实且安全的工具结果") in draft.facts


def test_compact_b09_reader_returns_verified_ui_preview_without_arguments(
    tmp_path: Path,
) -> None:
    execution_id = "task:transcript-tool"
    attempt_ref = "attempt:transcript-tool"
    descriptor = _common_descriptor(display_name="安全回显")
    _registry, envelope, disclosure = _registry_context(
        descriptor,
        execution_id=execution_id,
    )
    secret_argument = "PRIVATE-TOOL-ARGUMENT"
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
        arguments={"message": secret_argument},
        execution_id=execution_id,
    )
    backend = _Backend(
        descriptor.descriptor_ref,
        _outcome(
            attempt_ref=attempt_ref,
            payload="真实且安全的持久化工具结果",
        ),
    )
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, execution_id)
    gateway = UnifiedToolExecutionGateway(
        ledger=B03DurableToolAttemptLedger(
            store=store,
            execution_id=execution_id,
        ),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(_artifact_service_for_store(store)),
        backends={descriptor.descriptor_ref: backend},
        effect_start_verifier=_EffectVerifier(),
        clock=lambda: NOW + 30,
    )
    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    binding = pair.projected_result.artifact_bundle.ui_diagnostic
    index = index_compact_tool_transcript_events(
        task_store=store,
        execution_id=execution_id,
    )
    projection = read_compact_tool_transcript_projection(
        task_store=store,
        execution_id=execution_id,
        attempt_ref=attempt_ref,
        expected_owner=invocation.owner,
        expected_ui_artifact=binding.artifact,
        expected_projected_result_sha256=pair.projected_result.projected_result_sha256,
        expected_pair_sha256=pair.pair_sha256,
        indexed_events=index[attempt_ref],
    )
    assert projection is not None
    assert projection.tool_name == "安全回显"
    assert projection.preview is not None
    assert "真实且安全的持久化工具结果" in projection.preview
    assert secret_argument not in repr(projection)
