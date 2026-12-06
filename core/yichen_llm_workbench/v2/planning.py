from __future__ import annotations

import hashlib

from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from enum import StrEnum
from types import MappingProxyType
from typing import Literal, Protocol, Self

from pydantic import Field, ValidationInfo, field_validator, model_validator

from .admission import AdmissionSnapshotPort
from .accepted_domain_payload import accepted_domain_payload, remember_domain_payload
from .contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    BudgetVector,
    ChildAllocationProposal,
    ContinuationProposal,
    JsonValue,
    ParentReviewDisposition,
    PlanAcceptanceCoverage,
    PlanItem,
    PlanItemState,
    PlanRevision,
    ProposalFailureClass,
    StepToolDisclosureIntent,
    TaskExecution,
    TaskLifecycleState,
    TaskPhase,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
)
from .leases import LeaseFence
from .generated_digests import create_with_digests, set_or_check_digest
from .lifecycle import (
    DomainEventRecord,
    DomainEventView,
    DomainMutationFact,
    LifecycleView,
    PerTaskMutationProposal,
)


B05_SCHEMA_VERSION = "1.0"
B05_AUTHORITY_REF = "b05.main-agent"
PLAN_COMMITTED_EVENT = "b05.plan.committed"
PROGRESS_COMMITTED_EVENT = "b05.progress.committed"
PROPOSAL_APPLIED_EVENT = "b05.provider.proposal_applied"
AUTONOMOUS_LOOP_ITEM_PREFIX = "agent-loop-item-"
_TERMINAL_PLAN_STATES = frozenset(
    {PlanItemState.COMPLETED, PlanItemState.ABANDONED, PlanItemState.BLOCKED}
)


class B05Error(RuntimeError):
    code = "llm.workbench.v2.b05_error"


class B05DormantError(B05Error):
    code = "llm.workbench.v2.b05_dormant"


class B05ConflictError(B05Error):
    code = "llm.workbench.v2.b05_conflict"


class B05CorruptionError(B05Error):
    code = "llm.workbench.v2.b05_corruption"


class B05ProposalError(B05Error):
    code = "llm.workbench.v2.b05_proposal_invalid"


class B05StepBudgetRefused(B05ConflictError):
    """An exact durable Step decision refused execution, not its binding."""

    code = "llm.workbench.v2.b05_step_budget_refused"


class B05DomainReader(Protocol):
    def read_lifecycle_view(self, execution_id: str) -> LifecycleView: ...

    def read_domain_events(
        self,
        execution_id: str,
        *,
        event_types: tuple[str, ...] | None = None,
    ) -> DomainEventView: ...


