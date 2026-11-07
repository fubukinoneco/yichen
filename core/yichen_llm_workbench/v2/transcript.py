from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass
from pathlib import Path
import re
import sys

from .artifacts import sanitize_projection_text
from .child_runtime import (
    ChildRuntimeCorruptionError,
    ChildRuntimeError,
    _ChildRuntimeState,
    hydrate_known_child_runtime_transcript,
    read_known_child_runtime_transcript_index,
)
from .children import ChildTurnAction
from .contracts import (
    AgentExecutionOwner,
    ChildAssignment,
    FinalLedgerRecord,
    JsonValue,
    TaskLookupDisposition,
    canonical_json_bytes,
    canonical_sha256,
)
from .identity_contracts import DisplayLanguage
from .lifecycle import LifecycleController, LifecycleError, LifecycleView
from .main_agent import b05_event_registry
from .planning import B05Error, B05EventCodec
from .provider_runtime import (
    ProviderAttemptIdentity,
    ProviderFailureReceipt,
    ProviderRuntimeError,
    ProviderTranscriptFact,
    read_provider_attempt_transcript_facts,
    read_provider_projection_bundle,
)
from .provider_work_products import validate_provider_assistant_turn
from .request_failure_diagnostics import safe_exception_diagnostic
from .standard_port_contracts import (
    StandardControlTaskTranscriptRequest,
    StandardControlTaskTranscriptResponse,
    StandardPortError,
    StandardPortProtocolError,
    StandardTranscriptEvent,
    StandardTranscriptFact,
    StandardTranscriptReadFailure,
    TranscriptEventKind,
    TranscriptHistoryState,
)
from .steps import (
    CursorKind,
    StepCursorEventData,
    StepExecutionCursor,
    StepPreparedEventData,
)
from .store import LedgerEvent, StoreError, TaskExecutionStore
from .store.projections import CHILD_ASSIGNMENT_SNAPSHOT_EVENT
from .tools.tool_attempt_codec import (
    _B09CompactToolAttemptSnapshotFact,
    _B09ReferencedToolAttemptSnapshotFact,
    _read_b09_tool_attempt_authority,
    index_compact_tool_transcript_events,
    read_compact_tool_transcript_projection,
)
from .tools.tool_attempt_records import ToolGatewayError


_SUMMARY_LIMIT = 8_192
_FACT_LIMIT = 2_048
_PAGE_BYTES_LIMIT = 1_048_576
_STATUS_SAFE_PATTERN = re.compile(r"[^a-z0-9_.-]+")
_V2_SOURCE_ROOT = Path(__file__).resolve().parent
_FROZEN_RUNTIME = bool(getattr(sys, "frozen", False))
_TRANSCRIPT_VALIDATION_MODELS = {
    "StandardTranscriptFact": StandardTranscriptFact,
    "StandardTranscriptEvent": StandardTranscriptEvent,
    "StandardControlTaskTranscriptResponse": StandardControlTaskTranscriptResponse,
    "ProviderTranscriptFact": ProviderTranscriptFact,
    "ProviderAttemptIdentity": ProviderAttemptIdentity,
    "ProviderFailureReceipt": ProviderFailureReceipt,
}
_TRANSCRIPT_READ_EXCEPTION_TYPES = frozenset(
    {
        "B05Error",
        "ChildRuntimeError",
        "LifecycleError",
        "ProviderRuntimeError",
        "StoreError",
        "ToolGatewayError",
        "ValidationError",
        "ValueError",
    }
)


@dataclass(frozen=True, slots=True)
class _EventDraft:
    source_key: str
    occurred_at_unix_ms: int
    kind: TranscriptEventKind
    status: str
    summary: str
    summary_truncated: bool = False
    preserve_summary_boundaries: bool = False
    facts: tuple[tuple[str, str | int | bool], ...] = ()
    agent_ref: str | None = None
    agent_name: str | None = None


@dataclass(frozen=True, slots=True)
class _EventCandidate:
    order_key: tuple[int, int, int]
    source_key: str
    load: Callable[[], _EventDraft]


def _direct_candidate(
    order_key: tuple[int, int, int],
    draft: _EventDraft,
) -> _EventCandidate:
    return _EventCandidate(
        order_key=order_key,
        source_key=draft.source_key,
        load=lambda draft=draft: draft,
    )


def _bounded_text(value: str, limit: int) -> tuple[str, bool]:
    safe = sanitize_projection_text(value).strip()
    if not safe:
        safe = "Details unavailable."
    return safe[:limit], len(safe) > limit


def _text_chunks(value: str) -> tuple[str, ...]:
    safe = sanitize_projection_text(value)
    if not safe.strip():
        safe = "Details unavailable."
    return tuple(
        safe[offset : offset + _SUMMARY_LIMIT]
        for offset in range(0, len(safe), _SUMMARY_LIMIT)
    )


def _fact_text(value: str) -> str:
    return _bounded_text(value, _FACT_LIMIT)[0]


def _event_status(value: str) -> str:
    normalized = _STATUS_SAFE_PATTERN.sub("_", value.casefold()).strip("_")
    return (normalized or "unknown")[:64]


def _joined_text(values: object) -> str | None:
    if not isinstance(values, (list, tuple)):
        return None
    items = [_fact_text(item) for item in values if isinstance(item, str) and item.strip()]
    return _fact_text(" | ".join(items)) if items else None


def safe_transcript_read_failure(error: BaseException) -> StandardTranscriptReadFailure:
    diagnostic = safe_exception_diagnostic(
        error,
        validation_models=_TRANSCRIPT_VALIDATION_MODELS,
        allowed_exception_types=_TRANSCRIPT_READ_EXCEPTION_TYPES,
        exception_type_aliases=(
            (B05Error, "B05Error"),
            (ChildRuntimeError, "ChildRuntimeError"),
            (LifecycleError, "LifecycleError"),
            (ProviderRuntimeError, "ProviderRuntimeError"),
            (StoreError, "StoreError"),
            (ToolGatewayError, "ToolGatewayError"),
            (ValueError, "ValueError"),
        ),
        first_party_module_prefix="core.yichen_llm_workbench.v2",
        first_party_source_root=_V2_SOURCE_ROOT,
        allow_packaged_source_suffix=_FROZEN_RUNTIME,
        select_outer_non_validation=True,
    )
    issues = diagnostic.get("issues")
    if isinstance(issues, list):
        diagnostic["issues"] = tuple(
            {
                "location": tuple(issue.get("location", ())),
                "type": issue.get("type"),
            }
            for issue in issues
            if isinstance(issue, Mapping)
        )
    return StandardTranscriptReadFailure.model_validate(
        {"stage": "transcript.read", **diagnostic}
    )


