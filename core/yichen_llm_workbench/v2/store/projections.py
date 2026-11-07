from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from operator import index as integer_index
from typing import Literal

from pydantic import Field, JsonValue, TypeAdapter, model_validator
from typing_extensions import TypedDict

from ..contracts import (
    AgentSession,
    AgentSessionState,
    ChildAssignment,
    ChildDeliveryState,
    ChildResourceState,
    ChildResultRecord,
    ChildWorkDisposition,
    MainAgent,
    ParentReviewDisposition,
    TaskExecution,
    TaskLifecycleState,
    WorkbenchV2Contract,
    canonical_json_bytes,
    _thaw_json_containers,
)
from ..accepted_domain_payload import accepted_domain_payload, remember_domain_payload
from ..timing_diagnostics import record_probe_metric
from ..identity_contracts import (
    AgentKind,
    NameLeaseState,
    REFERENCE_PATTERN,
    SHA256_PATTERN,
)
from .events import (
    LIFECYCLE_COMMAND_COMMITTED_EVENT,
    LIFECYCLE_STATE_DELTA_EVENT,
    AGENT_SESSION_SNAPSHOT_EVENT,
    CHILD_RESULT_SNAPSHOT_EVENT,
    INBOX_CONSUMED_EVENT,
    INBOX_UPSERT_EVENT,
    MAIN_AGENT_SNAPSHOT_EVENT,
    TASK_SNAPSHOT_EVENT,
)
from .records import LedgerTransaction, STORE_SCHEMA_VERSION


MAX_PROJECTED_TIMELINE_EVENTS = 2_048
CHILD_ASSIGNMENT_SNAPSHOT_EVENT = "child_assignment.snapshot"


class ProjectionError(ValueError):
    pass


def _timeline_artifact_ref_ids(event) -> tuple[str, ...]:
    body = event.payload.get("body")
    if isinstance(body, Mapping) and (
        (
            event.event_type == "b05.step.projection_prepared"
            and body.get("body_ref") == "workbench:v2:b05-step-projection-prepared-reference"
            and body.get("schema_version") == "1.0"
        )
        or (
            event.event_type == "b05.step.prepared"
            and body.get("body_ref") == "workbench:v2:b05-step-prepared-reference"
            and body.get("schema_version") == "2.0"
        )
    ):
        # This display index is checked against B03 authority by the B05 codec.
        # Task projection stays a pure ledger fold, without artifact I/O.
        refs = body.get("artifact_ref_ids")
        if (
            not isinstance(refs, Sequence)
            or isinstance(refs, (str, bytes, bytearray))
            or any(not isinstance(ref, str) or not ref for ref in refs)
            or len(refs) > 512
            or len(set(refs)) != len(refs)
        ):
            raise ProjectionError("prepared artifact display index is invalid")
        return tuple(refs)
    return tuple(artifact.artifact_ref for artifact in event.artifact_refs)


_TASK_FIXED_FIELDS = frozenset({
    "schema_version", "execution_id", "external_task_ref", "caller_idempotency_key",
    "task_port_ref", "owner", "origin", "agent_authority_namespace", "main_agent_identity",
    "admission_task_settings_sha256", "goal", "acceptance_contract", "created_at_unix_ms",
})
_MAIN_FIXED_FIELDS = frozenset({
    "schema_version", "task_execution_id", "task_port_ref", "identity", "name_lease",
    "title_snapshot", "created_at_unix_ms",
})
_TASK_CHANGE_FIELDS = frozenset(TaskExecution.model_fields) - _TASK_FIXED_FIELDS
_MAIN_CHANGE_FIELDS = frozenset(MainAgent.model_fields) - _MAIN_FIXED_FIELDS
_TASK_CHANGES = TypeAdapter(TypedDict("_TaskChanges", {
    name: TaskExecution.model_fields[name].rebuild_annotation() for name in sorted(_TASK_CHANGE_FIELDS)
}, total=False))
_MAIN_CHANGES = TypeAdapter(TypedDict("_MainChanges", {
    name: MainAgent.model_fields[name].rebuild_annotation() for name in sorted(_MAIN_CHANGE_FIELDS)
}, total=False))
_LIFECYCLE_DELTA_LINEAGE = object()


class LifecycleCommandFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    command_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    operation: str = Field(min_length=1, max_length=96, pattern=r"^[a-z][a-z0-9]*(?:[._-][a-z0-9]+)*$")
    command_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    task: dict[str, JsonValue]
    main: dict[str, JsonValue]

    @model_validator(mode="after")
    def validate_changes(self):
        if (set(self.task) - (_TASK_CHANGE_FIELDS - {"ledger_sequence", "generation"})
                or set(self.main) - (_MAIN_CHANGE_FIELDS - {"current_generation"})):
            raise ValueError("command fact contains invalid or transaction-derived fields")
        return self


def lifecycle_command_changes(previous_task, previous_main, task, main) -> dict:
    changes = lifecycle_state_delta(previous_task, previous_main, task, main)
    changes["task"].pop("ledger_sequence", None)
    changes["task"].pop("generation", None)
    changes["main"].pop("current_generation", None)
    return changes


def remember_lifecycle_command(event, fact, previous_task, previous_main, task, main):
    remember_domain_payload(event, lineage=LifecycleCommandFact,
                            envelope=(previous_task, previous_main), body=(fact, task, main))
    return event