class B05FencedWriter(Protocol):
    def apply_fenced_domain_mutation(
        self,
        execution_id: str,
        *,
        expected_head_transaction_sha256: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        proposal: PerTaskMutationProposal,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LifecycleView: ...


class CrossDomainObligationGate(Protocol):
    """Fail-closed controller gate for obligations owned by another B05 module."""

    def assert_clear(self, execution_id: str, *, operation: str) -> None: ...


class B05EventBasis(WorkbenchV2Contract):
    execution_id: str = Field(min_length=1, max_length=192)
    previous_head_sequence: int = Field(ge=1)
    previous_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    generation: int = Field(ge=1)
    main_agent_owner_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    lease_owner_ref: str = Field(min_length=1, max_length=192)


class B05EventEnvelope(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B05_SCHEMA_VERSION
    event_type: str = Field(
        min_length=1,
        max_length=128,
        pattern=r"^b05(?:\.[a-z0-9]+)+(?:[_-][a-z0-9]+)*$",
    )
    aggregate_revision: int = Field(ge=1)
    previous_event_sha256: str | None = Field(
        default=None, pattern=r"^[0-9a-f]{64}$"
    )
    command_id: str = Field(min_length=1, max_length=192)
    command_payload_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    basis: B05EventBasis
    body: dict[str, JsonValue]
    body_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    artifact_refs_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    event_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_digests(self, info: ValidationInfo) -> Self:
        set_or_check_digest(
            self, info, "body_sha256", canonical_sha256(self.body),
            "B05 event body digest does not match",
        )
        unsigned = self.model_dump(mode="json", exclude={"event_sha256"})
        set_or_check_digest(
            self, info, "event_sha256", canonical_sha256(unsigned),
            "B05 event digest does not match",
        )
        if (self.aggregate_revision == 1) != (
            self.previous_event_sha256 is None
        ):
            raise ValueError("only the first B05 event omits its predecessor hash")
        return self


class DecodedB05Event(WorkbenchV2Contract):
    record: DomainEventRecord
    envelope: B05EventEnvelope
    body: WorkbenchV2Contract


@dataclass(frozen=True)
class B05EventBodyDecodeContext:
    """Explicit, prefix-only evidence available while decoding one B05 body."""

    record: DomainEventRecord
    prior_event_sources: tuple[Sequence[DecodedB05Event], ...] = ()
    artifact_store: object | None = None
    execution_id: str | None = None

    def preparation_phase_predecessors(self) -> tuple[DecodedB05Event, ...]:
        """Only earlier physical events from this exact preparation transaction."""
        matches: list[DecodedB05Event] = []
        for events in self.prior_event_sources:
            for item in events:
                prior = item.record
                if prior.transaction_sequence > self.record.transaction_sequence:
                    raise ValueError("preparation phase predecessor is in a future transaction")
                if prior.transaction_sequence == self.record.transaction_sequence:
                    if (prior.transaction_sha256 != self.record.transaction_sha256
                            or prior.event_index >= self.record.event_index):
                        raise ValueError("preparation phase predecessor is not an earlier event in the same transaction")
                    matches.append(item)
        return tuple(matches)

    def prior_events_at_sequence(
        self, transaction_sequence: int,
    ) -> tuple[DecodedB05Event, ...]:
        if transaction_sequence >= self.record.transaction_sequence:
            raise ValueError("B05 body predecessor is not earlier than its record")
        matches: list[DecodedB05Event] = []
        for events in self.prior_event_sources:
            lower = 0
            upper = len(events)
            while lower < upper:
                middle = (lower + upper) // 2
                if events[middle].record.transaction_sequence < transaction_sequence:
                    lower = middle + 1
                else:
                    upper = middle
            start = lower
            upper = len(events)
            while lower < upper:
                middle = (lower + upper) // 2
                if events[middle].record.transaction_sequence <= transaction_sequence:
                    lower = middle + 1
                else:
                    upper = middle
            matches.extend(events[index] for index in range(start, lower))
        return tuple(matches)


class B05FoldState(WorkbenchV2Contract):
    execution_id: str
    aggregate_revision: int = Field(default=0, ge=0)
    head_event_sha256: str | None = Field(
        default=None, pattern=r"^[0-9a-f]{64}$"
    )
    main_agent_owner_sha256: str | None = Field(
        default=None, pattern=r"^[0-9a-f]{64}$"
    )
    generation: int = Field(default=0, ge=0)
    decoded_events: tuple[DecodedB05Event, ...] = Field(default=(), max_length=100_000)

    def tool_intent_sources(self, step_id: str, attempt_id: str) -> tuple[DecodedB05Event, ...]:
        return self.__dict__.get("_tool_intent_sources", {}).get((step_id, attempt_id), ())

    @property
    def tool_cursor_events(self) -> tuple[DecodedB05Event, ...]:
        return self.__dict__.get("_tool_cursor_events", ())

    @property
    def latest_tool_cursor_by_attempt(self) -> Mapping[str, DecodedB05Event]:
        return self.__dict__.get("_latest_tool_cursor_by_attempt", MappingProxyType({}))

    @property
    def tool_cursor_revision_conflicts(self) -> frozenset[str]:
        return self.__dict__.get("_tool_cursor_revision_conflicts", frozenset())


@dataclass(frozen=True)
class _LiveB05Fold:
    domain_event_count: int
    last_domain_event: DomainEventRecord | None
    state: B05FoldState
    source_event_count: int
    source_tail: DomainEventRecord | None


@dataclass(frozen=True)
class B05EventBodyCodec:
    """Explicit persisted-wire adapter for one B05 runtime body type.

    The B05 envelope hashes the wire payload, while readers always receive the
    registered runtime body.  Most event types use an identity adapter; a
    versioned compact body can opt in without changing canonical JSON rules or
    historical envelope bytes.
    """

    runtime_type: type[WorkbenchV2Contract]
    wire_type: type[WorkbenchV2Contract]
    encode_body: Callable[[WorkbenchV2Contract], WorkbenchV2Contract]
    decode_body: Callable[
        [bytes, B05EventBodyDecodeContext], WorkbenchV2Contract
    ]
    wire_schema_ref: str
    encode_from_state: Callable[
        [WorkbenchV2Contract, B05FoldState], WorkbenchV2Contract
    ] | None = None

    def __post_init__(self) -> None:
        if (
            not isinstance(self.runtime_type, type)
            or not issubclass(self.runtime_type, WorkbenchV2Contract)
            or not isinstance(self.wire_type, type)
            or not issubclass(self.wire_type, WorkbenchV2Contract)
            or not callable(self.encode_body)
            or not callable(self.decode_body)
            or not isinstance(self.wire_schema_ref, str)
            or not self.wire_schema_ref
            or (self.encode_from_state is not None and not callable(self.encode_from_state))
        ):
            raise TypeError("B05 body codec is not a concrete contract adapter")


def _direct_b05_body_codec(
    body_type: type[WorkbenchV2Contract],
) -> B05EventBodyCodec:
    return B05EventBodyCodec(
        runtime_type=body_type,
        wire_type=body_type,
        encode_body=lambda body: body,
        decode_body=lambda encoded, _context: body_type.model_validate_json(encoded),
        wire_schema_ref=(
            f"{body_type.__module__}.{body_type.__qualname__}.direct-v1"
        ),
    )


class B05EventCodec:
    """Strict schema-1.0 registry and digest-chain codec for B05 facts."""

    def __init__(
        self,
        registry: Mapping[
            str, type[WorkbenchV2Contract] | B05EventBodyCodec
        ],
        *,
        artifact_store: object | None = None,
    ) -> None:
        if not registry:
            raise B05DormantError("B05 event registry is not composed")
        if any(not key.startswith("b05.") for key in registry):
            raise ValueError("B05 registry contains a foreign event type")
        normalized: dict[str, B05EventBodyCodec] = {}
        for event_type, body_codec in registry.items():
            if isinstance(body_codec, B05EventBodyCodec):
                normalized[event_type] = body_codec
                continue
            if (
                not isinstance(body_codec, type)
                or not issubclass(body_codec, WorkbenchV2Contract)
            ):
                raise TypeError("B05 registry body is not a contract or body codec")
            normalized[event_type] = _direct_b05_body_codec(body_codec)
        self._registry = MappingProxyType(normalized)
        self._artifact_store = artifact_store
        self._registry_lineage = tuple(
            (
                event_type,
                self._registry[event_type].runtime_type,
                self._registry[event_type].wire_type,
                self._registry[event_type].wire_schema_ref,
                (
                    self._registry[event_type].encode_body,
                    self._registry[event_type].decode_body,
                    self._registry[event_type].encode_from_state,
                ) if isinstance(registry[event_type], B05EventBodyCodec) else None,
            )
            for event_type in sorted(self._registry)
        )

    @property
    def event_types(self) -> tuple[str, ...]:
        return tuple(sorted(self._registry))

    def make_fact(
        self,
        *,
        event_type: str,
        body: WorkbenchV2Contract,
        command_id: str,
        command_payload_sha256: str,
        basis: B05EventBasis,
        previous_state: B05FoldState,
        artifact_refs: tuple[ArtifactRef, ...] = (),
    ) -> DomainMutationFact:
        body_codec = self._registry.get(event_type)
        if body_codec is None:
            raise B05CorruptionError(f"unknown B05 event type: {event_type}")
        if type(body) is not body_codec.runtime_type:
            raise B05CorruptionError("B05 event body type does not match the registry")
        if previous_state.execution_id != basis.execution_id:
            raise B05ConflictError("B05 fold belongs to another TaskExecution")
        try:
            accepted_body = body_codec.runtime_type.model_validate(body)
            wire_body = body_codec.wire_type.model_validate(
                body_codec.encode_body(accepted_body)
                if body_codec.encode_from_state is None
                else body_codec.encode_from_state(accepted_body, previous_state)
            )
        except (TypeError, ValueError) as exc:
            raise B05CorruptionError("B05 body could not be encoded for persistence") from exc
        if type(wire_body) is not body_codec.wire_type:
            raise B05CorruptionError("B05 body codec emitted the wrong wire contract")
        body_payload = wire_body.model_dump(mode="json")
        payload: dict[str, JsonValue] = {
            "schema_version": B05_SCHEMA_VERSION,
            "event_type": event_type,
            "aggregate_revision": previous_state.aggregate_revision + 1,
            "previous_event_sha256": previous_state.head_event_sha256,
            "command_id": command_id,
            "command_payload_sha256": command_payload_sha256,
            "basis": basis.model_dump(mode="json"),
            "body": body_payload,
            "artifact_refs_sha256": canonical_sha256(
                [item.model_dump(mode="json") for item in artifact_refs]
            ),
        }
        envelope = create_with_digests(
            B05EventEnvelope,
            digest_fields=("body_sha256", "event_sha256"),
            **payload,
        )
        fact = DomainMutationFact(
            event_type=event_type,
            payload=envelope.model_dump(mode="json"),
            artifact_refs=artifact_refs,
        )
        remember_domain_payload(
            fact, lineage=(type(self), self._registry_lineage),
            envelope=envelope, body=accepted_body,
        )
        return fact

    def decode_record(
        self,
        record: DomainEventRecord,
        *,
        prior_event_sources: tuple[Sequence[DecodedB05Event], ...] = (),
        artifact_store: object | None = None,
    ) -> DecodedB05Event:
        if type(record) is not DomainEventRecord:
            raise B05CorruptionError("B05 fold record type is not exact")
        if not record.event_type.startswith("b05."):
            raise B05CorruptionError("foreign event entered the B05 fold")
        accepted = accepted_domain_payload(record, (type(self), self._registry_lineage))
        if accepted is not None:
            return DecodedB05Event.model_construct(
                record=record, envelope=accepted.envelope, body=accepted.body,
            )
        payload_bytes = canonical_json_bytes(record.payload)
        if hashlib.sha256(payload_bytes).hexdigest() != record.payload_sha256:
            raise B05CorruptionError("B04 payload digest is corrupt")
        try:
            envelope = B05EventEnvelope.model_validate_json(
                payload_bytes
            )
        except ValueError as exc:
            raise B05CorruptionError("invalid B05 schema-1.0 event envelope") from exc
        if envelope.event_type != record.event_type:
            raise B05CorruptionError("B05 inner and outer event types conflict")
        body_codec = self._registry.get(record.event_type)
        if body_codec is None:
            raise B05CorruptionError(
                f"unknown B05 event type/version: {record.event_type}/1.0"
            )
        if envelope.artifact_refs_sha256 != canonical_sha256(
            [item.model_dump(mode="json") for item in record.artifact_refs]
        ):
            raise B05CorruptionError("B05 artifact reference digest is corrupt")
        try:
            body = body_codec.decode_body(
                canonical_json_bytes(envelope.body),
                B05EventBodyDecodeContext(
                    record=record,
                    prior_event_sources=prior_event_sources,
                    artifact_store=(
                        self._artifact_store if artifact_store is None else artifact_store
                    ),
                    execution_id=envelope.basis.execution_id,
                ),
            )
        except (TypeError, ValueError) as exc:
            raise B05CorruptionError("invalid registered B05 event body") from exc
        if type(body) is not body_codec.runtime_type:
            raise B05CorruptionError("B05 body codec hydrated the wrong runtime contract")
        return DecodedB05Event.model_construct(
            record=record,
            envelope=envelope,
            body=body,
        )

    def fold(
        self, stream: DomainEventView, *, artifact_store: object | None = None,
    ) -> B05FoldState:
        return self._fold_suffix(
            B05FoldState(execution_id=stream.execution_id), stream.events,
            artifact_store=artifact_store,
        )

    def _fold_suffix(
        self, previous: B05FoldState, records: tuple[DomainEventRecord, ...],
        *, artifact_store: object | None = None,
    ) -> B05FoldState:
        if not records:
            return previous
        aggregate_revision = previous.aggregate_revision
        head_event_sha256 = previous.head_event_sha256
        main_agent_owner_sha256 = previous.main_agent_owner_sha256
        generation = previous.generation
        decoded: list[DecodedB05Event] = []
        for record in records:
            item = self.decode_record(
                record,
                prior_event_sources=(previous.decoded_events, decoded),
                artifact_store=artifact_store,
            )
            envelope = item.envelope
            expected_revision = aggregate_revision + 1
            if envelope.aggregate_revision != expected_revision:
                raise B05CorruptionError("B05 aggregate revision jumped")
            if envelope.previous_event_sha256 != head_event_sha256:
                raise B05CorruptionError("B05 event digest chain is broken")
            if envelope.basis.execution_id != previous.execution_id:
                raise B05CorruptionError("B05 event belongs to another TaskExecution")
            if envelope.basis.previous_head_sequence != record.transaction_sequence - 1:
                raise B05CorruptionError("B05 event basis head sequence conflicts")
            if envelope.basis.generation != record.generation:
                raise B05CorruptionError("B05 event generation conflicts")
            if main_agent_owner_sha256 not in {
                None,
                envelope.basis.main_agent_owner_sha256,
            }:
                raise B05CorruptionError("B05 logical owner changed")
            if generation > envelope.basis.generation:
                raise B05CorruptionError("B05 generation regressed")
            decoded.append(item)
            aggregate_revision = expected_revision
            head_event_sha256 = envelope.event_sha256
            main_agent_owner_sha256 = envelope.basis.main_agent_owner_sha256
            generation = envelope.basis.generation
        events = (*previous.decoded_events, *decoded)
        if len(events) > 100_000:
            raise B05CorruptionError("B05 fold exceeds its event limit")
        state = B05FoldState.model_construct(
            execution_id=previous.execution_id,
            aggregate_revision=aggregate_revision,
            head_event_sha256=head_event_sha256,
            main_agent_owner_sha256=main_agent_owner_sha256,
            generation=generation,
            decoded_events=events,
        )
        prior_sources = previous.__dict__.get("_tool_intent_sources", MappingProxyType({}))
        sources = None
        latest = None
        tool_events = []
        conflicts = previous.tool_cursor_revision_conflicts
        for item in decoded:
            if item.record.event_type != "b05.step.cursor":
                continue
            cursor = getattr(item.body, "cursor", None)
            if cursor is None or cursor.kind not in {"tool_intent", "tool_completed", "tool_outcome_unknown"}:
                continue
            tool_events.append(item)
            if latest is None:
                latest = dict(previous.latest_tool_cursor_by_attempt)
            prior_cursor = latest.get(cursor.attempt_id)
            if prior_cursor is not None and cursor.cursor_revision <= prior_cursor.body.cursor.cursor_revision:
                conflicts = conflicts | {cursor.attempt_id}
            latest[cursor.attempt_id] = item
            if cursor.kind == "tool_intent":
                if sources is None:
                    sources = dict(prior_sources)
                key = (cursor.step_id, cursor.attempt_id)
                sources[key] = (*sources.get(key, ()), item)
        object.__setattr__(state, "_tool_intent_sources", MappingProxyType(sources) if sources is not None else prior_sources)
        object.__setattr__(state, "_tool_cursor_events", (*previous.tool_cursor_events, *tool_events) if tool_events else previous.tool_cursor_events)
        object.__setattr__(state, "_latest_tool_cursor_by_attempt", MappingProxyType(latest) if latest is not None else previous.latest_tool_cursor_by_attempt)
        object.__setattr__(state, "_tool_cursor_revision_conflicts", conflicts)
        return state

    def fold_read_stream(
        self,
        reader: B05DomainReader,
        stream: DomainEventView,
    ) -> B05FoldState:
        """Fold one already-read canonical prefix, preserving read-scope reuse."""

        execution_id = stream.execution_id
        artifact_store = getattr(reader, "task_store", reader)
        read_cached = getattr(reader, "_read_scope_b05_fold_state", None)
        if callable(read_cached):
            cached = read_cached(
                execution_id,
                registry_lineage=self._registry_lineage,
                head_sequence=stream.head_sequence,
                head_transaction_sha256=stream.head_transaction_sha256,
                generation=stream.generation,
            )
            if cached is not None:
                if (
                    type(cached) is not B05FoldState
                    or cached.execution_id != execution_id
                ):
                    raise B05CorruptionError(
                        "read scope contains an invalid B05 fold"
                    )
                return cached
        def build(previous: _LiveB05Fold | None) -> _LiveB05Fold:
            if (
                previous is not None
                and previous.state.execution_id == execution_id
                and previous.source_event_count <= len(stream.events)
                and (
                    previous.source_event_count == 0
                    or stream.events[previous.source_event_count - 1] is previous.source_tail
                )
            ):
                suffix = tuple(
                    item for item in stream.events[previous.source_event_count:]
                    if item.event_type.startswith("b05.")
                )
                return _LiveB05Fold(
                    previous.domain_event_count + len(suffix),
                    suffix[-1] if suffix else previous.last_domain_event,
                    self._fold_suffix(previous.state, suffix, artifact_store=artifact_store),
                    len(stream.events), stream.events[-1] if stream.events else None,
                )
            b05_events = tuple(
                item for item in stream.events if item.event_type.startswith("b05.")
            )
            extends_previous = (
                previous is not None
                and previous.state.execution_id == execution_id
                and previous.domain_event_count <= len(b05_events)
                and (
                    previous.domain_event_count == 0
                    or b05_events[previous.domain_event_count - 1]
                    is previous.last_domain_event
                )
            )
            start = previous.domain_event_count if extends_previous else 0
            base = previous.state if extends_previous else B05FoldState(
                execution_id=execution_id,
            )
            state = self._fold_suffix(base, b05_events[start:], artifact_store=artifact_store)
            return _LiveB05Fold(
                len(b05_events), b05_events[-1] if b05_events else None, state,
                len(stream.events), stream.events[-1] if stream.events else None,
            )

        project = getattr(reader, "_project_live_value", None)
        live = build(None) if not callable(project) else project(
            execution_id, "planning.current-fold", self._registry_lineage,
            head_sequence=stream.head_sequence,
            head_transaction_sha256=stream.head_transaction_sha256, builder=build,
        )
        state = live.state
        cache_state = getattr(reader, "_cache_read_scope_b05_fold_state", None)
        if callable(cache_state):
            cache_state(
                execution_id,
                registry_lineage=self._registry_lineage,
                head_sequence=stream.head_sequence,
                head_transaction_sha256=stream.head_transaction_sha256,
                generation=stream.generation,
                fold_state=state,
            )
        return state

    def read_fold(self, reader: B05DomainReader, execution_id: str) -> B05FoldState:
        stream = reader.read_domain_events(execution_id, event_types=None)
        return self.fold_read_stream(reader, stream)

    def replay_body(
        self,
        state: B05FoldState,
        *,
        command_id: str,
        command_payload_sha256: str,
        event_type: str,
    ) -> WorkbenchV2Contract | None:
        command_events = tuple(
            item
            for item in state.decoded_events
            if item.envelope.command_id == command_id
        )
        if not command_events:
            return None
        if any(
            item.envelope.command_payload_sha256 != command_payload_sha256
            for item in command_events
        ):
            raise B05ConflictError("B05 command id is bound to another payload")
        matches = tuple(
            item.body for item in command_events if item.record.event_type == event_type
        )
        if len(matches) != 1:
            raise B05CorruptionError("B05 command replay result is ambiguous")
        return matches[0]


def basis_from_view(view: LifecycleView, lease_fence: LeaseFence) -> B05EventBasis:
    if (
        lease_fence.task_execution_id != view.execution_id
        or lease_fence.ledger_sequence != view.head_sequence
        or lease_fence.generation != view.generation
    ):
        raise B05ConflictError("B05 writer lease does not fence the current B04 head")
    return B05EventBasis(
        execution_id=view.execution_id,
        previous_head_sequence=view.head_sequence,
        previous_head_transaction_sha256=view.head_transaction_sha256,
        generation=view.generation,
        main_agent_owner_sha256=canonical_sha256(view.main_agent.identity.as_ref()),
        session_id=lease_fence.session_id,
        lease_id=lease_fence.lease_id,
        lease_owner_ref=lease_fence.lease_owner_ref,
    )


class ChildResultReviewProposal(WorkbenchV2Contract):
    """Untrusted semantic disposition for one exact durable Child result."""

    schema_version: Literal["1.0"] = B05_SCHEMA_VERSION
    assignment_id: str = Field(min_length=1, max_length=192)
    child_result_record_id: str = Field(min_length=1, max_length=192)
    child_result_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    disposition: ParentReviewDisposition

    @model_validator(mode="after")
    def validate_terminal_review(self) -> Self:
        if self.disposition in {
            ParentReviewDisposition.PENDING,
            ParentReviewDisposition.NOT_REVIEWED_DUE_FUSE,
        }:
            raise ValueError(
                "normal Child result review requires a semantic disposition"
            )
        return self


class ToolCallProposal(WorkbenchV2Contract):
    """One model-selected call from the controller-disclosed Step tool set."""

    schema_version: Literal["1.0"] = B05_SCHEMA_VERSION
    descriptor_ref: str = Field(min_length=1, max_length=192)
    arguments: dict[str, JsonValue]


class ProgressProposal(WorkbenchV2Contract):
    """Untrusted progress suggestion; it cannot choose a PlanItem state."""

    schema_version: Literal["1.0"] = B05_SCHEMA_VERSION
    summary: str = Field(min_length=1, max_length=16_384)
    evidence_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    unresolved_item_refs: tuple[str, ...] = Field(default=(), max_length=512)
    requested_tranche: BudgetVector
    failure_class: ProposalFailureClass = ProposalFailureClass.NONE
    next_actions: tuple[str, ...] = Field(default=(), max_length=256)
    stop_conditions: tuple[str, ...] = Field(default=(), max_length=128)
    child_allocations: tuple[ChildAllocationProposal, ...] = Field(
        default=(), max_length=64
    )
    child_result_reviews: tuple[ChildResultReviewProposal, ...] = Field(
        default=(), max_length=64
    )
    tool_call: ToolCallProposal | None = None
    requested_compaction_target_tokens: int | None = Field(default=None, ge=1)

    @field_validator("summary")
    @classmethod
    def validate_summary(cls, value: str) -> str:
        if value != value.strip() or not value:
            raise ValueError("progress summary must be non-blank and trimmed")
        return value

    @model_validator(mode="after")
    def validate_lists(self) -> Self:
        for values in (
            self.unresolved_item_refs,
            self.next_actions,
            self.stop_conditions,
        ):
            if len(set(values)) != len(values):
                raise ValueError("progress proposal lists must not contain duplicates")
        assignment_ids = tuple(
            item.assignment_id for item in self.child_result_reviews
        )
        if len(set(assignment_ids)) != len(assignment_ids):
            raise ValueError("Child result reviews must not repeat an assignment")
        if self.tool_call is not None and self.child_allocations:
            raise ValueError(
                "a progress proposal cannot call a tool and allocate Children together"
            )
        return self


class ProgressCommittedEventData(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B05_SCHEMA_VERSION
    proposal: ProgressProposal
    proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    continuation: ContinuationProposal
    step_id: str = Field(min_length=1, max_length=192)
    plan_item_id: str = Field(min_length=1, max_length=192)
    controller_item_state: Literal["active", "ready", "completed", "blocked", "abandoned"]
    closure_verification_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    budget_decision_ref: str = Field(min_length=1, max_length=192)
    budget_decision_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    predecessor_plan_revision_id: str = Field(min_length=1, max_length=192)
    predecessor_plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    predecessor_plan_revision: int = Field(ge=1)
    new_plan_revision_id: str = Field(min_length=1, max_length=192)

    @model_validator(mode="after")
    def validate_progress(self) -> Self:
        if canonical_sha256(self.proposal) != self.proposal_sha256:
            raise ValueError("progress proposal digest does not match")
        if (
            self.continuation.plan_revision_id
            != self.predecessor_plan_revision_id
        ):
            raise ValueError(
                "progress continuation must target the predecessor plan"
            )
        if (
            self.predecessor_plan_revision_id == self.new_plan_revision_id
            and self.controller_item_state != "active"
        ):
            raise ValueError("unchanged progress plan must keep its item active")
        completed = self.continuation.completed_plan_item_ids
        if self.controller_item_state == "completed":
            if completed != (self.plan_item_id,):
                raise ValueError("completed progress must name the controller item")
        elif self.plan_item_id in completed:
            raise ValueError("non-completed progress cannot claim completion")
        return self


class ProposalApplicationKind(StrEnum):
    PROGRESS = "progress"
    CONSULTATION = "consultation"
    TERMINAL = "terminal"


class ProposalApplicationRequest(WorkbenchV2Contract):
    """Controller-derived identity for consuming one durable typed proposal."""

    schema_version: Literal["1.0"] = B05_SCHEMA_VERSION
    proposal_id: str = Field(min_length=1, max_length=192)
    proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    source_step_id: str = Field(min_length=1, max_length=192)
    source_attempt_id: str = Field(min_length=1, max_length=192)
    application_kind: ProposalApplicationKind
    action_command_id: str = Field(min_length=1, max_length=192)
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_request_digest(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"request_sha256"})
        if canonical_sha256(unsigned) != self.request_sha256:
            raise ValueError("proposal application request digest does not match")
        return self


class ProposalAppliedEventData(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B05_SCHEMA_VERSION
    application: ProposalApplicationRequest
    result_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    application_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_application_digest(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"application_sha256"})
        if canonical_sha256(unsigned) != self.application_sha256:
            raise ValueError("proposal application receipt digest does not match")
        return self


def proposal_applied_body(
    application: ProposalApplicationRequest,
    *,
    result_sha256: str,
) -> ProposalAppliedEventData:
    unsigned = {
        "schema_version": B05_SCHEMA_VERSION,
        "application": application.model_dump(mode="json"),
        "result_sha256": result_sha256,
    }
    return ProposalAppliedEventData(
        application=application,
        result_sha256=result_sha256,
        application_sha256=canonical_sha256(unsigned),
    )


class PlanPredecessorFence(WorkbenchV2Contract):
    plan_revision_id: str | None = None
    plan_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    revision: int = Field(ge=0)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    generation: int = Field(ge=1)
    lease_id: str = Field(min_length=1, max_length=192)

    @model_validator(mode="after")
    def validate_predecessor(self) -> Self:
        if (self.plan_revision_id is None) != (self.plan_sha256 is None):
            raise ValueError("predecessor plan identity and digest must appear together")
        if (self.revision == 0) != (self.plan_revision_id is None):
            raise ValueError("only an initial plan has predecessor revision zero")
        return self


class PlanCommittedEventData(WorkbenchV2Contract):
    plan: PlanRevision
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    predecessor: PlanPredecessorFence
    proposal_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_plan_digest(self) -> Self:
        if canonical_sha256(self.plan) != self.plan_sha256:
            raise ValueError("committed plan digest does not match")
        require_autonomous_loop_plan(self.plan)
        return self


def latest_plan_revision(state: B05FoldState) -> PlanRevision:
    plans = tuple(
        item.body.plan
        for item in state.decoded_events
        if isinstance(item.body, PlanCommittedEventData)
    )
    if not plans:
        raise B05ConflictError("B05 has no durable PlanRevision")
    latest = plans[-1]
    if latest.revision != len(plans):
        raise B05CorruptionError("B05 PlanRevision sequence is discontinuous")
    return require_autonomous_loop_plan(latest)


def open_step_plan_item_id(state: B05FoldState) -> str | None:
    """Derive the unique open Step item without importing the Step module."""

    prepared: dict[str, str] = {}
    closed: set[str] = set()
    for item in state.decoded_events:
        if item.record.event_type == "b05.step.prepared":
            snapshot = getattr(item.body, "prepared", None)
            if snapshot is None:
                raise B05CorruptionError("Step prepared body is not registered correctly")
            prepared[snapshot.step.step_id] = snapshot.activation.active_plan_item_id
        elif item.record.event_type == "b05.step.closed":
            step = getattr(item.body, "step", None)
            if step is None:
                raise B05CorruptionError("Step closed body is not registered correctly")
            closed.add(step.step_id)
    open_items = tuple(
        item_id for step_id, item_id in prepared.items() if step_id not in closed
    )
    if len(open_items) > 1:
        raise B05CorruptionError("B05 fold contains more than one open Step")
    return open_items[0] if open_items else None


def advance_fold_for_fact(
    state: B05FoldState, fact: DomainMutationFact, *, generation: int
) -> B05FoldState:
    """Advance only the envelope chain while assembling one atomic transaction."""

    try:
        event_sha = str(fact.payload["event_sha256"])
        owner_sha = str(fact.payload["basis"]["main_agent_owner_sha256"])
    except (KeyError, TypeError) as exc:
        raise B05CorruptionError("cannot advance an invalid B05 fact") from exc
    return B05FoldState(
        execution_id=state.execution_id,
        aggregate_revision=state.aggregate_revision + 1,
        head_event_sha256=event_sha,
        main_agent_owner_sha256=owner_sha,
        generation=generation,
        decoded_events=state.decoded_events,
    )


def eligible_plan_item_ids(plan: PlanRevision) -> tuple[str, ...]:
    require_autonomous_loop_plan(plan)
    by_id = {item.item_id: item for item in plan.items}
    active = tuple(
        item.item_id for item in plan.items if item.state is PlanItemState.ACTIVE
    )
    if len(active) > 1:
        raise B05CorruptionError("latest PlanRevision has multiple active items")
    if active:
        return active
    return tuple(
        item.item_id
        for item in plan.items
        if item.state is PlanItemState.READY
        and all(
            by_id[dependency].state is PlanItemState.COMPLETED
            for dependency in item.depends_on
        )
    )


def completed_plan_item_lineage(
    plan: PlanRevision,
    root_item_ids: tuple[str, ...] | frozenset[str] | set[str],
) -> tuple[str, ...]:
    """Return completed roots and their transitive completed dependencies."""

    by_id = {item.item_id: item for item in plan.items}
    pending = list(root_item_ids)
    lineage: set[str] = set()
    while pending:
        item_id = pending.pop()
        if item_id in lineage:
            continue
        item = by_id.get(item_id)
        if item is None or item.state is not PlanItemState.COMPLETED:
            raise B05CorruptionError(
                "completed PlanItem lineage contains a missing or incomplete item"
            )
        lineage.add(item_id)
        pending.extend(item.depends_on)
    return tuple(item.item_id for item in plan.items if item.item_id in lineage)


def _stable_ref(prefix: str, *parts: object) -> str:
    digest = canonical_sha256([str(item) for item in parts])
    return f"{prefix}-{digest[:48]}"


def _main_owner(task: TaskExecution) -> AgentExecutionOwner:
    return AgentExecutionOwner(
        task_execution_id=task.execution_id,
        identity=task.main_agent_identity,
    )


def _initial_plan(
    task: TaskExecution,
    *,
    command_id: str,
    sequence: int,
    occurred_at_unix_ms: int,
) -> PlanRevision:
    acceptance = task.acceptance_contract
    plan_id = _stable_ref(
        "agent-loop-plan",
        task.execution_id,
        1,
        canonical_sha256(acceptance),
        command_id,
    )
    loop_item_id = _stable_ref(
        "agent-loop-item",
        task.execution_id,
        canonical_sha256(task.goal),
        canonical_sha256(acceptance),
    )
    return PlanRevision(
        schema_version="2.0",
        plan_revision_id=plan_id,
        task_execution_id=task.execution_id,
        proposed_by=_main_owner(task),
        generation_fence=task.generation,
        committed_by_controller=True,
        revision=1,
        previous_plan_revision_id=None,
        reason=(
            "Controller initialized one durable autonomous Agent loop. The model "
            "owns planning, tool use, Child delegation, self-review, and the "
            "terminal decision inside that continuous loop."
        ),
        goal_sha256=canonical_sha256(task.goal),
        acceptance_contract_sha256=canonical_sha256(acceptance),
        items=(
            PlanItem(
                item_id=loop_item_id,
                objective=(
                    "Continue the complete frozen Task autonomously until the "
                    "model submits its terminal result."
                ),
                acceptance_criteria=(acceptance.summary,),
                # The business loop stays active while individual Steps open/close.
                state=PlanItemState.ACTIVE,
                delegation_candidate=False,
                tool_disclosure_intent=StepToolDisclosureIntent.GENERIC,
            ),
        ),
        goal_coverage_item_ids=(loop_item_id,),
        acceptance_coverage=tuple(
            PlanAcceptanceCoverage(
                acceptance_criterion_sha256=canonical_sha256(criterion),
                plan_item_ids=(loop_item_id,),
                evidence_requirement_ids=(),
            )
            for criterion in acceptance.criteria
        ),
        unknowns=(),
        evidence_requirements=(),
        parallel_groups=(),
        child_candidate_item_ids=(),
        stop_conditions=(
            "Stop when the model submits a structurally valid terminal result.",
            "Stop on cancellation, framework refusal, or an unrecoverable physical "
            "execution failure.",
        ),
        committed_sequence=sequence,
        committed_at_unix_ms=occurred_at_unix_ms,
    ).validate_for_commit(task_execution=task)


def is_autonomous_loop_plan(plan: PlanRevision) -> bool:
    """Identify the new one-item runtime scaffold without trusting display text."""

    if not isinstance(plan, PlanRevision) or len(plan.items) != 1:
        return False
    item = plan.items[0]
    return bool(
        item.item_id.startswith(AUTONOMOUS_LOOP_ITEM_PREFIX)
        and plan.goal_coverage_item_ids == (item.item_id,)
        and not plan.unknowns
        and not plan.evidence_requirements
        and not plan.parallel_groups
        and not plan.child_candidate_item_ids
        and all(
            coverage.plan_item_ids == (item.item_id,)
            and not coverage.evidence_requirement_ids
            for coverage in plan.acceptance_coverage
        )
    )


def require_autonomous_loop_plan(plan: PlanRevision) -> PlanRevision:
    if not is_autonomous_loop_plan(plan):
        raise B05CorruptionError("unsupported durable agent protocol")
    return plan


class PlanningController:
    def __init__(
        self,
        *,
        admission: AdmissionSnapshotPort | None,
        domain_reader: B05DomainReader | None,
        writer: B05FencedWriter | None,
        codec: B05EventCodec | None,
        cross_domain_gate: CrossDomainObligationGate | None = None,
        authority_ref: str = B05_AUTHORITY_REF,
    ) -> None:
        self._admission = admission
        self._reader = domain_reader
        self._writer = writer
        self._codec = codec
        self._cross_domain_gate = cross_domain_gate
        self._authority_ref = authority_ref

    def _ports(self) -> tuple[AdmissionSnapshotPort, B05DomainReader, B05FencedWriter, B05EventCodec]:
        if any(
            item is None
            for item in (self._admission, self._reader, self._writer, self._codec)
        ):
            raise B05DormantError("B05 planning adapters are not fully composed")
        return self._admission, self._reader, self._writer, self._codec  # type: ignore[return-value]

    def _assert_cross_domain_clear(self, execution_id: str, *, operation: str) -> None:
        if self._cross_domain_gate is None:
            raise B05DormantError("B05 cross-domain obligation gate is not composed")
        self._cross_domain_gate.assert_clear(execution_id, operation=operation)

    def commit_initial_plan(
        self,
        execution_id: str,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> PlanRevision:
        admission, reader, writer, codec = self._ports()
        semantic_digest = canonical_sha256(
            {"operation": "initial_plan", "execution_id": execution_id}
        )
        state = codec.read_fold(reader, execution_id)
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic_digest,
            event_type=PLAN_COMMITTED_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, PlanCommittedEventData)
            return require_autonomous_loop_plan(replay.plan)
        self._assert_cross_domain_clear(execution_id, operation="commit_initial_plan")
        snapshot = admission.read_admission_snapshot(execution_id)
        if snapshot is None:
            raise B05DormantError("frozen admission snapshot is unavailable")
        view = reader.read_lifecycle_view(execution_id)
        if view.task_execution.current_plan_revision_id is not None:
            raise B05ConflictError("initial PlanRevision already exists")
        if canonical_sha256(snapshot.request.goal) != canonical_sha256(
            view.task_execution.goal
        ) or canonical_sha256(snapshot.request.acceptance_contract) != canonical_sha256(
            view.task_execution.acceptance_contract
        ):
            raise B05CorruptionError("admission and B04 frozen task facts disagree")
        plan = require_autonomous_loop_plan(_initial_plan(
            view.task_execution,
            command_id=command_id,
            sequence=view.head_sequence + 1,
            occurred_at_unix_ms=occurred_at_unix_ms,
        ))
        predecessor = PlanPredecessorFence(
            revision=0,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            generation=view.generation,
            lease_id=lease_fence.lease_id,
        )
        body = PlanCommittedEventData(
            plan=plan,
            plan_sha256=canonical_sha256(plan),
            predecessor=predecessor,
        )
        fact = codec.make_fact(
            event_type=PLAN_COMMITTED_EVENT,
            body=body,
            command_id=command_id,
            command_payload_sha256=semantic_digest,
            basis=basis_from_view(view, lease_fence),
            previous_state=state,
        )
        writer.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            proposal=PerTaskMutationProposal(
                authority_ref=self._authority_ref,
                operation="b05.plan.commit",
                task_phase=TaskPhase.PLANNING,
                current_plan_revision_id=plan.plan_revision_id,
                facts=(fact,),
                occurred_at_unix_ms=occurred_at_unix_ms,
            ),
            observed_wall_clock_unix_ms=occurred_at_unix_ms,
        )
        return plan

    def activate_plan_item(
        self,
        execution_id: str,
        *,
        plan_item_ref: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> PlanRevision:
        """Controller-only activation of one eligible item from the durable plan head."""

        admission, reader, writer, codec = self._ports()
        semantic = canonical_sha256(
            {
                "operation": "activate_plan_item",
                "execution_id": execution_id,
                "plan_item_ref": plan_item_ref,
            }
        )
        state = codec.read_fold(reader, execution_id)
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic,
            event_type=PLAN_COMMITTED_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, PlanCommittedEventData)
            return replay.plan
        self._assert_cross_domain_clear(execution_id, operation="activate_plan_item")
        if open_step_plan_item_id(state) is not None:
            raise B05ConflictError("an open Step already owns the active PlanItem")
        predecessor = latest_plan_revision(state)
        eligible = eligible_plan_item_ids(predecessor)
        if plan_item_ref not in eligible:
            raise B05ProposalError("PlanItem is not eligible for activation")
        has_active = any(
            item.state is PlanItemState.ACTIVE for item in predecessor.items
        )
        snapshot = admission.read_admission_snapshot(execution_id)
        if snapshot is None:
            raise B05DormantError("frozen admission snapshot is unavailable")
        view = reader.read_lifecycle_view(execution_id)
        task = view.task_execution
        if (
            task.current_plan_revision_id != predecessor.plan_revision_id
            or snapshot.request.goal != task.goal
            or snapshot.request.acceptance_contract != task.acceptance_contract
        ):
            raise B05ConflictError("activation admission/plan/task fence is stale")
        if predecessor.generation_fence != view.generation:
            raise B05ConflictError(
                "plan generation must be rebound before PlanItem activation"
            )
        if has_active:
            return predecessor
        plan_id = _stable_ref(
            "plan",
            execution_id,
            predecessor.revision + 1,
            predecessor.plan_revision_id,
            "activate",
            plan_item_ref,
            view.generation,
            command_id,
        )
        plan = require_autonomous_loop_plan(predecessor.model_copy(
            update={
                "plan_revision_id": plan_id,
                "revision": predecessor.revision + 1,
                "previous_plan_revision_id": predecessor.plan_revision_id,
                "reason": "Controller activated the next dependency-eligible PlanItem.",
                "proposed_by": _main_owner(task),
                "generation_fence": view.generation,
                "items": tuple(
                    item.model_copy(update={"state": PlanItemState.ACTIVE})
                    if item.item_id == plan_item_ref
                    else item
                    for item in predecessor.items
                ),
                "committed_sequence": view.head_sequence + 1,
                "committed_at_unix_ms": occurred_at_unix_ms,
            }
        ).validate_for_commit(task_execution=task))
        predecessor_fence = PlanPredecessorFence(
            plan_revision_id=predecessor.plan_revision_id,
            plan_sha256=canonical_sha256(predecessor),
            revision=predecessor.revision,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            generation=view.generation,
            lease_id=lease_fence.lease_id,
        )
        body = PlanCommittedEventData(
            plan=plan,
            plan_sha256=canonical_sha256(plan),
            predecessor=predecessor_fence,
        )
        fact = codec.make_fact(
            event_type=PLAN_COMMITTED_EVENT,
            body=body,
            command_id=command_id,
            command_payload_sha256=semantic,
            basis=basis_from_view(view, lease_fence),
            previous_state=state,
        )
        writer.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            proposal=PerTaskMutationProposal(
                authority_ref=self._authority_ref,
                operation="b05.plan.activate_item",
                task_phase=TaskPhase.EXECUTING,
                current_plan_revision_id=plan.plan_revision_id,
                facts=(fact,),
                occurred_at_unix_ms=occurred_at_unix_ms,
            ),
            observed_wall_clock_unix_ms=occurred_at_unix_ms,
        )
        return plan

    def rebind_plan_generation(
        self,
        execution_id: str,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> PlanRevision:
        """Rebind an idle durable plan after resume without inventing work progress."""

        admission, reader, writer, codec = self._ports()
        semantic = canonical_sha256(
            {"operation": "rebind_plan_generation", "execution_id": execution_id}
        )
        state = codec.read_fold(reader, execution_id)
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic,
            event_type=PLAN_COMMITTED_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, PlanCommittedEventData)
            return replay.plan
        self._assert_cross_domain_clear(execution_id, operation="rebind_plan_generation")
        predecessor = latest_plan_revision(state)
        view = reader.read_lifecycle_view(execution_id)
        if predecessor.generation_fence == view.generation:
            return predecessor
        if open_step_plan_item_id(state) is not None:
            raise B05ConflictError(
                "an open Step must recover and close before plan generation rebind"
            )
        has_active = any(
            item.state is PlanItemState.ACTIVE for item in predecessor.items
        )
        snapshot = admission.read_admission_snapshot(execution_id)
        task = view.task_execution
        if (
            snapshot is None
            or task.lifecycle_state is not TaskLifecycleState.ACTIVE
            or task.current_plan_revision_id != predecessor.plan_revision_id
            or snapshot.request.goal != task.goal
            or snapshot.request.acceptance_contract != task.acceptance_contract
        ):
            raise B05ConflictError("idle plan generation rebind fence is stale")
        plan_id = _stable_ref(
            "plan",
            execution_id,
            predecessor.revision + 1,
            predecessor.plan_revision_id,
            "generation-rebind",
            view.generation,
        )
        plan = predecessor.model_copy(
            update={
                "plan_revision_id": plan_id,
                "revision": predecessor.revision + 1,
                "previous_plan_revision_id": predecessor.plan_revision_id,
                "reason": (
                    "Controller rebound the active pre-Step plan after MainSession resume."
                    if has_active
                    else "Controller rebound the idle plan after MainSession resume."
                ),
                "proposed_by": _main_owner(task),
                "generation_fence": view.generation,
                "committed_sequence": view.head_sequence + 1,
                "committed_at_unix_ms": occurred_at_unix_ms,
            }
        ).validate_for_commit(task_execution=task)
        predecessor_fence = PlanPredecessorFence(
            plan_revision_id=predecessor.plan_revision_id,
            plan_sha256=canonical_sha256(predecessor),
            revision=predecessor.revision,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            generation=view.generation,
            lease_id=lease_fence.lease_id,
        )
        body = PlanCommittedEventData(
            plan=plan,
            plan_sha256=canonical_sha256(plan),
            predecessor=predecessor_fence,
        )
        fact = codec.make_fact(
            event_type=PLAN_COMMITTED_EVENT,
            body=body,
            command_id=command_id,
            command_payload_sha256=semantic,
            basis=basis_from_view(view, lease_fence),
            previous_state=state,
        )
        writer.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            proposal=PerTaskMutationProposal(
                authority_ref=self._authority_ref,
                operation="b05.plan.rebind_generation",
                task_phase=TaskPhase.PLANNING,
                current_plan_revision_id=plan.plan_revision_id,
                facts=(fact,),
                occurred_at_unix_ms=occurred_at_unix_ms,
            ),
            observed_wall_clock_unix_ms=occurred_at_unix_ms,
        )
        return plan


__all__ = [
    "AUTONOMOUS_LOOP_ITEM_PREFIX",
    "B05_AUTHORITY_REF",
    "B05ConflictError",
    "B05CorruptionError",
    "B05DomainReader",
    "B05DormantError",
    "B05Error",
    "B05EventBodyCodec",
    "B05EventBodyDecodeContext",
    "B05EventBasis",
    "B05EventCodec",
    "B05EventEnvelope",
    "B05FencedWriter",
    "B05FoldState",
    "B05ProposalError",
    "ChildResultReviewProposal",
    "DecodedB05Event",
    "PLAN_COMMITTED_EVENT",
    "PROGRESS_COMMITTED_EVENT",
    "PlanCommittedEventData",
    "PlanPredecessorFence",
    "PlanningController",
    "ProgressCommittedEventData",
    "ProgressProposal",
    "ToolCallProposal",
    "advance_fold_for_fact",
    "basis_from_view",
    "completed_plan_item_lineage",
    "eligible_plan_item_ids",
    "latest_plan_revision",
    "is_autonomous_loop_plan",
    "require_autonomous_loop_plan",
    "open_step_plan_item_id",
]