def _agent_ref(execution_ref: str, identity: object) -> str:
    return "agent:" + canonical_sha256({
        "execution_ref": execution_ref,
        "identity": identity.model_dump(mode="json"),
    })


def _event_id(execution_ref: str, source_key: str) -> str:
    return "event:" + canonical_sha256({
        "kind": "workbench-safe-task-transcript-event.v1",
        "execution_ref": execution_ref,
        "source_key": source_key,
    })


def _materialize_event(
    execution_ref: str,
    sequence: int,
    draft: _EventDraft,
) -> StandardTranscriptEvent:
    if draft.preserve_summary_boundaries:
        summary = sanitize_projection_text(draft.summary)
        if not summary.strip():
            summary = "Details unavailable."
        truncated = len(summary) > _SUMMARY_LIMIT
        summary = summary[:_SUMMARY_LIMIT]
    else:
        summary, truncated = _bounded_text(draft.summary, _SUMMARY_LIMIT)
    facts = tuple(
        StandardTranscriptFact(
            key=key,
            value=_fact_text(value) if isinstance(value, str) else value,
        )
        for key, value in draft.facts
    )
    return StandardTranscriptEvent(
        event_id=_event_id(execution_ref, draft.source_key),
        sequence=sequence,
        occurred_at_unix_ms=draft.occurred_at_unix_ms,
        kind=draft.kind,
        status=_event_status(draft.status),
        summary=summary,
        summary_truncated=truncated or draft.summary_truncated,
        facts=facts,
        agent_ref=draft.agent_ref,
        agent_name=draft.agent_name,
    )


def _main_identity(
    execution_ref: str,
    view: LifecycleView,
    locale: DisplayLanguage,
) -> tuple[str, str]:
    return (
        _agent_ref(execution_ref, view.main_agent.identity),
        view.main_agent.name_lease.name_snapshot.display_name(locale),
    )


def _provider_fact_draft(
    *,
    source_prefix: str,
    fact,
    agent_ref: str,
    agent_name: str,
) -> _EventDraft:
    details: list[tuple[str, str | int | bool]] = []
    if fact.correction_ordinal is not None:
        details.append(("correction_ordinal", fact.correction_ordinal))
    if fact.failure_category is not None:
        details.append(("failure_category", fact.failure_category))
    hints = _joined_text(fact.field_hints)
    if hints is not None:
        details.append(("field_hints", hints))
    if fact.failure_class is not None:
        details.append(("failure_class", fact.failure_class.value))
    if fact.failure_code is not None:
        details.append(("failure_code", fact.failure_code))
    if fact.retryable is not None:
        details.append(("retryable", fact.retryable))
    summary = {
        "claimed": "模型调用已获执行权。",
        "physical_started": "模型调用已开始执行。",
        "dispatch_accepted": "模型服务已接受本次调用。",
        "protocol_rejected": "模型回复未通过工作台协议校验。",
        "correction_intent": "工作台已请求模型修正回复格式。",
        "correction_physical_started": "回复格式修正已开始执行。",
        "correction_dispatch_accepted": "模型服务已接受回复格式修正。",
        "result_durable": "模型结果已安全写入运行记录。",
        "terminal": "本次模型调用已结束。",
    }[fact.kind]
    if fact.repair_instruction is not None:
        details.append(("repair_instruction", fact.repair_instruction))
    return _EventDraft(
        source_key=(
            f"{source_prefix}:{fact.source_sequence}:{fact.kind}:"
            f"{fact.correction_ordinal or 0}"
        ),
        occurred_at_unix_ms=fact.occurred_at_unix_ms,
        kind=(
            TranscriptEventKind.ERROR
            if fact.kind == "protocol_rejected" or fact.failure_code is not None
            else TranscriptEventKind.PROVIDER
        ),
        status=fact.status,
        summary=summary,
        facts=tuple(details),
        agent_ref=agent_ref,
        agent_name=agent_name,
    )


def _assistant_draft(
    *,
    execution_ref: str,
    source_key: str,
    occurred_at_unix_ms: int,
    turn: Mapping[str, JsonValue],
    agent_ref: str,
    agent_name: str,
) -> _EventDraft:
    del execution_ref
    validate_provider_assistant_turn(turn)
    summary = turn["summary"]
    if not isinstance(summary, str):
        raise ValueError("verified assistant turn summary is invalid")
    facts: list[tuple[str, str | int | bool]] = []
    failure_class = turn.get("failure_class")
    if isinstance(failure_class, str):
        facts.append(("failure_class", failure_class))
    next_actions = _joined_text(turn.get("next_actions"))
    if next_actions is not None:
        facts.append(("next_actions", next_actions))
    stop_conditions = _joined_text(turn.get("stop_conditions"))
    if stop_conditions is not None:
        facts.append(("stop_conditions", stop_conditions))
    allocations = turn.get("child_allocations")
    if isinstance(allocations, (list, tuple)) and allocations:
        facts.append(("child_allocations", len(allocations)))
    reviews = turn.get("child_result_reviews")
    if isinstance(reviews, (list, tuple)) and reviews:
        facts.append(("child_result_reviews", len(reviews)))
    tool_call = turn.get("tool_call")
    if isinstance(tool_call, Mapping):
        descriptor_ref = tool_call.get("descriptor_ref")
        if isinstance(descriptor_ref, str):
            facts.append(("tool_descriptor_ref", descriptor_ref))
    return _EventDraft(
        source_key=source_key,
        occurred_at_unix_ms=occurred_at_unix_ms,
        kind=TranscriptEventKind.ASSISTANT,
        status="progress",
        summary=summary,
        facts=tuple(facts),
        agent_ref=agent_ref,
        agent_name=agent_name,
    )