def lifecycle_command_fact(event):
    accepted = accepted_domain_payload(event, LifecycleCommandFact)
    if accepted is not None:
        return accepted.body[0]
    fact = _wire_validate(LifecycleCommandFact, event.payload)
    task_changes = _TASK_CHANGES.validate_json(canonical_json_bytes(fact.task), strict=True) if fact.task else {}
    main_changes = _MAIN_CHANGES.validate_json(canonical_json_bytes(fact.main), strict=True) if fact.main else {}
    remember_domain_payload(event, lineage=LifecycleCommandFact,
                            envelope=None, body=(fact, task_changes, main_changes))
    return fact


def _apply_lifecycle_command(state, event, transaction):
    if state.task_snapshot is None or state.main_snapshot is None:
        raise ProjectionError("lifecycle command precedes initial snapshots")
    fact = lifecycle_command_fact(event)
    accepted = accepted_domain_payload(event, LifecycleCommandFact)
    if (accepted.envelope is not None and accepted.envelope[0] is state.task_snapshot
            and accepted.envelope[1] is state.main_snapshot):
        _, task, main = accepted.body
    else:
        if accepted.envelope is None:
            _, task_changes, main_changes = accepted.body
        else:
            task_changes = _TASK_CHANGES.validate_json(canonical_json_bytes(fact.task), strict=True) if fact.task else {}
            main_changes = _MAIN_CHANGES.validate_json(canonical_json_bytes(fact.main), strict=True) if fact.main else {}
        task = state.task_snapshot.model_copy(update={
            **task_changes, "ledger_sequence": transaction.sequence, "generation": transaction.generation,
        })
        main = state.main_snapshot.model_copy(update={
            **main_changes, "current_generation": transaction.generation,
        })
    if (event.agent_owner != main.identity.as_ref() or task.ledger_sequence != transaction.sequence
            or task.generation != transaction.generation or main.current_generation != transaction.generation):
        raise ProjectionError("lifecycle command owner is invalid")
    state.task_snapshot, state.main_snapshot = task, main


def remember_lifecycle_delta(event, previous_task, previous_main, task, main):
    remember_domain_payload(
        event, lineage=_LIFECYCLE_DELTA_LINEAGE,
        envelope=(previous_task, previous_main), body=(task, main),
    )
    return event


def projection_event_value(model_type, event):
    accepted = accepted_domain_payload(event, model_type)
    if accepted is not None:
        return accepted.body
    value = _wire_validate(model_type, event.payload)
    remember_domain_payload(event, lineage=model_type, envelope=None, body=value)
    return value


def lifecycle_state_delta(previous_task, previous_main, task, main) -> dict:
    """Persist only changed fields; accepted immutable identities never enter a delta."""
    for old, new, fixed in ((previous_task, task, _TASK_FIXED_FIELDS),
                            (previous_main, main, _MAIN_FIXED_FIELDS)):
        if any(getattr(old, name) != getattr(new, name) for name in fixed):
            raise ProjectionError("lifecycle delta changed immutable aggregate facts")
    task_fields = {name for name in _TASK_CHANGE_FIELDS
                   if getattr(previous_task, name) != getattr(task, name)}
    main_fields = {name for name in _MAIN_CHANGE_FIELDS
                   if getattr(previous_main, name) != getattr(main, name)}
    return {"task": task.model_dump(mode="json", include=task_fields),
            "main": main.model_dump(mode="json", include=main_fields)}


def _apply_lifecycle_delta(state, event, transaction):
    if state.task_snapshot is None or state.main_snapshot is None:
        raise ProjectionError("lifecycle delta precedes initial snapshots")
    payload = event.payload
    if set(payload) != {"task", "main"}:
        raise ProjectionError("lifecycle delta shape is invalid")
    if (not isinstance(payload["task"], Mapping) or not isinstance(payload["main"], Mapping)
            or set(payload["task"]) - _TASK_CHANGE_FIELDS
            or set(payload["main"]) - _MAIN_CHANGE_FIELDS):
        raise ProjectionError("lifecycle delta contains invalid fields")
    accepted = accepted_domain_payload(event, _LIFECYCLE_DELTA_LINEAGE)
    if (accepted is not None and accepted.envelope is not None
            and accepted.envelope[0] is state.task_snapshot
            and accepted.envelope[1] is state.main_snapshot):
        task, main = accepted.body
    else:
        if accepted is not None and accepted.envelope is None:
            task_changes, main_changes = accepted.body
        else:
            task_changes = _TASK_CHANGES.validate_json(canonical_json_bytes(payload["task"]), strict=True) if payload["task"] else {}
            main_changes = _MAIN_CHANGES.validate_json(canonical_json_bytes(payload["main"]), strict=True) if payload["main"] else {}
            remember_domain_payload(event, lineage=_LIFECYCLE_DELTA_LINEAGE,
                                    envelope=None, body=(task_changes, main_changes))
        task = state.task_snapshot.model_copy(update=task_changes) if task_changes else state.task_snapshot
        main = state.main_snapshot.model_copy(update=main_changes) if main_changes else state.main_snapshot
    if (task.ledger_sequence != transaction.sequence or task.generation != transaction.generation
            or main.current_generation != transaction.generation
            or event.agent_owner != main.identity.as_ref()):
        raise ProjectionError("lifecycle delta fence or owner is invalid")
    state.task_snapshot, state.main_snapshot = task, main