def _load_assistant_turn_draft(
    *,
    task_store: TaskExecutionStore,
    prepared,
    cursor: StepExecutionCursor,
    source_key: str,
    occurred_at_unix_ms: int,
    agent_ref: str,
    agent_name: str,
) -> _EventDraft:
    bundle = read_provider_projection_bundle(
        task_store=task_store,
        prepared=prepared,
        cursor=cursor,
    )
    work_product = (
        bundle.model.payload.get("work_product") if bundle is not None else None
    )
    turn = (
        work_product.get("assistant_turn")
        if isinstance(work_product, Mapping)
        else None
    )
    if isinstance(turn, Mapping):
        return _assistant_draft(
            execution_ref=prepared.activation.execution_id,
            source_key=source_key,
            occurred_at_unix_ms=occurred_at_unix_ms,
            turn=turn,
            agent_ref=agent_ref,
            agent_name=agent_name,
        )
    return _EventDraft(
        source_key=source_key,
        occurred_at_unix_ms=occurred_at_unix_ms,
        kind=TranscriptEventKind.PROVIDER,
        status="completed",
        summary="模型本轮已完成，未产生可展示的进展正文。",
        agent_ref=agent_ref,
        agent_name=agent_name,
    )


def _load_tool_terminal_draft(
    *,
    task_store: TaskExecutionStore,
    execution_id: str,
    attempt_ref: str,
    prepared,
    cursor: StepExecutionCursor,
    source_key: str,
    occurred_at_unix_ms: int,
    agent_ref: str,
    agent_name: str,
    indexed_events: tuple[LedgerEvent, ...],
) -> _EventDraft:
    binding = cursor.tool_terminal_binding
    if binding is None:
        return _EventDraft(
            source_key=source_key,
            occurred_at_unix_ms=occurred_at_unix_ms,
            kind=TranscriptEventKind.TOOL,
            status="detail_unavailable",
            summary="工具执行已结束；该旧版记录没有可展示的安全结果。",
            agent_ref=agent_ref,
            agent_name=agent_name,
        )
    projection = read_compact_tool_transcript_projection(
        task_store=task_store,
        execution_id=execution_id,
        attempt_ref=attempt_ref,
        expected_owner=prepared.step.owner,
        expected_ui_artifact=binding.ui_projection_artifact,
        expected_projected_result_sha256=binding.projected_result_sha256,
        expected_pair_sha256=binding.call_result_pair_sha256,
        indexed_events=indexed_events,
    )
    result = binding.result
    facts: list[tuple[str, str | int | bool]] = [
        ("attempt_state", result.attempt_state.value),
        ("disposition", result.disposition.value),
        ("outcome_known", result.outcome_known),
        ("retryable", result.retryable),
    ]
    if result.executed is not None:
        facts.append(("executed", result.executed))
    if result.effect is not None:
        facts.append(("effect", result.effect))
    if result.error is not None:
        facts.append(("error_code", result.error.code))
    if projection is None:
        status = "detail_unavailable"
        summary = "工具执行已结束；该记录没有可展示的安全结果。"
    else:
        facts.insert(0, ("tool_name", projection.tool_name))
        facts.append(("detail_available", projection.detail_available))
        if projection.preview is not None:
            facts.append(("preview", projection.preview))
        if projection.source_count is not None:
            facts.append(("source_count", projection.source_count))
        if projection.document_heading is not None:
            facts.append(("document_heading", projection.document_heading))
        if projection.direct_read_limitation is not None:
            facts.append(("direct_read_limitation", projection.direct_read_limitation))
        status = result.attempt_state.value
        summary = (
            f"工具 {projection.tool_name} 已执行完成。"
            if projection.detail_available
            else f"工具 {projection.tool_name} 已结束；详细结果不可用。"
        )
    return _EventDraft(
        source_key=source_key,
        occurred_at_unix_ms=occurred_at_unix_ms,
        kind=(TranscriptEventKind.ERROR if result.error is not None else TranscriptEventKind.TOOL),
        status=status,
        summary=summary,
        facts=tuple(facts),
        agent_ref=agent_ref,
        agent_name=agent_name,
    )


def _child_turn_content(fact) -> tuple[str, str, TranscriptEventKind, str]:
    turn = fact.turn
    if turn is None:
        if fact.protocol_error is None or fact.transcript.correction is None:
            raise ChildRuntimeCorruptionError(
                "Child transcript protocol failure lacks its correction"
            )
        return (
            "protocol_correction",
            fact.transcript.correction,
            TranscriptEventKind.ERROR,
            "protocol_invalid",
        )
    if turn.action is ChildTurnAction.CONTINUE and turn.message is not None:
        return "message", turn.message, TranscriptEventKind.ASSISTANT, "progress"
    if turn.action is ChildTurnAction.COMPLETE and turn.result is not None:
        return "result", turn.result, TranscriptEventKind.ASSISTANT, "completed"
    if turn.action is ChildTurnAction.FAIL and turn.error is not None:
        return "error", turn.error, TranscriptEventKind.ERROR, "failed"
    raise ChildRuntimeCorruptionError(
        "Child transcript turn has no safe displayable content"
    )


def _indexed_child_turn_content(payload: Mapping[str, JsonValue]) -> tuple[str, ...]:
    turn = payload.get("turn")
    if isinstance(turn, Mapping):
        action = turn.get("action")
        field = {
            ChildTurnAction.CONTINUE.value: "message",
            ChildTurnAction.COMPLETE.value: "result",
            ChildTurnAction.FAIL.value: "error",
        }.get(action)
        if field is None:
            if action == ChildTurnAction.TOOL_CALL.value:
                return ()
            raise ChildRuntimeCorruptionError(
                "Child transcript turn action is invalid"
            )
        value = turn.get(field)
    else:
        transcript = payload.get("transcript")
        value = (
            transcript.get("correction")
            if isinstance(transcript, Mapping)
            and isinstance(payload.get("protocol_error"), str)
            else None
        )
    if not isinstance(value, str) or not value.strip():
        raise ChildRuntimeCorruptionError(
            "Child transcript indexed content is invalid"
        )
    return _text_chunks(value)


def _load_child_turn_draft(
    *,
    state: _ChildRuntimeState,
    generation: int,
    turn_index: int,
    chunk_index: int,
    source_key: str,
    occurred_at_unix_ms: int,
    agent_ref: str,
    agent_name: str,
) -> _EventDraft:
    fact = next(
        (
            item
            for item in state.turns
            if item.transcript.turn_index == turn_index
        ),
        None,
    )
    if fact is None or fact.identity.generation != generation:
        raise ChildRuntimeCorruptionError(
            "Child transcript turn is absent from its verified runtime"
        )
    content_kind, content, kind, status = _child_turn_content(fact)
    chunks = _text_chunks(content)
    if chunk_index >= len(chunks):
        raise ChildRuntimeCorruptionError(
            "Child transcript chunk index changed during hydration"
        )
    facts: list[tuple[str, str | int | bool]] = [
        ("runtime_generation", generation),
        ("turn_index", turn_index),
        ("content_kind", content_kind),
        ("chunk_index", chunk_index),
        ("chunk_count", len(chunks)),
    ]
    if fact.turn is not None:
        facts.append(("action", fact.turn.action.value))
    if fact.protocol_error is not None:
        facts.append(("failure_code", fact.protocol_error))
    return _EventDraft(
        source_key=source_key,
        occurred_at_unix_ms=occurred_at_unix_ms,
        kind=kind,
        status=status,
        summary=chunks[chunk_index],
        summary_truncated=len(chunks) > 1,
        preserve_summary_boundaries=True,
        facts=tuple(facts),
        agent_ref=agent_ref,
        agent_name=agent_name,
    )


def _load_child_tool_intent_draft(
    *,
    state: _ChildRuntimeState,
    generation: int,
    turn_index: int,
    source_key: str,
    occurred_at_unix_ms: int,
    agent_ref: str,
    agent_name: str,
) -> _EventDraft:
    fact = next(
        (item for item in state.tool_intents if item.intent.turn_index == turn_index),
        None,
    )
    if fact is None or fact.identity.generation != generation:
        raise ChildRuntimeCorruptionError(
            "Child transcript tool intent is absent from its verified runtime"
        )
    return _EventDraft(
        source_key=source_key,
        occurred_at_unix_ms=occurred_at_unix_ms,
        kind=TranscriptEventKind.TOOL,
        status="requested",
        summary="子智能体已请求调用工具。",
        facts=(
            ("runtime_generation", generation),
            ("turn_index", turn_index),
            ("tool_ref", fact.intent.call.tool_ref),
            ("detail_available", False),
        ),
        agent_ref=agent_ref,
        agent_name=agent_name,
    )


def _child_tool_projection(
    *,
    task_store: TaskExecutionStore,
    execution_id: str,
    assignment: ChildAssignment,
    intent,
    indexed_events: tuple[LedgerEvent, ...],
):
    expected_owner = AgentExecutionOwner(
        task_execution_id=execution_id,
        identity=assignment.child_identity,
        parent_main_agent=assignment.parent_main_agent.as_ref(),
        assignment_id=assignment.assignment_id,
    )
    compact: (
        _B09CompactToolAttemptSnapshotFact
        | _B09ReferencedToolAttemptSnapshotFact
        | None
    ) = None
    referenced_authority_artifact = None
    authority_cache = {}
    for event in indexed_events:
        if (
            event.event_type != "b09.tool_attempt.snapshot"
            or event.task_execution_id != execution_id
            or event.agent_owner != expected_owner.identity.as_ref()
        ):
            raise ToolGatewayError(
                "Child transcript tool projection contains a foreign event"
            )
        schema_version = event.payload.get("schema_version")
        if schema_version not in {"2.0", "3.0"}:
            continue
        try:
            candidate = (
                _B09CompactToolAttemptSnapshotFact.model_validate_json(
                    canonical_json_bytes(event.payload)
                )
                if schema_version == "2.0"
                else _B09ReferencedToolAttemptSnapshotFact.model_validate_json(
                    canonical_json_bytes(event.payload)
                )
            )
        except ValueError as error:
            raise ToolGatewayError(
                "Child transcript compact tool projection is invalid"
            ) from error
        if isinstance(candidate, _B09CompactToolAttemptSnapshotFact):
            invocation = candidate.record.invocation
        else:
            if (
                candidate.execution_id != execution_id
                or candidate.attempt_ref != intent.attempt_ref
            ):
                raise ToolGatewayError(
                    "Child transcript referenced authority conflicts with its B08 intent"
                )
            if (
                referenced_authority_artifact is not None
                and candidate.authority_artifact != referenced_authority_artifact
            ):
                raise ToolGatewayError(
                    "Child transcript tool Attempt rewrote its authority artifact"
                )
            referenced_authority_artifact = candidate.authority_artifact
            try:
                authority = _read_b09_tool_attempt_authority(
                    store=task_store,
                    execution_id=execution_id,
                    artifact=candidate.authority_artifact,
                    authority_cache=authority_cache,
                )
            except StoreError as error:
                raise ToolGatewayError(
                    "Child transcript referenced authority is unavailable"
                ) from error
            if (
                authority.execution_id != execution_id
                or authority.attempt_ref != intent.attempt_ref
            ):
                raise ToolGatewayError(
                    "Child transcript referenced authority belongs to another task"
                )
            invocation = authority.invocation
        if (
            invocation.execution_id != execution_id
            or invocation.owner != expected_owner
            or invocation.attempt_ref != intent.attempt_ref
            or invocation.step_id != intent.step_id
            or invocation.generation != intent.task_generation
            or invocation.descriptor_ref != intent.call.tool_ref
            or invocation.arguments != intent.call.arguments
        ):
            raise ToolGatewayError(
                "Child transcript tool projection conflicts with its B08 intent"
            )
        compact = candidate
    if compact is None or compact.record.call_result_pair is None:
        return None
    record = compact.record
    ui = record.projected_result.artifact_bundle.ui_diagnostic
    return read_compact_tool_transcript_projection(
        task_store=task_store,
        execution_id=execution_id,
        attempt_ref=intent.attempt_ref,
        expected_owner=expected_owner,
        expected_ui_artifact=ui.artifact,
        expected_projected_result_sha256=(
            record.projected_result.projected_result_sha256
        ),
        expected_pair_sha256=record.call_result_pair.pair_sha256,
        indexed_events=indexed_events,
        _authority_cache=authority_cache,
    )