class ProjectedTimelineEntry(WorkbenchV2Contract):
    event_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    event_type: str = Field(min_length=1, max_length=128)
    sequence: int = Field(ge=1)
    occurred_at_unix_ms: int = Field(ge=0)
    payload_sha256: str = Field(pattern=SHA256_PATTERN)
    artifact_refs: tuple[str, ...] = Field(default=(), max_length=512)


class InboxItem(WorkbenchV2Contract):
    inbox_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    inbox_kind: str = Field(
        min_length=1,
        max_length=96,
        pattern=r"^[a-z][a-z0-9_]*$",
    )
    payload: dict[str, JsonValue]
    committed_sequence: int = Field(ge=1)
    committed_at_unix_ms: int = Field(ge=0)


class InboxProjection(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    last_sequence: int = Field(ge=0)
    last_transaction_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    pending_items: tuple[InboxItem, ...] = Field(default=(), max_length=4_096)

    @model_validator(mode="after")
    def validate_watermark(self) -> "InboxProjection":
        if (self.last_sequence == 0) != (self.last_transaction_sha256 is None):
            raise ValueError("inbox projection watermark is invalid")
        ids = [item.inbox_id for item in self.pending_items]
        if len(set(ids)) != len(ids):
            raise ValueError("inbox projection IDs must be unique")
        return self


class TaskProjection(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    last_sequence: int = Field(ge=0)
    last_transaction_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    generation: int = Field(ge=0)
    task_execution: TaskExecution | None = None
    main_agent: MainAgent | None = None
    agent_sessions: tuple[AgentSession, ...] = Field(default=(), max_length=1_024)
    child_assignments: tuple[ChildAssignment, ...] = Field(
        default=(), max_length=100_000
    )
    child_results: tuple[ChildResultRecord, ...] = Field(default=(), max_length=1_024)
    timeline: tuple[ProjectedTimelineEntry, ...] = Field(
        default=(),
        max_length=MAX_PROJECTED_TIMELINE_EVENTS,
    )

    @model_validator(mode="after")
    def validate_projection(self) -> "TaskProjection":
        if (self.last_sequence == 0) != (self.last_transaction_sha256 is None):
            raise ValueError("task projection watermark is invalid")
        if (
            self.task_execution is not None
            and self.task_execution.execution_id != self.task_execution_id
        ):
            raise ValueError("task projection snapshot belongs to another task")
        if (
            self.main_agent is not None
            and self.main_agent.task_execution_id != self.task_execution_id
        ):
            raise ValueError("main Agent projection belongs to another task")
        session_ids = [item.session_id for item in self.agent_sessions]
        if len(set(session_ids)) != len(session_ids):
            raise ValueError("projected AgentSession IDs must be unique")
        assignment_ids = [item.assignment_id for item in self.child_assignments]
        if len(set(assignment_ids)) != len(assignment_ids):
            raise ValueError("projected ChildAssignment IDs must be unique")
        result_ids = [item.child_result_record_id for item in self.child_results]
        if len(set(result_ids)) != len(result_ids):
            raise ValueError("projected child result IDs must be unique")
        return self


_TASK_PROJECTION_ID = TypeAdapter(TaskProjection.model_fields["task_execution_id"].rebuild_annotation())


def _plain_payload(payload) -> dict[str, JsonValue]:
    decoded = _thaw_json_containers(payload)
    if not isinstance(decoded, dict):
        raise ProjectionError("ledger event payload must be a JSON object")
    return decoded


def _wire_validate(model_type, payload: dict[str, JsonValue]):
    return model_type.model_validate_json(canonical_json_bytes(payload))


def _validate_assignment_transition(
    previous: ChildAssignment,
    candidate: ChildAssignment,
) -> None:
    immutable_fields = (
        "schema_version",
        "created_by_controller",
        "assignment_id",
        "task_execution_id",
        "parent_main_agent",
        "child_identity",
        "delegated_objective",
        "completion_contract",
        "input_artifacts",
        "capability_subset_sha256",
        "budget_grant_id",
        "model_option_ref",
        "model_selection_reason",
        "private_route_fingerprint",
        "created_at_unix_ms",
    )
    if any(getattr(previous, field) != getattr(candidate, field) for field in immutable_fields):
        raise ProjectionError("ChildAssignment immutable facts changed")
    previous_lease = previous.child_name_lease
    candidate_lease = candidate.child_name_lease
    lease_immutable_fields = (
        "lease_id",
        "lease_kind",
        "agent",
        "name_snapshot",
        "task_execution_id",
        "parent_main_agent",
        "assignment_id",
        "reserved_at_unix_ms",
        "reserved_sequence",
    )
    if any(
        getattr(previous_lease, field) != getattr(candidate_lease, field)
        for field in lease_immutable_fields
    ):
        raise ProjectionError("ChildAssignment name lease immutable facts changed")
    if (
        previous_lease.state is NameLeaseState.RELEASED
        and candidate_lease != previous_lease
    ):
        raise ProjectionError("released ChildAssignment name lease was rewritten")
    work_order = {
        ChildWorkDisposition.STARTING: 0,
        ChildWorkDisposition.RUNNING: 1,
        ChildWorkDisposition.REPORTING: 2,
        ChildWorkDisposition.COMPLETED: 3,
        ChildWorkDisposition.FAILED: 3,
        ChildWorkDisposition.CANCELLED: 3,
        ChildWorkDisposition.LOST: 3,
    }
    delivery_order = {
        ChildDeliveryState.NONE: 0,
        ChildDeliveryState.COMMITTED: 1,
        ChildDeliveryState.NOTIFIED: 2,
        ChildDeliveryState.CONSUMED: 3,
        ChildDeliveryState.RECONCILED: 4,
    }
    resource_order = {
        ChildResourceState.RESERVED: 0,
        ChildResourceState.LEASED: 1,
        ChildResourceState.RELEASING: 2,
        ChildResourceState.RELEASED: 3,
    }
    if work_order[candidate.work_disposition] < work_order[previous.work_disposition]:
        raise ProjectionError("ChildAssignment work state regressed")
    if (
        work_order[previous.work_disposition] == 3
        and candidate.work_disposition is not previous.work_disposition
    ):
        raise ProjectionError("terminal ChildAssignment disposition changed")
    if delivery_order[candidate.delivery_state] < delivery_order[previous.delivery_state]:
        raise ProjectionError("ChildAssignment delivery state regressed")
    if resource_order[candidate.resource_state] < resource_order[previous.resource_state]:
        raise ProjectionError("ChildAssignment resource state regressed")
    if candidate.current_generation < previous.current_generation:
        raise ProjectionError("ChildAssignment generation regressed")
    if (
        candidate.current_generation == previous.current_generation
        and previous.current_session_id is not None
        and candidate.current_session_id not in {previous.current_session_id, None}
    ):
        raise ProjectionError("ChildAssignment session changed without a new generation")
    if (
        previous.child_result_record_id is not None
        and candidate.child_result_record_id != previous.child_result_record_id
    ):
        raise ProjectionError("ChildAssignment durable result identity changed")
    if (
        previous.parent_review is not ParentReviewDisposition.PENDING
        and candidate.parent_review is not previous.parent_review
    ):
        raise ProjectionError("ChildAssignment parent review changed after closure")
    if candidate.updated_at_unix_ms < previous.updated_at_unix_ms:
        raise ProjectionError("ChildAssignment update time regressed")


@dataclass(frozen=True, slots=True, eq=False)
class _EventSourceLog(Sequence):
    """Persistent source history; append never copies the accepted prefix."""

    previous: _EventSourceLog | None = field(repr=False)
    item: tuple
    length: int

    @classmethod
    def append(cls, previous: _EventSourceLog | None, item: tuple) -> _EventSourceLog:
        return cls(previous, item, 1 if previous is None else previous.length + 1)

    def __len__(self) -> int:
        return self.length

    def __iter__(self):
        items = []
        node = self
        while node is not None:
            items.append(node.item)
            node = node.previous
        return reversed(items)

    def __getitem__(self, key):
        if isinstance(key, slice):
            start, stop, step = key.indices(self.length)
            if step != 1:
                return tuple(self)[key]
            if start >= stop:
                return ()
            node = self
            for _ in range(self.length - stop):
                node = node.previous
            items = []
            for _ in range(stop - start):
                items.append(node.item)
                node = node.previous
            return tuple(reversed(items))
        position = integer_index(key)
        if position < 0:
            position += self.length
        if not 0 <= position < self.length:
            raise IndexError("event source index out of range")
        node = self
        for _ in range(self.length - position - 1):
            node = node.previous
        return node.item


@dataclass(slots=True)
class _TaskProjectionFoldState:
    execution_id: str
    task_snapshot: TaskExecution | None = None
    main_snapshot: MainAgent | None = None
    sessions: dict[str, AgentSession] | None = None
    child_assignments: dict[str, ChildAssignment] | None = None
    child_results: dict[str, ChildResultRecord] | None = None
    inbox: dict[str, InboxItem] | None = None
    timeline: tuple[ProjectedTimelineEntry, ...] = ()
    previous_digest: str | None = None
    previous_sequence: int = 0
    generation: int = 0
    events_by_type: dict[str, _EventSourceLog] = field(default_factory=dict)
    child_result_sources: dict[str, _EventSourceLog] = field(default_factory=dict)
    assignment_identity_index: dict[tuple, str] = field(default_factory=dict)
    result_identity_index: dict[tuple, str] = field(default_factory=dict)
    result_assignment_index: dict[str, str] = field(default_factory=dict)
    session_identity_index: dict[tuple, frozenset[str]] = field(default_factory=dict)
    changed_sessions: set[str] = field(default_factory=set)
    changed_assignments: set[str] = field(default_factory=set)
    changed_results: set[str] = field(default_factory=set)
    check_all_relations: bool = True
    relations_validated: bool = False
    collection_views: dict[str, tuple] = field(default_factory=dict)
    projections: tuple[TaskProjection, InboxProjection] | None = None

    def __post_init__(self) -> None:
        self.sessions = {} if self.sessions is None else self.sessions
        self.child_assignments = (
            {} if self.child_assignments is None else self.child_assignments
        )
        self.child_results = {} if self.child_results is None else self.child_results
        self.inbox = {} if self.inbox is None else self.inbox

    def clone(self) -> "_TaskProjectionFoldState":
        assert self.sessions is not None
        assert self.child_assignments is not None
        assert self.child_results is not None
        assert self.inbox is not None
        assert self.timeline is not None
        return _TaskProjectionFoldState(
            execution_id=self.execution_id,
            task_snapshot=self.task_snapshot,
            main_snapshot=self.main_snapshot,
            sessions=self.sessions,
            child_assignments=self.child_assignments,
            child_results=self.child_results,
            inbox=self.inbox,
            timeline=self.timeline,
            previous_digest=self.previous_digest,
            previous_sequence=self.previous_sequence,
            generation=self.generation,
            events_by_type=self.events_by_type,
            child_result_sources=self.child_result_sources,
            assignment_identity_index=self.assignment_identity_index,
            result_identity_index=self.result_identity_index,
            result_assignment_index=self.result_assignment_index,
            session_identity_index=self.session_identity_index,
            changed_sessions=set(self.changed_sessions),
            changed_assignments=set(self.changed_assignments),
            changed_results=set(self.changed_results),
            check_all_relations=self.check_all_relations,
            relations_validated=self.relations_validated,
            collection_views=dict(self.collection_views),
            projections=self.projections,
        )


def _advance_task_projection_state(
    state: _TaskProjectionFoldState,
    transaction: LedgerTransaction,
) -> None:
    # Copy only collections this transaction can change; published states remain isolated.
    execution_id = state.execution_id
    event_types = {event.event_type for event in transaction.events}
    previous_task = state.task_snapshot
    state.relations_validated = False
    state.projections = None
    state.events_by_type = dict(state.events_by_type)
    for name, writers in (
        ("sessions", {AGENT_SESSION_SNAPSHOT_EVENT}),
        ("child_assignments", {CHILD_ASSIGNMENT_SNAPSHOT_EVENT}),
        ("child_results", {CHILD_RESULT_SNAPSHOT_EVENT}),
        ("inbox", {INBOX_UPSERT_EVENT, INBOX_CONSUMED_EVENT}),
    ):
        if event_types & writers:
            setattr(state, name, dict(getattr(state, name)))
            state.collection_views.pop(name, None)
    if AGENT_SESSION_SNAPSHOT_EVENT in event_types:
        state.session_identity_index = dict(state.session_identity_index)
    if CHILD_ASSIGNMENT_SNAPSHOT_EVENT in event_types:
        state.assignment_identity_index = dict(state.assignment_identity_index)
    if CHILD_RESULT_SNAPSHOT_EVENT in event_types:
        state.result_identity_index = dict(state.result_identity_index)
        state.result_assignment_index = dict(state.result_assignment_index)
        state.child_result_sources = dict(state.child_result_sources)
    sessions = state.sessions
    child_assignments = state.child_assignments
    child_results = state.child_results
    inbox = state.inbox
    timeline = state.timeline
    entries: list[ProjectedTimelineEntry] = []
    assert sessions is not None
    assert child_assignments is not None
    assert child_results is not None
    assert inbox is not None
    assert timeline is not None
    if transaction.ledger_id != execution_id or transaction.ledger_kind != "task":
        raise ProjectionError("task projection received a foreign ledger")
    if transaction.sequence != state.previous_sequence + 1:
        raise ProjectionError("task projection cannot cross a ledger fact gap")
    if transaction.previous_transaction_sha256 != state.previous_digest:
        raise ProjectionError("task projection digest chain is broken")
    if (
        state.task_snapshot is not None
        and state.task_snapshot.lifecycle_state is TaskLifecycleState.TERMINAL
    ):
        raise ProjectionError("terminal TaskExecution projection is sealed")
    state.generation = transaction.generation
    command_count = sum(event.event_type == LIFECYCLE_COMMAND_COMMITTED_EVENT for event in transaction.events)
    if command_count and (command_count != 1 or any(
        event.event_type in {TASK_SNAPSHOT_EVENT, MAIN_AGENT_SNAPSHOT_EVENT,
                            LIFECYCLE_STATE_DELTA_EVENT, "lifecycle.command_receipt"}
        for event in transaction.events
    )):
        raise ProjectionError("lifecycle command cannot mix competing state authorities")
    for event in transaction.events:
        if (
            event.task_execution_id is not None
            and event.task_execution_id != execution_id
        ):
            raise ProjectionError("ledger event belongs to another TaskExecution")
        try:
            if event.event_type == LIFECYCLE_COMMAND_COMMITTED_EVENT:
                _apply_lifecycle_command(state, event, transaction)
            elif event.event_type == LIFECYCLE_STATE_DELTA_EVENT:
                _apply_lifecycle_delta(state, event, transaction)
            elif event.event_type == TASK_SNAPSHOT_EVENT:
                candidate_task = projection_event_value(TaskExecution, event)
                if candidate_task.execution_id != execution_id:
                    raise ProjectionError("TaskExecution snapshot identity is invalid")
                if candidate_task.ledger_sequence != transaction.sequence:
                    raise ProjectionError("TaskExecution snapshot ledger fence is invalid")
                if candidate_task.generation != transaction.generation:
                    raise ProjectionError("TaskExecution snapshot generation fence is invalid")
                if event.agent_owner not in (
                    None,
                    candidate_task.main_agent_identity.as_ref(),
                ):
                    raise ProjectionError("TaskExecution event owner is invalid")
                if state.task_snapshot is not None:
                    if state.task_snapshot.lifecycle_state is TaskLifecycleState.TERMINAL:
                        raise ProjectionError("terminal TaskExecution snapshot is sealed")
                    if (
                        state.task_snapshot.owner != candidate_task.owner
                        or state.task_snapshot.origin != candidate_task.origin
                        or state.task_snapshot.task_port_ref != candidate_task.task_port_ref
                        or state.task_snapshot.main_agent_identity
                        != candidate_task.main_agent_identity
                        or state.task_snapshot.admission_task_settings_sha256
                        != candidate_task.admission_task_settings_sha256
                        or state.task_snapshot.created_at_unix_ms
                        != candidate_task.created_at_unix_ms
                    ):
                        raise ProjectionError(
                            "TaskExecution immutable aggregate facts changed"
                        )
                state.task_snapshot = candidate_task
            elif event.event_type == MAIN_AGENT_SNAPSHOT_EVENT:
                candidate_main = projection_event_value(MainAgent, event)
                if candidate_main.task_execution_id != execution_id:
                    raise ProjectionError("MainAgent snapshot identity is invalid")
                if event.agent_owner != candidate_main.identity.as_ref():
                    raise ProjectionError("MainAgent event owner is invalid")
                if candidate_main.current_generation != transaction.generation:
                    raise ProjectionError("MainAgent snapshot generation fence is invalid")
                if state.main_snapshot is not None and (
                    state.main_snapshot.identity != candidate_main.identity
                    or state.main_snapshot.name_lease.lease_id
                    != candidate_main.name_lease.lease_id
                    or state.main_snapshot.name_lease.name_snapshot
                    != candidate_main.name_lease.name_snapshot
                    or state.main_snapshot.title_snapshot != candidate_main.title_snapshot
                    or state.main_snapshot.created_at_unix_ms
                    != candidate_main.created_at_unix_ms
                ):
                    raise ProjectionError("MainAgent immutable aggregate facts changed")
                state.main_snapshot = candidate_main
            elif event.event_type == AGENT_SESSION_SNAPSHOT_EVENT:
                session = projection_event_value(AgentSession, event)
                if session.owner.task_execution_id != execution_id:
                    raise ProjectionError("AgentSession snapshot identity is invalid")
                if event.agent_owner != session.owner.identity.as_ref():
                    raise ProjectionError("AgentSession event owner is invalid")
                if session.last_committed_sequence != transaction.sequence:
                    raise ProjectionError("AgentSession ledger fence is invalid")
                existing_session = sessions.get(session.session_id)
                if existing_session is not None and (
                    existing_session.owner != session.owner
                    or existing_session.generation != session.generation
                    or existing_session.created_at_unix_ms
                    != session.created_at_unix_ms
                ):
                    raise ProjectionError("AgentSession immutable facts changed")
                sessions[session.session_id] = session
                state.changed_sessions.add(session.session_id)
                identity_key = _identity_key(session.owner.identity)
                if existing_session is None:
                    state.session_identity_index[identity_key] = (
                        state.session_identity_index.get(identity_key, frozenset()) | {session.session_id}
                    )
            elif event.event_type == CHILD_ASSIGNMENT_SNAPSHOT_EVENT:
                assignment = projection_event_value(ChildAssignment, event)
                if assignment.task_execution_id != execution_id:
                    raise ProjectionError("child assignment snapshot identity is invalid")
                if event.agent_owner != assignment.parent_main_agent.as_ref():
                    raise ProjectionError("child assignment event owner is invalid")
                existing_assignment = child_assignments.get(assignment.assignment_id)
                if existing_assignment is not None:
                    _validate_assignment_transition(existing_assignment, assignment)
                child_assignments[assignment.assignment_id] = assignment
                identity_key = _identity_key(assignment.child_identity)
                owner = state.assignment_identity_index.get(identity_key)
                if owner is not None and owner != assignment.assignment_id:
                    raise ProjectionError("child assignments duplicate a ChildAgent identity")
                state.assignment_identity_index[identity_key] = assignment.assignment_id
                state.changed_assignments.add(assignment.assignment_id)
            elif event.event_type == CHILD_RESULT_SNAPSHOT_EVENT:
                result = projection_event_value(ChildResultRecord, event)
                if result.task_execution_id != execution_id:
                    raise ProjectionError("child result snapshot identity is invalid")
                if event.agent_owner != result.parent_main_agent:
                    raise ProjectionError("child result event owner is invalid")
                if result.committed_sequence != transaction.sequence:
                    raise ProjectionError("child result ledger fence is invalid")
                existing_result = child_results.get(result.child_result_record_id)
                if existing_result is not None and existing_result != result:
                    raise ProjectionError("immutable ChildResultRecord was rewritten")
                child_results[result.child_result_record_id] = result
                identity_key = _identity_key(result.child_identity)
                owner = state.result_identity_index.get(identity_key)
                if owner is not None and owner != result.child_result_record_id:
                    raise ProjectionError("child results duplicate a ChildAgent identity")
                owner = state.result_assignment_index.get(result.assignment_id)
                if owner is not None and owner != result.child_result_record_id:
                    raise ProjectionError("child results duplicate an assignment identity")
                state.result_identity_index[identity_key] = result.child_result_record_id
                state.result_assignment_index[result.assignment_id] = result.child_result_record_id
                state.child_result_sources[result.child_result_record_id] = _EventSourceLog.append(
                    state.child_result_sources.get(result.child_result_record_id),
                    (transaction, event, result),
                )
                state.changed_results.add(result.child_result_record_id)
            elif event.event_type == INBOX_UPSERT_EVENT:
                payload = _plain_payload(event.payload)
                inbox_id = payload.get("inbox_id")
                inbox_kind = payload.get("inbox_kind")
                value = payload.get("payload")
                if (
                    not isinstance(inbox_id, str)
                    or not isinstance(inbox_kind, str)
                    or not isinstance(value, dict)
                    or set(payload) != {"inbox_id", "inbox_kind", "payload"}
                ):
                    raise ProjectionError("inbox upsert payload is invalid")
                inbox[inbox_id] = InboxItem(
                    inbox_id=inbox_id,
                    inbox_kind=inbox_kind,
                    payload=value,
                    committed_sequence=transaction.sequence,
                    committed_at_unix_ms=event.occurred_at_unix_ms,
                )
            elif event.event_type == INBOX_CONSUMED_EVENT:
                payload = event.payload
                if set(payload) != {"inbox_id"} or not isinstance(
                    payload.get("inbox_id"), str
                ):
                    raise ProjectionError("inbox consumed payload is invalid")
                inbox.pop(payload["inbox_id"], None)
        except ProjectionError:
            raise
        except (TypeError, ValueError) as exc:
            raise ProjectionError(
                f"invalid canonical payload for {event.event_type}"
            ) from exc

        state.events_by_type[event.event_type] = _EventSourceLog.append(
            state.events_by_type.get(event.event_type), (transaction, event),
        )

        entries.append(
            ProjectedTimelineEntry(
                event_id=event.event_id,
                event_type=event.event_type,
                sequence=transaction.sequence,
                occurred_at_unix_ms=event.occurred_at_unix_ms,
                payload_sha256=event.payload_sha256,
                artifact_refs=_timeline_artifact_ref_ids(event),
            )
        )
    new_entries = tuple(entries[-MAX_PROJECTED_TIMELINE_EVENTS:])
    keep = MAX_PROJECTED_TIMELINE_EVENTS - len(new_entries)
    state.timeline = (timeline[-keep:] if keep else ()) + new_entries
    state.previous_sequence = transaction.sequence
    state.previous_digest = transaction.transaction_sha256
    if (previous_task is None or state.task_snapshot is None
            or previous_task.agent_authority_namespace != state.task_snapshot.agent_authority_namespace
            or state.task_snapshot.generation < previous_task.generation):
        state.check_all_relations = True


def _identity_key(identity):
    return identity.agent_authority_namespace, identity.agent_id


def _validate_task_projection_relations(
    state: _TaskProjectionFoldState,
) -> None:
    if state.relations_validated:
        return
    if ((state.previous_sequence == 0) != (state.previous_digest is None)
            or state.generation < 0):
        raise ProjectionError("task projection watermark is invalid")
    task_snapshot = state.task_snapshot
    main_snapshot = state.main_snapshot
    sessions = state.sessions
    child_assignments = state.child_assignments
    child_results = state.child_results
    inbox = state.inbox
    timeline = state.timeline
    assert sessions is not None
    assert child_assignments is not None
    assert child_results is not None
    assert inbox is not None
    assert timeline is not None
    for values, maximum in ((sessions, 1024), (child_assignments, 100000),
                            (child_results, 1024), (inbox, 4096)):
        if len(values) > maximum:
            raise ProjectionError("task projection collection exceeds its contract bound")
    session_ids = set(sessions) if state.check_all_relations else set(state.changed_sessions)
    assignment_ids = set(child_assignments) if state.check_all_relations else set(state.changed_assignments)
    result_ids = set(child_results) if state.check_all_relations else set(state.changed_results)
    for result_id in state.changed_results:
        result = child_results[result_id]
        session_ids.update(state.session_identity_index.get(_identity_key(result.child_identity), ()))
        if result.assignment_id in child_assignments:
            assignment_ids.add(result.assignment_id)
    for assignment_id in state.changed_assignments:
        result_id = state.result_assignment_index.get(assignment_id)
        if result_id is not None:
            result_ids.add(result_id)
    record_probe_metric("store.projection-relations", units=len(session_ids) + len(assignment_ids) + len(result_ids))

    if (task_snapshot is None) != (main_snapshot is None):
        raise ProjectionError(
            "TaskExecution and MainAgent aggregate snapshots must be co-present"
        )
    if (sessions or child_assignments or child_results) and task_snapshot is None:
        raise ProjectionError("AgentSession and Child facts require their Task/Main aggregate")
    if task_snapshot is not None and main_snapshot is not None:
        if task_snapshot.main_agent_identity != main_snapshot.identity:
            raise ProjectionError("TaskExecution and MainAgent identities conflict")
        if task_snapshot.task_port_ref != main_snapshot.task_port_ref:
            raise ProjectionError("TaskExecution and MainAgent task ports conflict")
        if task_snapshot.generation != main_snapshot.current_generation:
            raise ProjectionError("TaskExecution and MainAgent generations conflict")
        if (
            task_snapshot.generation != state.generation
            or main_snapshot.current_generation != state.generation
        ):
            raise ProjectionError(
                "TaskExecution/MainAgent aggregate is stale for the ledger generation"
            )
    if task_snapshot is not None:
        for session_id in session_ids:
            session = sessions[session_id]
            if (
                session.owner.identity.agent_authority_namespace
                != task_snapshot.agent_authority_namespace
            ):
                raise ProjectionError("AgentSession authority conflicts with TaskExecution")
            if session.generation > task_snapshot.generation:
                raise ProjectionError("AgentSession generation exceeds TaskExecution fence")
        for result_id in result_ids:
            result = child_results[result_id]
            if (
                result.child_identity.agent_authority_namespace
                != task_snapshot.agent_authority_namespace
            ):
                raise ProjectionError("child result authority conflicts with TaskExecution")
        for assignment_id in assignment_ids:
            assignment = child_assignments[assignment_id]
            if (
                assignment.child_identity.agent_authority_namespace
                != task_snapshot.agent_authority_namespace
            ):
                raise ProjectionError("child assignment authority conflicts with TaskExecution")
    if main_snapshot is not None:
        for session_id in session_ids:
            session = sessions[session_id]
            owner = session.owner
            if owner.identity.agent_kind is AgentKind.MAIN:
                if owner.identity != main_snapshot.identity:
                    raise ProjectionError("Main AgentSession owner conflicts with MainAgent")
            elif owner.parent_main_agent != main_snapshot.identity.as_ref():
                raise ProjectionError("Child AgentSession parent conflicts with MainAgent")
            result_id = state.result_identity_index.get(_identity_key(owner.identity))
            result = child_results.get(result_id)
            if result is not None and result.child_identity == owner.identity and (
                result.assignment_id != owner.assignment_id
                or result.parent_main_agent != owner.parent_main_agent
            ):
                raise ProjectionError("AgentSession owner conflicts with durable child result")
        if main_snapshot.current_session_id is not None:
            current_session = sessions.get(main_snapshot.current_session_id)
            if (
                current_session is None
                or current_session.owner.identity != main_snapshot.identity
                or current_session.generation != main_snapshot.current_generation
                or current_session.state
                not in {
                    AgentSessionState.CREATED,
                    AgentSessionState.LEASED,
                    AgentSessionState.RUNNING,
                    AgentSessionState.RELEASING,
                }
            ):
                raise ProjectionError("MainAgent current session aggregate is invalid")
        for result_id in result_ids:
            result = child_results[result_id]
            if result.parent_main_agent != main_snapshot.identity.as_ref():
                raise ProjectionError("child result parent conflicts with MainAgent")
            assignment = child_assignments.get(result.assignment_id)
            if assignment is not None:
                try:
                    result.validate_against_assignment(assignment=assignment)
                except ValueError as exc:
                    raise ProjectionError("child result conflicts with ChildAssignment") from exc
        for assignment_id in assignment_ids:
            assignment = child_assignments[assignment_id]
            if assignment.parent_main_agent != main_snapshot.identity:
                raise ProjectionError("child assignment parent conflicts with MainAgent")
            if assignment.child_result_record_id is not None:
                result = child_results.get(assignment.child_result_record_id)
                if result is None:
                    raise ProjectionError("terminal ChildAssignment lacks its durable ChildResult")

    state.changed_sessions.clear()
    state.changed_assignments.clear()
    state.changed_results.clear()
    state.check_all_relations = False
    state.relations_validated = True


def _project_task_projection_state(
    state: _TaskProjectionFoldState,
) -> tuple[TaskProjection, InboxProjection]:
    if state.projections is not None:
        return state.projections
    _validate_task_projection_relations(state)

    def ordered(name):
        if name not in state.collection_views:
            values = getattr(state, name)
            record_probe_metric("store.projection-view-materialize", units=len(values))
            state.collection_views[name] = tuple(values[key] for key in sorted(values))
        return state.collection_views[name]

    # All fields and relationships are accepted by the reducer above. Only this
    # internal publisher constructs the view; external projections still validate.
    state.projections = (
        TaskProjection.model_construct(
            schema_version=STORE_SCHEMA_VERSION,
            task_execution_id=state.execution_id,
            last_sequence=state.previous_sequence,
            last_transaction_sha256=state.previous_digest,
            generation=state.generation,
            task_execution=state.task_snapshot,
            main_agent=state.main_snapshot,
            agent_sessions=ordered("sessions"),
            child_assignments=ordered("child_assignments"),
            child_results=ordered("child_results"),
            timeline=state.timeline,
        ),
        InboxProjection.model_construct(
            schema_version=STORE_SCHEMA_VERSION,
            task_execution_id=state.execution_id,
            last_sequence=state.previous_sequence,
            last_transaction_sha256=state.previous_digest,
            pending_items=ordered("inbox"),
        ),
    )
    return state.projections


def _build_task_projection_fold_state(
    *,
    execution_id: str,
    transactions: tuple[LedgerTransaction, ...],
) -> tuple[_TaskProjectionFoldState, tuple[TaskProjection, InboxProjection]]:
    _TASK_PROJECTION_ID.validate_python(execution_id, strict=True)
    state = _TaskProjectionFoldState(execution_id=execution_id)
    for transaction in transactions:
        _advance_task_projection_state(state, transaction)
    return state, _project_task_projection_state(state)


def _advance_task_projection_fold_state(
    state: _TaskProjectionFoldState,
    transaction: LedgerTransaction,
) -> tuple[_TaskProjectionFoldState, tuple[TaskProjection, InboxProjection]]:
    candidate = state.clone()
    _advance_task_projection_state(candidate, transaction)
    return candidate, _project_task_projection_state(candidate)


def fold_task_projections(
    *,
    execution_id: str,
    transactions: tuple[LedgerTransaction, ...],
) -> tuple[TaskProjection, InboxProjection]:
    _state, projections = _build_task_projection_fold_state(
        execution_id=execution_id,
        transactions=transactions,
    )
    return projections


__all__ = [
    "InboxItem",
    "InboxProjection",
    "CHILD_ASSIGNMENT_SNAPSHOT_EVENT",
    "MAX_PROJECTED_TIMELINE_EVENTS",
    "ProjectedTimelineEntry",
    "ProjectionError",
    "TaskProjection",
    "fold_task_projections",
]