def _load_child_tool_result_draft(
    *,
    task_store: TaskExecutionStore,
    execution_id: str,
    assignment: ChildAssignment,
    state: _ChildRuntimeState,
    generation: int,
    turn_index: int,
    source_key: str,
    occurred_at_unix_ms: int,
    agent_ref: str,
    agent_name: str,
    indexed_events: tuple[LedgerEvent, ...],
) -> _EventDraft:
    intent_fact = next(
        (item for item in state.tool_intents if item.intent.turn_index == turn_index),
        None,
    )
    result_fact = next(
        (item for item in state.tool_results if item.turn_index == turn_index),
        None,
    )
    if (
        intent_fact is None
        or result_fact is None
        or intent_fact.identity.generation != generation
        or result_fact.identity.generation != generation
        or result_fact.attempt_ref != intent_fact.intent.attempt_ref
    ):
        raise ChildRuntimeCorruptionError(
            "Child transcript tool result lacks its exact B08 intent"
        )
    projection = _child_tool_projection(
        task_store=task_store,
        execution_id=execution_id,
        assignment=assignment,
        intent=intent_fact.intent,
        indexed_events=indexed_events,
    )
    facts: list[tuple[str, str | int | bool]] = [
        ("runtime_generation", generation),
        ("turn_index", turn_index),
        ("tool_ref", intent_fact.intent.call.tool_ref),
        ("detail_available", projection is not None and projection.detail_available),
    ]
    if projection is None:
        status = "detail_unavailable"
        summary = "子智能体的工具调用已结束；安全结果详情不可用。"
    else:
        facts.append(("tool_name", projection.tool_name))
        if projection.preview is not None:
            facts.append(("preview", projection.preview))
        if projection.source_count is not None:
            facts.append(("source_count", projection.source_count))
        if projection.document_heading is not None:
            facts.append(("document_heading", projection.document_heading))
        if projection.direct_read_limitation is not None:
            facts.append(("direct_read_limitation", projection.direct_read_limitation))
        status = projection.status
        summary = (
            f"子智能体调用工具 {projection.tool_name} 已完成。"
            if projection.detail_available
            else f"子智能体调用工具 {projection.tool_name} 已结束；详细结果不可用。"
        )
    return _EventDraft(
        source_key=source_key,
        occurred_at_unix_ms=occurred_at_unix_ms,
        kind=TranscriptEventKind.TOOL,
        status=status,
        summary=summary,
        facts=tuple(facts),
        agent_ref=agent_ref,
        agent_name=agent_name,
    )


def _live_candidates(
    *,
    task_store: TaskExecutionStore,
    lifecycle: LifecycleController,
    execution_ref: str,
    execution_id: str,
    locale: DisplayLanguage,
) -> list[_EventCandidate]:
    view = lifecycle.read_lifecycle_view(execution_id)
    fold = B05EventCodec(b05_event_registry()).read_fold(lifecycle, execution_id)
    main_ref, main_name = _main_identity(execution_ref, view, locale)
    candidates: list[_EventCandidate] = [
        _direct_candidate((0, 0, 0), _EventDraft(
            source_key="task-created",
            occurred_at_unix_ms=view.task_execution.created_at_unix_ms,
            kind=TranscriptEventKind.LIFECYCLE,
            status="created",
            summary="任务已进入工作台。",
            agent_ref=main_ref,
            agent_name=main_name,
        ))
    ]
    prepared_by_step = {}
    latest_cursor_by_attempt: dict[str, StepExecutionCursor] = {}
    tool_event_index: list[dict[str, tuple[LedgerEvent, ...]] | None] = [None]

    def indexed_tool_events(attempt_ref: str) -> tuple[LedgerEvent, ...]:
        if tool_event_index[0] is None:
            tool_event_index[0] = index_compact_tool_transcript_events(
                task_store=task_store,
                execution_id=execution_id,
            )
        indexed = tool_event_index[0]
        assert indexed is not None
        return indexed.get(attempt_ref, ())

    for item in fold.decoded_events:
        body = item.body
        if isinstance(body, StepPreparedEventData):
            prepared_by_step[body.prepared.step.step_id] = body.prepared
        elif (
            isinstance(body, StepCursorEventData)
            and body.cursor.kind
            in {
                CursorKind.PROVIDER_INTENT,
                CursorKind.PROVIDER_COMPLETED,
                CursorKind.PROVIDER_OUTCOME_UNKNOWN,
            }
        ):
            current = latest_cursor_by_attempt.get(body.cursor.attempt_id)
            if current is None or body.cursor.cursor_revision > current.cursor_revision:
                latest_cursor_by_attempt[body.cursor.attempt_id] = body.cursor

    for item in fold.decoded_events:
        body = item.body
        order = (item.record.transaction_sequence, item.record.event_index, 0)
        if isinstance(body, StepPreparedEventData):
            prepared = body.prepared
            draft = _EventDraft(
                source_key=f"b05:{item.envelope.event_sha256}:prepared",
                occurred_at_unix_ms=item.record.occurred_at_unix_ms,
                kind=TranscriptEventKind.LIFECYCLE,
                status="step_prepared",
                summary="智能体已准备下一步。",
                facts=(("generation", prepared.step.generation),),
                agent_ref=main_ref,
                agent_name=main_name,
            )
            candidates.append(_direct_candidate(order, draft))
            continue
        if not isinstance(body, StepCursorEventData):
            continue
        cursor = body.cursor
        attempt_ref = cursor.attempt_id
        prepared = prepared_by_step.get(cursor.step_id)
        if prepared is None:
            raise ValueError("B05 transcript cursor lacks its prepared Step")
        if cursor.kind is CursorKind.PROVIDER_INTENT:
            candidates.append(_direct_candidate(order, _EventDraft(
                source_key=f"b05:{item.envelope.event_sha256}:provider-intent",
                occurred_at_unix_ms=item.record.occurred_at_unix_ms,
                kind=TranscriptEventKind.PROVIDER,
                status="requested",
                summary="模型调用已排队。",
                agent_ref=main_ref,
                agent_name=main_name,
            )))
            latest = latest_cursor_by_attempt[attempt_ref]
            provider_facts = read_provider_attempt_transcript_facts(
                task_store=task_store,
                prepared=prepared,
                cursor=latest,
            )
            for provider_fact in provider_facts:
                draft = _provider_fact_draft(
                    source_prefix=f"provider:{attempt_ref}",
                    fact=provider_fact,
                    agent_ref=main_ref,
                    agent_name=main_name,
                )
                candidates.append(_direct_candidate(
                    (order[0], order[1], provider_fact.source_sequence), draft
                ))
            continue
        if cursor.kind in {
            CursorKind.PROVIDER_COMPLETED,
            CursorKind.PROVIDER_OUTCOME_UNKNOWN,
        }:
            source_key = f"provider:{attempt_ref}:assistant-turn"
            candidates.append(_EventCandidate(
                order_key=order,
                source_key=source_key,
                load=lambda prepared=prepared, cursor=cursor, source_key=source_key,
                occurred_at=item.record.occurred_at_unix_ms: _load_assistant_turn_draft(
                    task_store=task_store,
                    prepared=prepared,
                    cursor=cursor,
                    source_key=source_key,
                    occurred_at_unix_ms=occurred_at,
                    agent_ref=main_ref,
                    agent_name=main_name,
                ),
            ))
            continue
        if cursor.kind is CursorKind.TOOL_INTENT:
            candidates.append(_direct_candidate(order, _EventDraft(
                source_key=f"b05:{item.envelope.event_sha256}:tool-intent",
                occurred_at_unix_ms=item.record.occurred_at_unix_ms,
                kind=TranscriptEventKind.TOOL,
                status="requested",
                summary="智能体已请求调用工具。",
                agent_ref=main_ref,
                agent_name=main_name,
            )))
            continue
        if cursor.kind not in {
            CursorKind.TOOL_COMPLETED,
            CursorKind.TOOL_OUTCOME_UNKNOWN,
        }:
            continue
        source_key = f"b05:{item.envelope.event_sha256}:tool-terminal"
        candidates.append(_EventCandidate(
            order_key=order,
            source_key=source_key,
            load=lambda attempt_ref=attempt_ref, prepared=prepared, cursor=cursor,
            source_key=source_key, occurred_at=item.record.occurred_at_unix_ms:
            _load_tool_terminal_draft(
                task_store=task_store,
                execution_id=execution_id,
                attempt_ref=attempt_ref,
                prepared=prepared,
                cursor=cursor,
                source_key=source_key,
                occurred_at_unix_ms=occurred_at,
                agent_ref=main_ref,
                agent_name=main_name,
                indexed_events=indexed_tool_events(attempt_ref),
            ),
        ))

    assignments = {item.assignment_id: item for item in view.child_assignments}
    assignment_anchors: dict[str, tuple[int, int]] = {}
    for transaction in task_store.read_transactions(execution_id):
        for event_index, event in enumerate(transaction.events):
            if event.event_type != CHILD_ASSIGNMENT_SNAPSHOT_EVENT:
                continue
            assignment_id = event.payload.get("assignment_id")
            if (
                isinstance(assignment_id, str)
                and assignment_id in assignments
                and assignment_id not in assignment_anchors
            ):
                assignment_anchors[assignment_id] = (
                    transaction.sequence,
                    event_index,
                )

    child_state_cache: dict[str, _ChildRuntimeState] = {}

    def child_state(index, assignment: ChildAssignment) -> _ChildRuntimeState:
        key = index.identity.identity_sha256
        state = child_state_cache.get(key)
        if state is None:
            state = hydrate_known_child_runtime_transcript(
                index=index,
                assignment=assignment,
            )
            child_state_cache[key] = state
        return state

    for assignment in view.child_assignments:
        if assignment.current_generation == 0:
            continue
        anchor = assignment_anchors.get(assignment.assignment_id)
        if anchor is None:
            raise ChildRuntimeCorruptionError(
                "Child transcript assignment lacks its Task-ledger anchor"
            )
        child_ref = _agent_ref(execution_ref, assignment.child_identity)
        child_name = assignment.child_name_lease.name_snapshot.display_name(locale)
        for generation in range(1, assignment.current_generation + 1):
            child_index = read_known_child_runtime_transcript_index(
                task_store=task_store,
                assignment=assignment,
                generation=generation,
            )
            if child_index is None:
                identity_sha256 = canonical_sha256(
                    {
                        "execution_id": assignment.task_execution_id,
                        "assignment_id": assignment.assignment_id,
                        "generation": generation,
                    }
                )
                declares_item = getattr(
                    task_store,
                    "_retained_history_declares_auxiliary_item",
                    None,
                )
                if callable(declares_item) and declares_item(
                    "v2_child_runtime",
                    identity_sha256,
                ):
                    raise ChildRuntimeCorruptionError(
                        "Retained Child transcript declared by its immutable "
                        "manifest is missing"
                    )
                continue
            for transaction in child_index.transactions:
                event = transaction.events[0]
                payload = event.payload
                base_order = (
                    generation * 1_000_000_000
                    + transaction.sequence * 100_000
                )
                source_prefix = (
                    f"b08:{child_index.identity.identity_sha256}:"
                    f"{event.payload_sha256}"
                )
                if event.event_type == "b08.child_runtime.turn_recorded":
                    transcript = payload.get("transcript")
                    turn_index = (
                        transcript.get("turn_index")
                        if isinstance(transcript, Mapping)
                        else None
                    )
                    if type(turn_index) is not int or turn_index < 0:
                        raise ChildRuntimeCorruptionError(
                            "Child transcript turn index is invalid"
                        )
                    chunks = _indexed_child_turn_content(payload)
                    for chunk_index in range(len(chunks)):
                        source_key = (
                            f"{source_prefix}:turn:{turn_index}:chunk:{chunk_index}"
                        )
                        candidates.append(_EventCandidate(
                            order_key=(
                                anchor[0],
                                anchor[1],
                                base_order + 30_000 + chunk_index,
                            ),
                            source_key=source_key,
                            load=lambda child_index=child_index,
                            assignment=assignment, generation=generation,
                            turn_index=turn_index, chunk_index=chunk_index,
                            source_key=source_key,
                            agent_ref=child_ref, agent_name=child_name,
                            occurred_at=event.occurred_at_unix_ms:
                            _load_child_turn_draft(
                                state=child_state(child_index, assignment),
                                generation=generation,
                                turn_index=turn_index,
                                chunk_index=chunk_index,
                                source_key=source_key,
                                occurred_at_unix_ms=occurred_at,
                                agent_ref=agent_ref,
                                agent_name=agent_name,
                            ),
                        ))
                    continue
                if event.event_type == "b08.child_runtime.tool_intent_recorded":
                    intent = payload.get("intent")
                    turn_index = (
                        intent.get("turn_index")
                        if isinstance(intent, Mapping)
                        else None
                    )
                    if type(turn_index) is not int or turn_index < 0:
                        raise ChildRuntimeCorruptionError(
                            "Child transcript tool-intent index is invalid"
                        )
                    source_key = f"{source_prefix}:tool-intent:{turn_index}"
                    candidates.append(_EventCandidate(
                        order_key=(anchor[0], anchor[1], base_order + 10_000),
                        source_key=source_key,
                        load=lambda child_index=child_index,
                        assignment=assignment, generation=generation,
                        turn_index=turn_index, source_key=source_key,
                        agent_ref=child_ref, agent_name=child_name,
                        occurred_at=event.occurred_at_unix_ms:
                        _load_child_tool_intent_draft(
                            state=child_state(child_index, assignment),
                            generation=generation,
                            turn_index=turn_index,
                            source_key=source_key,
                            occurred_at_unix_ms=occurred_at,
                            agent_ref=agent_ref,
                            agent_name=agent_name,
                        ),
                    ))
                    continue
                if event.event_type == "b08.child_runtime.tool_result_recorded":
                    turn_index = payload.get("turn_index")
                    attempt_ref = payload.get("attempt_ref")
                    if (
                        type(turn_index) is not int
                        or turn_index < 0
                        or not isinstance(attempt_ref, str)
                    ):
                        raise ChildRuntimeCorruptionError(
                            "Child transcript tool-result index is invalid"
                        )
                    source_key = f"{source_prefix}:tool-result:{turn_index}"
                    candidates.append(_EventCandidate(
                        order_key=(anchor[0], anchor[1], base_order + 20_000),
                        source_key=source_key,
                        load=lambda child_index=child_index,
                        assignment=assignment, generation=generation,
                        turn_index=turn_index, source_key=source_key,
                        agent_ref=child_ref, agent_name=child_name,
                        occurred_at=event.occurred_at_unix_ms,
                        attempt_ref=attempt_ref:
                        _load_child_tool_result_draft(
                            task_store=task_store,
                            execution_id=execution_id,
                            assignment=assignment,
                            state=child_state(child_index, assignment),
                            generation=generation,
                            turn_index=turn_index,
                            source_key=source_key,
                            occurred_at_unix_ms=occurred_at,
                            agent_ref=agent_ref,
                            agent_name=agent_name,
                            indexed_events=indexed_tool_events(attempt_ref),
                        ),
                    ))

    for child in view.child_results:
        child_ref = _agent_ref(execution_ref, child.child_identity)
        recommendations = _joined_text(child.parent_plan_recommendations)
        unresolved = _joined_text(child.unresolved_items)
        facts: list[tuple[str, str | int | bool]] = [
            ("terminal_disposition", child.terminal_disposition.value),
            ("report_missing", child.report_missing),
        ]
        if recommendations is not None:
            facts.append(("recommendations", recommendations))
        if unresolved is not None:
            facts.append(("unresolved", unresolved))
        draft = _EventDraft(
            source_key=f"child:{child.child_result_record_id}",
            occurred_at_unix_ms=child.committed_at_unix_ms,
            kind=TranscriptEventKind.CHILD,
            status=child.terminal_disposition.value,
            summary=child.conclusion_summary,
            facts=tuple(facts),
            agent_ref=child_ref,
            agent_name=child.child_name_snapshot.display_name(locale),
        )
        candidates.append(_direct_candidate(
            (child.committed_sequence, 100_000, 0), draft
        ))
    return candidates


def _final_candidates(
    *,
    execution_ref: str,
    record: FinalLedgerRecord,
    locale: DisplayLanguage,
    cleaned: bool,
) -> list[_EventCandidate]:
    main_ref = _agent_ref(execution_ref, record.main_agent.identity)
    main_name = record.main_agent.name_snapshot.display_name(locale)
    candidates: list[_EventCandidate] = []
    order_base = record.last_ledger_sequence + 1
    if cleaned:
        candidates.append(_direct_candidate((order_base, 0, 0), _EventDraft(
            source_key=f"cleaned:{record.final_record_id}",
            occurred_at_unix_ms=record.finalized_at_unix_ms,
            kind=TranscriptEventKind.HISTORY,
            status="source_unavailable",
            summary=(
                "任务完成后的辅助运行记录已清理，详细过程来源现不可用。"
            ),
            facts=(("history_state", "cleaned"),),
            agent_ref=main_ref,
            agent_name=main_name,
        )))
        for index, child in enumerate(record.child_contributions):
            candidates.append(_direct_candidate((order_base, 1, index), _EventDraft(
                source_key=f"final-child:{child.assignment_id}",
                occurred_at_unix_ms=record.finalized_at_unix_ms,
                kind=TranscriptEventKind.CHILD,
                status=child.terminal_disposition.value,
                summary=child.conclusion_summary,
                facts=(
                    ("terminal_disposition", child.terminal_disposition.value),
                    ("parent_review", child.parent_review.value),
                    ("report_missing", child.report_missing),
                ),
                agent_ref=_agent_ref(execution_ref, child.child_identity),
                agent_name=child.child_name_snapshot.display_name(locale),
            )))
    for index, error in enumerate(record.errors):
        candidates.append(_direct_candidate((order_base, 2, index), _EventDraft(
            source_key=f"final-error:{index}:{error.error_ref}",
            occurred_at_unix_ms=record.finalized_at_unix_ms,
            kind=TranscriptEventKind.ERROR,
            status="failed",
            summary=error.sanitized_summary,
            facts=(("error_code", error.code), ("retryable", error.retryable)),
            agent_ref=main_ref,
            agent_name=main_name,
        )))
    candidates.append(_direct_candidate((order_base, 3, 0), _EventDraft(
        source_key=f"terminal:{record.final_record_id}",
        occurred_at_unix_ms=record.finalized_at_unix_ms,
        kind=TranscriptEventKind.TERMINAL,
        status=record.terminal_disposition.value,
        summary=record.terminal_reason,
        facts=(
            ("terminal_disposition", record.terminal_disposition.value),
            ("acceptance_coverage_verified", record.acceptance_coverage_verified),
            ("required_evidence_committed", record.required_evidence_committed),
            (
                "structured_self_review_committed",
                record.structured_self_review_committed,
            ),
        ),
        agent_ref=main_ref,
        agent_name=main_name,
    )))
    return candidates


def _cursor_scope_sha256(caller_scope_sha256: str, execution_ref: str) -> str:
    return canonical_sha256({
        "kind": "workbench-control-task-transcript-scope.v1",
        "caller_scope_sha256": caller_scope_sha256,
        "execution_ref": execution_ref,
    })


def _cursor(
    caller_scope_sha256: str,
    execution_ref: str,
    marker_sha256: str,
) -> str:
    return (
        "cursor:"
        + _cursor_scope_sha256(caller_scope_sha256, execution_ref)
        + ":"
        + marker_sha256
    )


def _prefix_markers(
    *,
    scope_sha256: str,
    event_ids: tuple[str, ...],
) -> tuple[str, ...]:
    marker = canonical_sha256({
        "kind": "workbench-control-task-transcript-cursor-seed.v2",
        "scope_sha256": scope_sha256,
    })
    markers: list[str] = []
    for event_id in event_ids:
        marker = canonical_sha256({
            "kind": "workbench-control-task-transcript-cursor-step.v2",
            "scope_sha256": scope_sha256,
            "prior_marker_sha256": marker,
            "event_id": event_id,
        })
        markers.append(marker)
    return tuple(markers)


def _page_from_candidates(
    *,
    request: StandardControlTaskTranscriptRequest,
    caller_scope_sha256: str,
    candidates: list[_EventCandidate],
    disposition: TaskLookupDisposition,
    history_state: TranscriptHistoryState,
) -> StandardControlTaskTranscriptResponse:
    ordered = sorted(candidates, key=lambda item: (item.order_key, item.source_key))
    event_ids = tuple(
        _event_id(request.execution_ref, item.source_key) for item in ordered
    )
    expected_scope = _cursor_scope_sha256(caller_scope_sha256, request.execution_ref)
    prefix_markers = _prefix_markers(
        scope_sha256=expected_scope,
        event_ids=event_ids,
    )
    start = 0
    reset_required = False
    if request.cursor is not None:
        _prefix, scope_sha256, marker = request.cursor.split(":", maxsplit=2)
        if scope_sha256 != expected_scope:
            raise StandardPortProtocolError(StandardPortError(
                code="control_port_request_invalid",
                message="Transcript cursor does not belong to this caller and Task.",
                retryable=False,
            ))
        match = next(
            (
                index for index, prefix_marker in enumerate(prefix_markers)
                if prefix_marker == marker
            ),
            None,
        )
        if match is None:
            reset_required = True
        else:
            start = match + 1
    page_list: list[StandardTranscriptEvent] = []
    page_bytes = 2
    last_index: int | None = None
    for index, candidate in enumerate(
        ordered[start : start + request.limit],
        start=start,
    ):
        event = _materialize_event(
            request.execution_ref,
            index + 1,
            candidate.load(),
        )
        encoded_size = len(canonical_json_bytes(event)) + int(bool(page_list))
        if page_list and page_bytes + encoded_size > _PAGE_BYTES_LIMIT:
            break
        page_list.append(event)
        page_bytes += encoded_size
        last_index = index
    page = tuple(page_list)
    if page:
        assert last_index is not None
        next_cursor = _cursor(
            caller_scope_sha256,
            request.execution_ref,
            prefix_markers[last_index],
        )
    elif request.cursor is not None and not reset_required:
        next_cursor = request.cursor
    else:
        next_cursor = None
    return StandardControlTaskTranscriptResponse(
        execution_ref=request.execution_ref,
        disposition=disposition,
        history_state=history_state,
        events=page,
        next_cursor=next_cursor,
        head_event_id=event_ids[-1],
        reset_required=reset_required,
        error=None,
    )


def build_task_transcript(
    *,
    request: StandardControlTaskTranscriptRequest,
    caller_scope_sha256: str,
    task_store: TaskExecutionStore,
    lifecycle: LifecycleController,
    execution_id: str,
    final_record: FinalLedgerRecord | None,
    locale: DisplayLanguage,
) -> StandardControlTaskTranscriptResponse:
    """Build one real, safe transcript page from currently retained authorities."""

    active_store = task_store
    active_lifecycle = lifecycle
    history_state = TranscriptHistoryState.LIVE
    if final_record is not None and not task_store.has_live_task(execution_id):
        open_retained = getattr(task_store, "open_retained_history_store", None)
        retained_store = (
            open_retained(final_record) if callable(open_retained) else None
        )
        if retained_store is None:
            candidates = _final_candidates(
                execution_ref=request.execution_ref,
                record=final_record,
                locale=locale,
                cleaned=True,
            )
            return _page_from_candidates(
                request=request,
                caller_scope_sha256=caller_scope_sha256,
                candidates=candidates,
                disposition=TaskLookupDisposition.FINAL,
                history_state=TranscriptHistoryState.CLEANED,
            )
        active_store = retained_store
        active_lifecycle = LifecycleController(retained_store)
    with active_store.read_scope(execution_id):
        candidates = _live_candidates(
            task_store=active_store,
            lifecycle=active_lifecycle,
            execution_ref=request.execution_ref,
            execution_id=execution_id,
            locale=locale,
        )
        if final_record is not None:
            candidates.extend(_final_candidates(
                execution_ref=request.execution_ref,
                record=final_record,
                locale=locale,
                cleaned=False,
            ))
        return _page_from_candidates(
            request=request,
            caller_scope_sha256=caller_scope_sha256,
            candidates=candidates,
            disposition=(
                TaskLookupDisposition.FINAL
                if final_record is not None
                else TaskLookupDisposition.ACTIVE
            ),
            history_state=history_state,
        )


def unavailable_task_transcript(
    *,
    request: StandardControlTaskTranscriptRequest,
    final: bool,
    read_failure: StandardTranscriptReadFailure | None = None,
) -> StandardControlTaskTranscriptResponse:
    return StandardControlTaskTranscriptResponse(
        execution_ref=request.execution_ref,
        disposition=(
            TaskLookupDisposition.FINAL if final else TaskLookupDisposition.ACTIVE
        ),
        history_state=TranscriptHistoryState.UNAVAILABLE,
        events=(),
        next_cursor=None,
        head_event_id=None,
        reset_required=False,
        error=StandardPortError(
            code="control_transcript_unavailable",
            message="The retained Task transcript is temporarily unavailable.",
            retryable=True,
        ),
        read_failure=read_failure,
    )


TRANSCRIPT_READ_ERRORS = (
    B05Error,
    ChildRuntimeError,
    LifecycleError,
    ProviderRuntimeError,
    StoreError,
    ToolGatewayError,
    ValueError,
)


__all__ = [
    "TRANSCRIPT_READ_ERRORS",
    "build_task_transcript",
    "safe_transcript_read_failure",
    "unavailable_task_transcript",
]
