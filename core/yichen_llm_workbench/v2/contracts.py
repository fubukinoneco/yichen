from __future__ import annotations

import copy
import hashlib
import json
import math
import re
from collections.abc import Mapping as MappingABC
from collections.abc import Sequence as SequenceABC
from dataclasses import dataclass
from enum import StrEnum
from types import MappingProxyType
from typing import Annotated, Any, Callable, Literal, Mapping, Self, get_args, get_origin

from pydantic import (
    BaseModel,
    BeforeValidator,
    ConfigDict,
    Field,
    JsonValue,
    TypeAdapter,
    field_serializer,
    field_validator,
    model_serializer,
    model_validator,
)
from pydantic.json_schema import SkipJsonSchema
from pydantic_core import core_schema
from jsonschema import Draft202012Validator

from .identity_contracts import (
    AUTHORITY_NAMESPACE_PATTERN,
    CHILD_NAME_CATEGORIES,
    REFERENCE_PATTERN,
    SHA256_PATTERN,
    AgentIdentity,
    AgentIdentityRef,
    AgentKind,
    AgentNameCategory,
    AgentNameSnapshot,
    DisplayLanguage,
    NameLease,
    NameLeaseKind,
    NameLeaseState,
    TitleSourcePolicySnapshot,
)
from .measurements import (
    FRAMEWORK_BUDGET_DIMENSIONS,
    BudgetMeasurement,
    MeasuredBudgetVector,
    MeasurementState,
    PROVIDER_OBSERVATION_DIMENSIONS,
)
from .timing_diagnostics import (
    record_canonical_json_call,
    record_probe_metric,
    timing_span,
)


WORKBENCH_V2_SCHEMA_VERSION: Literal["2.0"] = "2.0"
IDEMPOTENCY_KEY_PATTERN = r"^[!-~]{1,200}$"
MEDIA_TYPE_PATTERN = r"^[a-z0-9][a-z0-9!#$&^_.+-]*/[a-z0-9][a-z0-9!#$&^_.+-]*$"
MAX_PLAN_ITEMS = 512
MAX_TASK_BINDINGS = 256

CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3 = "b08.child-terminal-actual-usage-v3"
CHILD_FRAMEWORK_USAGE_METHOD_V4 = "b08.child-terminal-framework-usage-v4"
ChildTerminalMeasurementMethodRef = Literal[
    "b08.child-terminal-actual-usage-v3",
    "b08.child-terminal-framework-usage-v4",
]

_LEGACY_CHILD_PROVIDER_BUDGET_FIELDS = (
    "budget_consumed",
    "budget_refunded",
)

_JSON_ADAPTER = TypeAdapter(JsonValue)


def validate_child_terminal_measurement(
    *,
    measured_usage: MeasuredBudgetVector | None,
    measurement_method_ref: ChildTerminalMeasurementMethodRef | None,
    budget_consumed: BudgetVector | None = None,
    budget_refunded: BudgetVector | None = None,
) -> None:
    """Validate Child accounting without making provider telemetry authoritative."""

    if (measured_usage is None) != (measurement_method_ref is None):
        raise ValueError("Child terminal measurement requires its method")
    if measured_usage is None or measurement_method_ref == CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3:
        return

    # Provider observations remain outside Child lifecycle facts. V4 records
    # only framework-owned dimensions; provider token/cost fields must be
    # omitted so they cannot become persisted B06 facts.
    del budget_consumed, budget_refunded
    for dimension in FRAMEWORK_BUDGET_DIMENSIONS:
        measurement = getattr(measured_usage, dimension)
        if measurement.state is not MeasurementState.KNOWN:
            raise ValueError(
                "framework-owned Child usage requires known framework dimensions"
            )
    explicit_provider_dimensions = tuple(
        dimension
        for dimension in PROVIDER_OBSERVATION_DIMENSIONS
        if dimension in measured_usage.model_fields_set
    )
    if explicit_provider_dimensions:
        raise ValueError(
            "framework-owned Child usage requires provider observations to remain omitted"
        )


def _serialize_legacy_child_provider_budgets(
    *,
    payload: dict[str, Any],
    measured_usage: MeasuredBudgetVector | None,
    measurement_method_ref: ChildTerminalMeasurementMethodRef | None,
    budgets: Mapping[str, _LegacyCompatibleChildBudgetVector],
) -> dict[str, Any]:
    """Restore the exact V3 duplicate provider-budget wire shape on output."""

    if (
        measurement_method_ref != CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3
        or measured_usage is None
    ):
        return payload

    default_consumed: dict[str, int] = {}
    for dimension in PROVIDER_OBSERVATION_DIMENSIONS:
        measurement = getattr(measured_usage, dimension)
        default_consumed[dimension] = (
            int(measurement.value)
            if measurement.state is MeasurementState.KNOWN
            and measurement.value is not None
            else 0
        )
    defaults = {
        "budget_consumed": default_consumed,
        "budget_refunded": {
            dimension: 0 for dimension in PROVIDER_OBSERVATION_DIMENSIONS
        },
    }
    for budget_field in _LEGACY_CHILD_PROVIDER_BUDGET_FIELDS:
        budget = payload.get(budget_field)
        if not isinstance(budget, dict):
            continue
        source = budgets[budget_field]
        explicit = {
            dimension: getattr(source, dimension)
            for dimension in PROVIDER_OBSERVATION_DIMENSIONS
            if dimension in source.model_fields_set
        }
        budget.update(explicit or defaults[budget_field])
    return payload


def _require_exact_true(value: Any) -> bool:
    if value is not True:
        raise ValueError("value must be the JSON boolean true")
    return value


def _require_exact_false(value: Any) -> bool:
    if value is not False:
        raise ValueError("value must be the JSON boolean false")
    return value


def _require_exact_zero(value: Any) -> int:
    if type(value) is not int or value != 0:
        raise ValueError("value must be the JSON integer zero")
    return value


RequiredTrue = Annotated[Literal[True], BeforeValidator(_require_exact_true)]
RequiredFalse = Annotated[Literal[False], BeforeValidator(_require_exact_false)]
RequiredZero = Annotated[Literal[0], BeforeValidator(_require_exact_zero)]


class _ReadOnlyJsonMapping(MappingABC[str, Any]):
    __slots__ = ("_mapping", "_json_compatible", "_canonical_sha256")
    _mapping: MappingABC[str, Any]

    def __init__(self, items: Any) -> None:
        owned = {}
        compatible = True
        for key, value in items:
            frozen = _freeze_json_containers(value)
            owned[key] = frozen
            compatible = compatible and isinstance(key, str) and _is_owned_json_node(frozen)
        object.__setattr__(self, "_mapping", MappingProxyType(owned))
        object.__setattr__(self, "_json_compatible", compatible)
        object.__setattr__(self, "_canonical_sha256", None)

    def __setattr__(self, _name: str, _value: Any) -> None:
        raise TypeError("validated JSON objects are read-only")

    def __getitem__(self, key: str) -> Any:
        return self._mapping[key]

    def __iter__(self):
        return iter(self._mapping)

    def __len__(self) -> int:
        return len(self._mapping)

    def items(self):
        return self._mapping.items()

    def values(self):
        return self._mapping.values()

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, MappingABC):
            return False
        return dict(self.items()) == dict(other.items())

    def __repr__(self) -> str:
        return repr(_thaw_json_containers(self))

    def __copy__(self) -> Self:
        return self

    def __deepcopy__(self, _memo: dict[int, Any]) -> Self:
        return self


class _ReadOnlyJsonSequence(SequenceABC[Any]):
    __slots__ = ("_items", "_json_compatible", "_canonical_sha256")

    def __init__(self, items: Any) -> None:
        owned = tuple(_freeze_json_containers(item) for item in items)
        object.__setattr__(self, "_items", owned)
        object.__setattr__(self, "_json_compatible", all(_is_owned_json_node(item) for item in owned))
        object.__setattr__(self, "_canonical_sha256", None)

    def __setattr__(self, _name: str, _value: Any) -> None:
        raise TypeError("validated JSON arrays are read-only")

    def __getitem__(self, index):
        return self._items[index]

    def __len__(self) -> int:
        return len(self._items)

    def __eq__(self, other: object) -> bool:
        if isinstance(other, (str, bytes, bytearray)) or not isinstance(
            other, SequenceABC
        ):
            return False
        return tuple(self) == tuple(other)

    def __repr__(self) -> str:
        return repr(_thaw_json_containers(self))

    def __copy__(self) -> Self:
        return self

    def __deepcopy__(self, _memo: dict[int, Any]) -> Self:
        return self


def _is_owned_json_node(value: Any) -> bool:
    if isinstance(value, (_ReadOnlyJsonMapping, _ReadOnlyJsonSequence)):
        return value._json_compatible
    if isinstance(value, float):
        return math.isfinite(value)
    return value is None or isinstance(value, (str, bool, int))


def _freeze_json_containers(value: Any) -> Any:
    if isinstance(value, (_ReadOnlyJsonMapping, _ReadOnlyJsonSequence, BaseModel)):
        return value
    if isinstance(value, dict):
        return _ReadOnlyJsonMapping(value.items())
    if isinstance(value, list):
        return _ReadOnlyJsonSequence(value)
    if isinstance(value, tuple):
        return tuple(_freeze_json_containers(item) for item in value)
    return value


def _thaw_json_containers(value: Any) -> Any:
    if isinstance(value, _ReadOnlyJsonMapping):
        return {
            key: _thaw_json_containers(nested) for key, nested in value.items()
        }
    if isinstance(value, _ReadOnlyJsonSequence):
        return [_thaw_json_containers(item) for item in value]
    if isinstance(value, dict):
        return {
            key: _thaw_json_containers(nested) for key, nested in value.items()
        }
    if isinstance(value, list):
        return [_thaw_json_containers(item) for item in value]
    if isinstance(value, tuple):
        return tuple(_thaw_json_containers(item) for item in value)
    return value


_RUNTIME_CONTRACT_ACCEPTANCE = object()


@dataclass(frozen=True, slots=True)
class _ContractCopyContext:
    target: BaseModel
    source: BaseModel
    fields_set: frozenset[str]
    changed_fields: frozenset[str]


@dataclass(frozen=True, slots=True)
class _ContractPayloadContext:
    target: BaseModel
    payload_owner: BaseModel | None = None


def _has_json_containers(annotation: Any) -> bool:
    if annotation is JsonValue or annotation is Any:
        return True
    if get_origin(annotation) in {dict, list, tuple, MappingABC, SequenceABC}:
        return True
    return any(_has_json_containers(item) for item in get_args(annotation))


def _validate_owned_json_payload(value: Any, handler: Any, info: Any) -> Any:
    context = info.context
    if isinstance(context, _ContractPayloadContext):
        owner = context.payload_owner
        if (
            isinstance(owner, WorkbenchV2Contract)
            and owner.__dict__.get("_runtime_contract_acceptance")
            is _RUNTIME_CONTRACT_ACCEPTANCE
            and value is getattr(owner, "payload", None)
            and type(value) is _ReadOnlyJsonMapping
            and type(owner).model_fields["payload"].annotation
            == type(context.target).model_fields["payload"].annotation
        ):
            return value
        if context.payload_owner is not None:
            return handler(_thaw_json_containers(value))
    return handler(value)


class WorkbenchV2Contract(BaseModel):
    model_config = ConfigDict(
        extra="forbid",
        frozen=True,
        strict=True,
        validate_default=True,
    )

    @classmethod
    def __get_pydantic_core_schema__(cls, source: Any, handler: Any) -> Any:
        schema = dict(handler(source))
        reference = schema.pop("ref", None)

        # Pydantic places model ``after`` validators outside the model schema.
        # Its model node already reuses existing instances, but those outer
        # validators would otherwise repeat. Gate only that top-level chain so
        # JSON keeps its native strict tuple/enum semantics and discriminated
        # unions still see an ordinary model-validator schema.
        current = schema
        while current.get("type") == "function-after":
            function_schema = dict(current["function"])
            validator = function_schema["function"]
            if function_schema["type"] == "no-info":

                def gated_after(value: Any, _validator=validator) -> Any:
                    if (
                        isinstance(value, cls)
                        and value.__dict__.get("_runtime_contract_acceptance")
                        is _RUNTIME_CONTRACT_ACCEPTANCE
                    ):
                        return value
                    return _validator(value)

            elif function_schema["type"] == "with-info":

                def gated_after(value: Any, info: Any, _validator=validator) -> Any:
                    if (
                        isinstance(value, cls)
                        and value.__dict__.get("_runtime_contract_acceptance")
                        is _RUNTIME_CONTRACT_ACCEPTANCE
                    ):
                        return value
                    return _validator(value, info)

            else:
                raise TypeError("unsupported Workbench model-after validator schema")
            function_schema["function"] = gated_after
            current["function"] = function_schema
            nested = dict(current["schema"])
            current["schema"] = nested
            current = nested

        model_fields = current.get("schema", {})
        while model_fields.get("type") in {"function-before", "function-wrap"}:
            model_fields = model_fields["schema"]
        if model_fields.get("type") == "model-fields":
            for field_name, field_schema in model_fields["fields"].items():
                if not _has_json_containers(cls.model_fields[field_name].annotation):
                    continue
                def accept_copied_field(value: Any, validate: Any, info: Any,
                                        _field=field_name) -> Any:
                    context = info.context
                    if (
                        isinstance(context, _ContractCopyContext)
                        and type(context.source) is cls
                        and type(context.target) is cls
                        and context.source.__dict__.get("_runtime_contract_acceptance")
                        is _RUNTIME_CONTRACT_ACCEPTANCE
                        and _field not in context.changed_fields
                        and value is getattr(context.source, _field)
                    ):
                        return value
                    return validate(
                        _thaw_json_containers(value)
                        if isinstance(context, _ContractCopyContext) else value
                    )

                original_field = field_schema["schema"]
                default_schema = (
                    dict(original_field) if original_field.get("type") == "default" else None
                )
                validation_schema = (
                    original_field["schema"] if default_schema is not None else original_field
                )
                ownership_schema = core_schema.json_or_python_schema(
                    json_schema=validation_schema,
                    python_schema=core_schema.with_info_wrap_validator_function(
                        accept_copied_field, validation_schema,
                    ),
                )
                if default_schema is not None:
                    default_schema["schema"] = ownership_schema
                    field_schema["schema"] = default_schema
                else:
                    field_schema["schema"] = ownership_schema

        def accept_validated(accepted: Any) -> Any:
            if type(accepted) is cls and cls.model_config.get("frozen") is True:
                object.__setattr__(
                    accepted, "_runtime_contract_acceptance",
                    _RUNTIME_CONTRACT_ACCEPTANCE,
                )
            return accepted

        return core_schema.no_info_after_validator_function(
            accept_validated,
            schema,
            ref=reference,
        )

    def model_post_init(self, __context: Any) -> None:
        if isinstance(__context, _ContractCopyContext) and __context.target is self:
            object.__setattr__(self, "__pydantic_fields_set__", set(__context.fields_set))
        for field_name in type(self).model_fields:
            current = getattr(self, field_name)
            if (
                isinstance(__context, _ContractCopyContext)
                and __context.target is self
                and __context.source.__dict__.get("_runtime_contract_acceptance")
                is _RUNTIME_CONTRACT_ACCEPTANCE
                and current is getattr(__context.source, field_name)
            ):
                continue
            frozen = _freeze_json_containers(current)
            if frozen is not current:
                object.__setattr__(self, field_name, frozen)

    @field_serializer("*", mode="wrap", check_fields=False)
    def serialize_read_only_json(self, value: Any, handler) -> Any:
        return handler(_thaw_json_containers(value))

    def model_copy(
        self,
        *,
        update: Mapping[str, Any] | None = None,
        deep: bool = False,
    ) -> Self:
        with timing_span("contracts.model-copy"):
            del deep
            payload = {
                name: getattr(self, name)
                for name in type(self).model_fields
            }
            if update:
                payload.update(update)
            target = type(self).__new__(type(self))
            context = _ContractCopyContext(
                target=target,
                source=self,
                fields_set=frozenset(self.model_fields_set).union(update or ()),
                changed_fields=frozenset(update or ()),
            )
            # Preserve frozen default values and explicit-field semantics before
            # cross-field validators, without reconstructing accepted children.
            return type(self).__pydantic_validator__.validate_python(
                payload, self_instance=target, context=context,
            )


def _deep_copy_finite_json(value: Any, *, field_name: str) -> Any:
    copied = copy.deepcopy(value)

    def visit(item: Any) -> None:
        if isinstance(item, float):
            if not math.isfinite(item):
                raise ValueError(f"{field_name} must contain only finite JSON numbers")
            return
        if isinstance(item, MappingABC):
            for key, nested in item.items():
                if not isinstance(key, str):
                    raise ValueError(f"{field_name} JSON object keys must be strings")
                visit(nested)
            return
        if isinstance(item, SequenceABC) and not isinstance(
            item, (str, bytes, bytearray)
        ):
            for nested in item:
                visit(nested)

    visit(copied)
    return _thaw_json_containers(copied)


def _owned_json_encoder_default(value: Any) -> Any:
    # Adapt one container at a time; the encoder walks its immutable children.
    if isinstance(value, _ReadOnlyJsonMapping) and value._json_compatible:
        return dict(value.items())
    if isinstance(value, _ReadOnlyJsonSequence) and value._json_compatible:
        return value._items
    raise TypeError(f"unsupported JSON value: {type(value).__name__}")


def canonical_json_bytes(value: BaseModel | JsonValue) -> bytes:
    with timing_span("contracts.canonical-json-bytes"):
        if isinstance(value, BaseModel):
            payload: Any = value.model_dump(
                mode="json",
                by_alias=True,
                exclude_none=False,
            )
        elif isinstance(value, (_ReadOnlyJsonMapping, _ReadOnlyJsonSequence)) and value._json_compatible:
            payload = value
        else:
            payload = _JSON_ADAPTER.validate_python(
                _thaw_json_containers(value),
                strict=True,
            )
        try:
            encoded = json.dumps(
                payload,
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
                allow_nan=False,
                default=_owned_json_encoder_default,
            )
        except (TypeError, ValueError) as exc:
            raise ValueError("value is not canonical finite JSON") from exc
        try:
            encoded_bytes = encoded.encode("utf-8")
        except UnicodeEncodeError as exc:
            raise ValueError("value contains non-canonical Unicode") from exc
        output_bytes = len(encoded_bytes)
        record_probe_metric(
            "contracts.canonical-json-output-bytes",
            units=output_bytes,
        )
        record_canonical_json_call(output_bytes)
        return encoded_bytes


def _is_runtime_accepted_contract(value: object) -> bool:
    return (
        isinstance(value, WorkbenchV2Contract)
        and value.__dict__.get("_runtime_contract_acceptance")
        is _RUNTIME_CONTRACT_ACCEPTANCE
    )


def _cached_immutable_digest(
    value: object,
    encoding: Literal["canonical", "tool"],
    compute: Callable[[], str],
) -> str:
    accepted = _is_runtime_accepted_contract(value)
    cache_field = f"_runtime_{encoding}_sha256"
    if accepted:
        cached = value.__dict__.get(cache_field)
        if cached is not None:
            return cached
    digest = compute()
    if accepted:
        # Wire encodings remain distinct; retain only their small digests.
        object.__setattr__(value, cache_field, digest)
    return digest


def canonical_sha256(value: BaseModel | JsonValue) -> str:
    if isinstance(value, (_ReadOnlyJsonMapping, _ReadOnlyJsonSequence)) and value._json_compatible:
        digest = value._canonical_sha256
        if digest is None:
            digest = hashlib.sha256(canonical_json_bytes(value)).hexdigest()
            object.__setattr__(value, "_canonical_sha256", digest)
        return digest
    return _cached_immutable_digest(
        value,
        "canonical",
        lambda: hashlib.sha256(canonical_json_bytes(value)).hexdigest(),
    )


def _validate_visible_text(value: str, *, field_name: str) -> str:
    if value != value.strip() or not value:
        raise ValueError(f"{field_name} must be non-blank and already trimmed")
    if any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in value):
        raise ValueError(f"{field_name} contains control characters")
    return value


def validate_delivery_text(value: str, *, field_name: str) -> str:
    """Task and answer bodies may contain formatting; identity/display labels may not."""
    if value != value.strip() or not value:
        raise ValueError(f"{field_name} must be non-blank and already trimmed")
    if any(
        (ord(character) < 32 and character not in "\n\r\t")
        or 127 <= ord(character) <= 159
        for character in value
    ):
        raise ValueError(f"{field_name} contains control characters")
    return value


def _same_identity(left: AgentIdentity | AgentIdentityRef, right: AgentIdentity | AgentIdentityRef) -> bool:
    return (
        left.agent_authority_namespace == right.agent_authority_namespace
        and left.agent_id == right.agent_id
    )


class TaskLifecycleState(StrEnum):
    QUEUED = "queued"
    ACTIVE = "active"
    WAITING_FOR_BEICHEN = "waiting_for_beichen"
    CANCELLING = "cancelling"
    FINALIZING = "finalizing"
    TERMINAL = "terminal"


class TerminalDisposition(StrEnum):
    COMPLETED = "completed"
    FAILED = "failed"
    BLOCKED = "blocked"
    CANCELLED = "cancelled"


class TaskPhase(StrEnum):
    INITIALIZING = "initializing"
    PLANNING = "planning"
    EXECUTING = "executing"
    REVIEWING = "reviewing"
    RECONCILING = "reconciling"


class TaskOriginKind(StrEnum):
    WORKBENCH_USER = "workbench_user"
    BEICHEN = "beichen"
    MODULE = "module"
    COMPONENT = "component"
    LEGACY_ADAPTER = "legacy_adapter"


class AgentLogicalState(StrEnum):
    RESERVED = "reserved"
    READY = "ready"
    RUNNING = "running"
    WAITING = "waiting"
    CANCELLING = "cancelling"
    FINALIZING = "finalizing"
    TERMINAL = "terminal"


class AgentSessionState(StrEnum):
    CREATED = "created"
    LEASED = "leased"
    RUNNING = "running"
    RELEASING = "releasing"
    RELEASED = "released"
    LOST = "lost"


class PlanItemState(StrEnum):
    CANDIDATE = "candidate"
    READY = "ready"
    ACTIVE = "active"
    COMPLETED = "completed"
    ABANDONED = "abandoned"
    BLOCKED = "blocked"


class StepToolDisclosureIntent(StrEnum):
    """Durable marker for the Task-authorized Step tool set."""

    GENERIC = "generic"


class StepState(StrEnum):
    PREPARED = "prepared"
    RUNNING = "running"
    CLOSING = "closing"
    CLOSED = "closed"


class StepOutcome(StrEnum):
    COMPLETED = "completed"
    FAILED = "failed"
    INTERRUPTED = "interrupted"
    CANCELLED = "cancelled"


class ToolAttemptState(StrEnum):
    REQUESTED = "requested"
    DISPATCHED = "dispatched"
    REJECTED = "rejected"
    FAILED = "failed"
    SUCCEEDED = "succeeded"
    CANCELLED = "cancelled"
    OUTCOME_UNKNOWN = "outcome_unknown"


TERMINAL_TOOL_ATTEMPT_STATES = frozenset(
    {
        ToolAttemptState.REJECTED,
        ToolAttemptState.FAILED,
        ToolAttemptState.SUCCEEDED,
        ToolAttemptState.CANCELLED,
        ToolAttemptState.OUTCOME_UNKNOWN,
    }
)


class ToolExecutionDisposition(StrEnum):
    NOT_EXECUTED = "not_executed"
    EXECUTED_NO_EFFECT = "executed_no_effect"
    EXECUTED_WITH_EFFECT = "executed_with_effect"
    OUTCOME_UNKNOWN = "outcome_unknown"


class TaskSubmitDisposition(StrEnum):
    ADMITTED = "admitted"
    AGENT_NAME_POOL_EXHAUSTED = "agent_name_pool_exhausted"


class TaskLookupDisposition(StrEnum):
    ACTIVE = "active"
    FINAL = "final"
    NOT_FOUND = "not_found"


class TaskCancelDisposition(StrEnum):
    CANCELLING = "cancelling"
    ALREADY_CANCELLING = "already_cancelling"
    ALREADY_TERMINAL = "already_terminal"
    NOT_FOUND = "not_found"


class ProvenanceSourceKind(StrEnum):
    TOOL = "tool"
    WEB_SEARCH = "web_search"
    WEB_OPEN = "web_open"
    FILE = "file"
    CHILD = "child"
    MODULE = "module"


class ChildWorkDisposition(StrEnum):
    STARTING = "starting"
    RUNNING = "running"
    REPORTING = "reporting"
    COMPLETED = "completed"
    FAILED = "failed"
    CANCELLED = "cancelled"
    LOST = "lost"


TERMINAL_CHILD_WORK_DISPOSITIONS = frozenset(
    {
        ChildWorkDisposition.COMPLETED,
        ChildWorkDisposition.FAILED,
        ChildWorkDisposition.CANCELLED,
        ChildWorkDisposition.LOST,
    }
)


class ChildDeliveryState(StrEnum):
    NONE = "none"
    COMMITTED = "committed"
    NOTIFIED = "notified"
    CONSUMED = "consumed"
    RECONCILED = "reconciled"


class ChildResourceState(StrEnum):
    RESERVED = "reserved"
    LEASED = "leased"
    RELEASING = "releasing"
    RELEASED = "released"


class ParentReviewDisposition(StrEnum):
    PENDING = "pending"
    ACCEPTED = "accepted"
    PARTIALLY_ACCEPTED = "partially_accepted"
    REJECTED = "rejected"
    NO_LONGER_NEEDED = "no_longer_needed"
    NOT_REVIEWED_DUE_FUSE = "not_reviewed_due_fuse"


class BudgetGrantKind(StrEnum):
    INITIAL = "initial"
    CONTINUATION = "continuation"
    CHILD_TRANCHE = "child_tranche"


class BudgetDecision(StrEnum):
    APPROVED = "approved"
    REDUCED = "reduced"
    REFUSED = "refused"
    EMERGENCY_FUSED = "emergency_fused"


class ProposalFailureClass(StrEnum):
    NONE = "none"
    TRANSIENT = "transient"
    PROVIDER_UNAVAILABLE = "provider_unavailable"
    TOOL_UNAVAILABLE = "tool_unavailable"
    EVIDENCE_GAP = "evidence_gap"
    POLICY_BLOCKED = "policy_blocked"
    OUTCOME_UNKNOWN = "outcome_unknown"
    ZERO_PROGRESS = "zero_progress"


class CleanupContinuationState(StrEnum):
    PENDING = "pending"
    RUNNING = "running"
    COMPLETED = "completed"


class CleanupReceiptDisposition(StrEnum):
    RELEASED = "released"
    OUTCOME_UNKNOWN = "outcome_unknown"
    RESPONSIBILITY_HANDED_OFF = "responsibility_handed_off"


class CleanupTargetKind(StrEnum):
    TASK_EXECUTION = "task_execution"
    MAIN_AGENT = "main_agent"
    AGENT_SESSION = "agent_session"
    NAME_LEASE = "name_lease"
    TEMPORARY_CONTEXT = "temporary_context"
    TOOL = "tool"


INTERNAL_CLEANUP_TARGET_KINDS = frozenset(
    {
        CleanupTargetKind.TASK_EXECUTION,
        CleanupTargetKind.MAIN_AGENT,
        CleanupTargetKind.AGENT_SESSION,
        CleanupTargetKind.NAME_LEASE,
        CleanupTargetKind.TEMPORARY_CONTEXT,
    }
)


class OwnerRef(WorkbenchV2Contract):
    owner_namespace: str = Field(
        min_length=1,
        max_length=192,
        pattern=AUTHORITY_NAMESPACE_PATTERN,
    )
    owner_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)


class TaskOriginEnvelope(WorkbenchV2Contract):
    envelope_kind: Literal["trusted_task_origin"]
    origin_kind: TaskOriginKind
    owner: OwnerRef
    caller_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    authenticated: RequiredTrue
    authentication_context_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    beichen_consultation_allowed: bool

    @model_validator(mode="after")
    def validate_origin(self) -> Self:
        if self.beichen_consultation_allowed and self.origin_kind is not TaskOriginKind.BEICHEN:
            raise ValueError("only authenticated Beichen origins can allow consultation")
        return self


class InternalBeichenOriginEnvelope(WorkbenchV2Contract):
    envelope_kind: Literal["internal_beichen_origin"]
    origin_kind: Literal[TaskOriginKind.BEICHEN]
    owner: OwnerRef
    caller_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    authenticated: RequiredTrue
    consultation_allowed: RequiredTrue
    authentication_context_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )


class AcceptanceContract(WorkbenchV2Contract):
    summary: str = Field(min_length=1, max_length=8_192)
    criteria: tuple[str, ...] = Field(min_length=1, max_length=256)
    forbidden_outcomes: tuple[str, ...] = Field(default=(), max_length=256)
    output_schema_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )

    @field_validator("summary")
    @classmethod
    def validate_summary(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="summary")

    @field_validator("criteria", "forbidden_outcomes")
    @classmethod
    def validate_text_items(cls, value: tuple[str, ...], info) -> tuple[str, ...]:
        cleaned = tuple(
            _validate_visible_text(item, field_name=info.field_name) for item in value
        )
        if len(set(cleaned)) != len(cleaned):
            raise ValueError(f"{info.field_name} must be unique")
        return cleaned


class TaskFileBinding(WorkbenchV2Contract):
    file_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    sha256: str = Field(pattern=SHA256_PATTERN)
    media_type: str = Field(min_length=3, max_length=160, pattern=MEDIA_TYPE_PATTERN)
    size_bytes: int = Field(ge=0)
    display_name: str = Field(min_length=1, max_length=260)

    @field_validator("display_name")
    @classmethod
    def validate_display_name(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="display_name")


class AssetBinding(WorkbenchV2Contract):
    asset_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    sha256: str = Field(pattern=SHA256_PATTERN)
    media_type: str = Field(min_length=3, max_length=160, pattern=MEDIA_TYPE_PATTERN)
    size_bytes: int = Field(ge=0)


class TaskSubmitRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.submit"]
    caller_idempotency_key: str = Field(
        min_length=1,
        max_length=200,
        pattern=IDEMPOTENCY_KEY_PATTERN,
    )
    external_task_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    goal: str = Field(min_length=1, max_length=65_536)
    acceptance_contract: AcceptanceContract
    context: dict[str, JsonValue] = Field(default_factory=dict)
    task_files: tuple[TaskFileBinding, ...] = Field(
        default=(),
        max_length=MAX_TASK_BINDINGS,
    )
    asset_bindings: tuple[AssetBinding, ...] = Field(
        default=(),
        max_length=MAX_TASK_BINDINGS,
    )
    business_input: dict[str, JsonValue] = Field(default_factory=dict)

    @field_validator("context", "business_input", mode="before")
    @classmethod
    def copy_finite_json_objects(cls, value: Any, info) -> Any:
        return _deep_copy_finite_json(value, field_name=info.field_name)

    @field_validator("goal")
    @classmethod
    def validate_goal(cls, value: str) -> str:
        return validate_delivery_text(value, field_name="goal")



class TaskGetRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.get"]
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)


class TaskListRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.list"]
    lifecycle_states: tuple[TaskLifecycleState, ...] = Field(default=(), max_length=6)
    terminal_dispositions: tuple[TerminalDisposition, ...] = Field(
        default=(),
        max_length=4,
    )
    limit: int = Field(default=50, ge=1, le=200)
    cursor: str | None = Field(default=None, min_length=1, max_length=512)

    @model_validator(mode="after")
    def validate_filters(self) -> Self:
        if len(set(self.lifecycle_states)) != len(self.lifecycle_states):
            raise ValueError("lifecycle state filters must be unique")
        if len(set(self.terminal_dispositions)) != len(self.terminal_dispositions):
            raise ValueError("terminal disposition filters must be unique")
        return self


class TaskCancelRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.cancel"]
    caller_idempotency_key: str = Field(
        min_length=1,
        max_length=200,
        pattern=IDEMPOTENCY_KEY_PATTERN,
    )
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    reason: str = Field(min_length=1, max_length=2_048)

    @field_validator("reason")
    @classmethod
    def validate_reason(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="reason")


class AgentExecutionOwner(WorkbenchV2Contract):
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    identity: AgentIdentity
    parent_main_agent: AgentIdentityRef | None = None
    assignment_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )

    @model_validator(mode="after")
    def validate_owner(self) -> Self:
        if self.identity.agent_kind is AgentKind.MAIN:
            if self.parent_main_agent is not None or self.assignment_id is not None:
                raise ValueError("main execution owners cannot carry child ownership fields")
            return self
        if self.parent_main_agent is None or self.assignment_id is None:
            raise ValueError("child execution owners require parent and assignment identities")
        if (
            self.parent_main_agent.agent_authority_namespace
            != self.identity.agent_authority_namespace
        ):
            raise ValueError("child and parent must share an authority namespace")
        if self.parent_main_agent.agent_id == self.identity.agent_id:
            raise ValueError("child execution owner cannot be its own parent")
        return self


class TaskExecution(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    external_task_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    caller_idempotency_key: str = Field(
        min_length=1,
        max_length=200,
        pattern=IDEMPOTENCY_KEY_PATTERN,
    )
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    owner: OwnerRef
    origin: TaskOriginEnvelope
    agent_authority_namespace: str = Field(
        min_length=1,
        max_length=192,
        pattern=AUTHORITY_NAMESPACE_PATTERN,
    )
    main_agent_identity: AgentIdentity
    admission_task_settings_sha256: str = Field(pattern=SHA256_PATTERN)
    goal: str = Field(min_length=1, max_length=65_536)
    acceptance_contract: AcceptanceContract
    lifecycle_state: TaskLifecycleState
    terminal_disposition: TerminalDisposition | None = None
    phase: TaskPhase
    generation: int = Field(ge=0)
    ledger_sequence: int = Field(ge=0)
    current_plan_revision_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    open_consultation_request_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    final_ledger_record_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    created_at_unix_ms: int = Field(ge=0)
    updated_at_unix_ms: int = Field(ge=0)

    @field_validator("goal")
    @classmethod
    def validate_goal(cls, value: str) -> str:
        return validate_delivery_text(value, field_name="goal")

    @model_validator(mode="after")
    def validate_execution(self) -> Self:
        if self.owner != self.origin.owner:
            raise ValueError("task owner must match the authenticated origin owner")
        if self.agent_authority_namespace != self.owner.owner_namespace:
            raise ValueError("task Agent authority must match its authenticated owner scope")
        if self.main_agent_identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("TaskExecution must own exactly one main Agent identity")
        if (
            self.main_agent_identity.agent_authority_namespace
            != self.agent_authority_namespace
        ):
            raise ValueError("main Agent identity must use the task authority namespace")
        if self.updated_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("task update time cannot precede creation")
        if (
            self.lifecycle_state
            in {TaskLifecycleState.ACTIVE, TaskLifecycleState.WAITING_FOR_BEICHEN}
            and self.generation < 1
        ):
            raise ValueError("active and waiting tasks require a generation fence")

        is_terminal = self.lifecycle_state is TaskLifecycleState.TERMINAL
        if is_terminal:
            if self.terminal_disposition is None or self.final_ledger_record_id is None:
                raise ValueError("terminal TaskExecution requires disposition and FinalLedger ref")
        elif self.terminal_disposition is not None or self.final_ledger_record_id is not None:
            raise ValueError("non-terminal TaskExecution cannot contain terminal facts")

        is_waiting = self.lifecycle_state is TaskLifecycleState.WAITING_FOR_BEICHEN
        if is_waiting:
            if (
                self.origin.origin_kind is not TaskOriginKind.BEICHEN
                or not self.origin.beichen_consultation_allowed
                or self.open_consultation_request_id is None
            ):
                raise ValueError("waiting_for_beichen requires an open trusted consultation")
        elif self.open_consultation_request_id is not None:
            raise ValueError("open consultation exists only while waiting_for_beichen")
        return self


class MainAgent(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    identity: AgentIdentity
    name_lease: NameLease
    title_snapshot: TitleSourcePolicySnapshot
    state: AgentLogicalState
    current_session_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    current_generation: int = Field(ge=0)
    created_at_unix_ms: int = Field(ge=0)
    updated_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_main_agent(self) -> Self:
        if self.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("MainAgent requires a main Agent identity")
        if self.name_lease.lease_kind is not NameLeaseKind.MAIN:
            raise ValueError("MainAgent requires a main name lease")
        if not _same_identity(self.identity, self.name_lease.agent):
            raise ValueError("MainAgent identity must match its name lease")
        if self.name_lease.state is not NameLeaseState.RESERVED:
            raise ValueError("a live MainAgent must retain its reserved name lease")
        if self.name_lease.task_execution_id != self.task_execution_id:
            raise ValueError("MainAgent name lease must belong to its TaskExecution")
        if self.name_lease.name_snapshot.category is not AgentNameCategory.CONSTELLATION:
            raise ValueError("MainAgent names must come from the constellation catalog")
        if self.title_snapshot.task_port_ref != self.task_port_ref:
            raise ValueError("title policy snapshot must belong to the registered Task port")
        if self.current_session_id is not None and self.current_generation < 1:
            raise ValueError("any current MainAgent session requires a generation fence")
        if self.state is AgentLogicalState.RUNNING:
            if self.current_session_id is None or self.current_generation < 1:
                raise ValueError("running MainAgent requires a fenced AgentSession")
        elif self.state in {
            AgentLogicalState.RESERVED,
            AgentLogicalState.READY,
            AgentLogicalState.WAITING,
            AgentLogicalState.TERMINAL,
        } and self.current_session_id is not None:
            raise ValueError("non-running MainAgent state cannot retain a live session")
        if self.updated_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("MainAgent update time cannot precede creation")
        return self

    def display_title(self, language: DisplayLanguage = DisplayLanguage.ZH_CN) -> str:
        return self.title_snapshot.render(self.name_lease.name_snapshot, language)


class AgentSession(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    session_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    owner: AgentExecutionOwner
    generation: int = Field(ge=1)
    lease_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    lease_generation: int | None = Field(default=None, ge=1)
    lease_owner_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    lease_deadline_unix_ms: int | None = Field(default=None, ge=0)
    state: AgentSessionState
    last_committed_sequence: int = Field(ge=0)
    created_at_unix_ms: int = Field(ge=0)
    ended_at_unix_ms: int | None = Field(default=None, ge=0)

    @model_validator(mode="after")
    def validate_session(self) -> Self:
        lease_fields = (
            self.lease_id,
            self.lease_generation,
            self.lease_owner_ref,
            self.lease_deadline_unix_ms,
        )
        has_any_lease_fact = any(value is not None for value in lease_fields)
        has_all_lease_facts = all(value is not None for value in lease_fields)
        if has_any_lease_fact and not has_all_lease_facts:
            raise ValueError("AgentSession lease facts must be all present or all absent")

        if self.state is AgentSessionState.CREATED:
            if any(value is not None for value in lease_fields) or self.ended_at_unix_ms is not None:
                raise ValueError("created AgentSession cannot already own a lease or be ended")
        elif self.state in {
            AgentSessionState.LEASED,
            AgentSessionState.RUNNING,
            AgentSessionState.RELEASING,
        }:
            if any(value is None for value in lease_fields):
                raise ValueError("live AgentSession requires complete lease facts")
            if self.lease_generation != self.generation:
                raise ValueError("AgentSession lease generation must fence the session generation")
            if self.ended_at_unix_ms is not None:
                raise ValueError("live AgentSession cannot have an end time")
        else:
            if not has_all_lease_facts:
                raise ValueError("released or lost AgentSession must preserve its complete lease fence")
            if self.lease_generation != self.generation:
                raise ValueError("terminal AgentSession lease generation must match the session")
            if self.ended_at_unix_ms is None:
                raise ValueError("released or lost AgentSession requires an end time")
        if self.lease_deadline_unix_ms is not None and self.lease_deadline_unix_ms <= self.created_at_unix_ms:
            raise ValueError("AgentSession lease deadline must follow session creation")
        if (
            self.state is AgentSessionState.LOST
            and self.ended_at_unix_ms is not None
            and self.lease_deadline_unix_ms is not None
            and self.ended_at_unix_ms < self.lease_deadline_unix_ms
        ):
            raise ValueError("lost AgentSession cannot predate its lease expiry")
        if self.ended_at_unix_ms is not None and self.ended_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("AgentSession cannot end before creation")
        return self


class PlanItem(WorkbenchV2Contract):
    item_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    objective: str = Field(min_length=1, max_length=16_384)
    acceptance_criteria: tuple[str, ...] = Field(min_length=1, max_length=128)
    depends_on: tuple[str, ...] = Field(default=(), max_length=MAX_PLAN_ITEMS)
    state: PlanItemState
    delegation_candidate: bool
    tool_disclosure_intent: StepToolDisclosureIntent = (
        StepToolDisclosureIntent.GENERIC
    )

    @field_validator("objective")
    @classmethod
    def validate_objective(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="objective")

    @field_validator("acceptance_criteria")
    @classmethod
    def validate_acceptance(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        checked = tuple(
            _validate_visible_text(item, field_name="acceptance_criteria") for item in value
        )
        if len(set(checked)) != len(checked):
            raise ValueError("plan acceptance criteria must be unique")
        return checked

    @model_validator(mode="after")
    def validate_dependencies(self) -> Self:
        if len(set(self.depends_on)) != len(self.depends_on):
            raise ValueError("plan dependencies must be unique")
        if self.item_id in self.depends_on:
            raise ValueError("plan item cannot depend on itself")
        return self


class PlanAcceptanceCoverage(WorkbenchV2Contract):
    acceptance_criterion_sha256: str = Field(pattern=SHA256_PATTERN)
    plan_item_ids: tuple[str, ...] = Field(min_length=1, max_length=MAX_PLAN_ITEMS)
    evidence_requirement_ids: tuple[str, ...] = Field(max_length=MAX_PLAN_ITEMS)

    @model_validator(mode="after")
    def validate_coverage(self) -> Self:
        if len(set(self.plan_item_ids)) != len(self.plan_item_ids):
            raise ValueError("acceptance coverage plan item IDs must be unique")
        if len(set(self.evidence_requirement_ids)) != len(self.evidence_requirement_ids):
            raise ValueError("acceptance coverage evidence requirements must be unique")
        return self


class PlanUnknown(WorkbenchV2Contract):
    unknown_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    description: str = Field(min_length=1, max_length=8_192)
    related_plan_item_ids: tuple[str, ...] = Field(max_length=MAX_PLAN_ITEMS)
    blocking: bool

    @field_validator("description")
    @classmethod
    def validate_description(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="description")

    @model_validator(mode="after")
    def validate_related_items(self) -> Self:
        if len(set(self.related_plan_item_ids)) != len(self.related_plan_item_ids):
            raise ValueError("unknown related plan item IDs must be unique")
        return self


class PlanEvidenceRequirement(WorkbenchV2Contract):
    requirement_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    description: str = Field(min_length=1, max_length=8_192)
    required_for_plan_item_ids: tuple[str, ...] = Field(
        min_length=1,
        max_length=MAX_PLAN_ITEMS,
    )
    minimum_independent_sources: int = Field(ge=1, le=64)

    @field_validator("description")
    @classmethod
    def validate_description(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="description")

    @model_validator(mode="after")
    def validate_required_items(self) -> Self:
        if len(set(self.required_for_plan_item_ids)) != len(self.required_for_plan_item_ids):
            raise ValueError("evidence requirement plan item IDs must be unique")
        return self


class ParallelPlanGroup(WorkbenchV2Contract):
    group_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    plan_item_ids: tuple[str, ...] = Field(min_length=2, max_length=MAX_PLAN_ITEMS)

    @model_validator(mode="after")
    def validate_group(self) -> Self:
        if len(set(self.plan_item_ids)) != len(self.plan_item_ids):
            raise ValueError("parallel group plan item IDs must be unique")
        return self


class PlanRevision(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    plan_revision_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    proposed_by: AgentExecutionOwner
    generation_fence: int = Field(ge=1)
    committed_by_controller: RequiredTrue
    revision: int = Field(ge=1)
    previous_plan_revision_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    reason: str = Field(min_length=1, max_length=8_192)
    goal_sha256: str = Field(pattern=SHA256_PATTERN)
    acceptance_contract_sha256: str = Field(pattern=SHA256_PATTERN)
    items: tuple[PlanItem, ...] = Field(min_length=1, max_length=MAX_PLAN_ITEMS)
    goal_coverage_item_ids: tuple[str, ...] = Field(
        min_length=1,
        max_length=MAX_PLAN_ITEMS,
    )
    acceptance_coverage: tuple[PlanAcceptanceCoverage, ...] = Field(
        min_length=1,
        max_length=256,
    )
    unknowns: tuple[PlanUnknown, ...] = Field(max_length=MAX_PLAN_ITEMS)
    evidence_requirements: tuple[PlanEvidenceRequirement, ...] = Field(
        max_length=MAX_PLAN_ITEMS,
    )
    parallel_groups: tuple[ParallelPlanGroup, ...] = Field(
        max_length=MAX_PLAN_ITEMS,
    )
    child_candidate_item_ids: tuple[str, ...] = Field(
        max_length=MAX_PLAN_ITEMS,
    )
    stop_conditions: tuple[str, ...] = Field(min_length=1, max_length=128)
    committed_sequence: int = Field(ge=0)
    committed_at_unix_ms: int = Field(ge=0)

    @field_validator("reason")
    @classmethod
    def validate_reason(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="reason")

    @field_validator("stop_conditions")
    @classmethod
    def validate_stop_conditions(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        checked = tuple(
            _validate_visible_text(item, field_name="stop_conditions") for item in value
        )
        if len(set(checked)) != len(checked):
            raise ValueError("plan stop conditions must be unique")
        return checked

    @model_validator(mode="after")
    def validate_revision(self) -> Self:
        if self.proposed_by.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("only MainAgent can own a PlanRevision")
        if self.proposed_by.task_execution_id != self.task_execution_id:
            raise ValueError("PlanRevision proposer must own the same TaskExecution")
        if (self.revision == 1) != (self.previous_plan_revision_id is None):
            raise ValueError("only the first PlanRevision omits its predecessor")
        item_ids = {item.item_id for item in self.items}
        if len(item_ids) != len(self.items):
            raise ValueError("plan item IDs must be unique")
        for item in self.items:
            missing = set(item.depends_on) - item_ids
            if missing:
                raise ValueError("plan dependency does not exist in this revision")

        if not set(self.goal_coverage_item_ids) <= item_ids:
            raise ValueError("goal coverage references a missing plan item")
        if len(set(self.goal_coverage_item_ids)) != len(self.goal_coverage_item_ids):
            raise ValueError("goal coverage plan item IDs must be unique")

        requirement_ids = {item.requirement_id for item in self.evidence_requirements}
        if len(requirement_ids) != len(self.evidence_requirements):
            raise ValueError("plan evidence requirement IDs must be unique")
        for requirement in self.evidence_requirements:
            if not set(requirement.required_for_plan_item_ids) <= item_ids:
                raise ValueError("evidence requirement references a missing plan item")

        criterion_digests = {
            coverage.acceptance_criterion_sha256 for coverage in self.acceptance_coverage
        }
        if len(criterion_digests) != len(self.acceptance_coverage):
            raise ValueError("acceptance criteria coverage must be unique")
        for coverage in self.acceptance_coverage:
            if not set(coverage.plan_item_ids) <= item_ids:
                raise ValueError("acceptance coverage references a missing plan item")
            if not set(coverage.evidence_requirement_ids) <= requirement_ids:
                raise ValueError("acceptance coverage references a missing evidence requirement")

        unknown_ids = {item.unknown_id for item in self.unknowns}
        if len(unknown_ids) != len(self.unknowns):
            raise ValueError("plan unknown IDs must be unique")
        for unknown in self.unknowns:
            if not set(unknown.related_plan_item_ids) <= item_ids:
                raise ValueError("plan unknown references a missing plan item")

        declared_child_candidates = {
            item.item_id for item in self.items if item.delegation_candidate
        }
        if set(self.child_candidate_item_ids) != declared_child_candidates:
            raise ValueError("child candidate index must match PlanItem delegation facts")
        if len(set(self.child_candidate_item_ids)) != len(self.child_candidate_item_ids):
            raise ValueError("child candidate plan item IDs must be unique")

        graph = {item.item_id: item.depends_on for item in self.items}
        visiting: set[str] = set()
        visited: set[str] = set()

        def visit(item_id: str) -> None:
            if item_id in visiting:
                raise ValueError("PlanRevision dependency graph must be acyclic")
            if item_id in visited:
                return
            visiting.add(item_id)
            for dependency in graph[item_id]:
                visit(dependency)
            visiting.remove(item_id)
            visited.add(item_id)

        for item_id in graph:
            visit(item_id)

        group_ids = {group.group_id for group in self.parallel_groups}
        if len(group_ids) != len(self.parallel_groups):
            raise ValueError("parallel plan group IDs must be unique")
        grouped_items: set[str] = set()
        for group in self.parallel_groups:
            members = set(group.plan_item_ids)
            if not members <= item_ids:
                raise ValueError("parallel group references a missing plan item")
            if grouped_items & members:
                raise ValueError("a plan item cannot belong to multiple parallel groups")
            grouped_items.update(members)
            for item_id in members:
                reachable: set[str] = set()
                stack = list(graph[item_id])
                while stack:
                    dependency = stack.pop()
                    if dependency in reachable:
                        continue
                    reachable.add(dependency)
                    stack.extend(graph[dependency])
                if reachable & members:
                    raise ValueError("parallel plan items cannot depend on each other")
        return self

    def validate_for_commit(self, *, task_execution: TaskExecution) -> Self:
        if self.task_execution_id != task_execution.execution_id:
            raise ValueError("PlanRevision does not belong to the TaskExecution")
        if task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE:
            raise ValueError("PlanRevision can commit only while its task is active")
        if self.generation_fence != task_execution.generation:
            raise ValueError("PlanRevision generation fence is stale")
        if self.previous_plan_revision_id != task_execution.current_plan_revision_id:
            raise ValueError("PlanRevision predecessor CAS does not match the task head")
        if not _same_identity(self.proposed_by.identity, task_execution.main_agent_identity):
            raise ValueError("PlanRevision proposer is not the TaskExecution MainAgent")
        if self.goal_sha256 != canonical_sha256(task_execution.goal):
            raise ValueError("PlanRevision goal digest does not match the frozen task goal")
        if self.acceptance_contract_sha256 != canonical_sha256(
            task_execution.acceptance_contract
        ):
            raise ValueError(
                "PlanRevision acceptance digest does not match the frozen contract"
            )
        expected_criteria = {
            canonical_sha256(criterion)
            for criterion in task_execution.acceptance_contract.criteria
        }
        covered_criteria = {
            coverage.acceptance_criterion_sha256
            for coverage in self.acceptance_coverage
        }
        if covered_criteria != expected_criteria:
            raise ValueError("PlanRevision must cover every frozen acceptance criterion")
        return self


class BudgetVector(WorkbenchV2Contract):
    """Framework-owned budget request, grant, and projection dimensions."""

    wall_time_ms: int = Field(default=0, ge=0)
    active_time_ms: int = Field(default=0, ge=0)
    tool_cost_units: int = Field(default=0, ge=0)
    search_queries: int = Field(default=0, ge=0)
    page_reads: int = Field(default=0, ge=0)
    site_rate_units: int = Field(default=0, ge=0)
    model_retries: int = Field(default=0, ge=0)
    tool_retries: int = Field(default=0, ge=0)
    protocol_corrections: int = Field(default=0, ge=0)
    main_lease_ms: int = Field(default=0, ge=0)
    child_lease_ms: int = Field(default=0, ge=0)
    artifact_bytes: int = Field(default=0, ge=0)
    model_projection_bytes: int = Field(default=0, ge=0)
    ui_projection_bytes: int = Field(default=0, ge=0)
    step_working_set_bytes: int = Field(default=0, ge=0)
    database_write_bytes: int = Field(default=0, ge=0)

    def is_zero(self) -> bool:
        return all(
            getattr(self, field) == 0 for field in FRAMEWORK_BUDGET_DIMENSIONS
        )


class _LegacyCompatibleChildBudgetVector(BudgetVector):
    """Read-side shape for V3 Child records; provider fields never serialize."""

    input_tokens: SkipJsonSchema[int | None] = Field(default=None, ge=0, exclude=True)
    output_tokens: SkipJsonSchema[int | None] = Field(default=None, ge=0, exclude=True)
    context_resident_tokens: SkipJsonSchema[int | None] = Field(
        default=None,
        ge=0,
        exclude=True,
    )
    total_tokens: SkipJsonSchema[int | None] = Field(default=None, ge=0, exclude=True)
    model_cost_microunits: SkipJsonSchema[int | None] = Field(
        default=None,
        ge=0,
        exclude=True,
    )


def _coerce_child_terminal_budget(value: Any) -> Any:
    if type(value) is BudgetVector:
        return _LegacyCompatibleChildBudgetVector(
            **value.model_dump(mode="python")
        )
    return value


def _framework_child_budget(
    value: _LegacyCompatibleChildBudgetVector,
) -> BudgetVector:
    return BudgetVector(
        **{
            dimension: getattr(value, dimension)
            for dimension in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )


def _validate_legacy_child_provider_budgets(
    *,
    measured_usage: MeasuredBudgetVector | None,
    measurement_method_ref: ChildTerminalMeasurementMethodRef | None,
    budget_consumed: _LegacyCompatibleChildBudgetVector,
    budget_refunded: _LegacyCompatibleChildBudgetVector,
) -> None:
    explicit = {
        budget_field: {
            dimension: getattr(budget, dimension)
            for dimension in PROVIDER_OBSERVATION_DIMENSIONS
            if dimension in budget.model_fields_set
        }
        for budget_field, budget in (
            ("budget_consumed", budget_consumed),
            ("budget_refunded", budget_refunded),
        )
    }
    if measurement_method_ref != CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3:
        if any(explicit.values()):
            raise ValueError(
                "provider budget dimensions are accepted only for legacy V3 Child records"
            )
        return

    for values in explicit.values():
        if values and set(values) != set(PROVIDER_OBSERVATION_DIMENSIONS):
            raise ValueError(
                "legacy Child provider budget dimensions must be complete"
            )
    consumed = explicit["budget_consumed"]
    if consumed and measured_usage is not None:
        expected: dict[str, int] = {}
        for dimension in PROVIDER_OBSERVATION_DIMENSIONS:
            measurement = getattr(measured_usage, dimension)
            expected[dimension] = (
                int(measurement.value)
                if measurement.state is MeasurementState.KNOWN
                and measurement.value is not None
                else 0
            )
        if consumed != expected:
            raise ValueError(
                "legacy Child provider budget dimensions do not match V3 accounting"
            )


class FrameworkBudgetVector(WorkbenchV2Contract):
    """The provider-neutral budget shape used by every fresh projection."""

    wall_time_ms: int = Field(default=0, ge=0)
    active_time_ms: int = Field(default=0, ge=0)
    tool_cost_units: int = Field(default=0, ge=0)
    search_queries: int = Field(default=0, ge=0)
    page_reads: int = Field(default=0, ge=0)
    site_rate_units: int = Field(default=0, ge=0)
    model_retries: int = Field(default=0, ge=0)
    tool_retries: int = Field(default=0, ge=0)
    protocol_corrections: int = Field(default=0, ge=0)
    main_lease_ms: int = Field(default=0, ge=0)
    child_lease_ms: int = Field(default=0, ge=0)
    artifact_bytes: int = Field(default=0, ge=0)
    model_projection_bytes: int = Field(default=0, ge=0)
    ui_projection_bytes: int = Field(default=0, ge=0)
    step_working_set_bytes: int = Field(default=0, ge=0)
    database_write_bytes: int = Field(default=0, ge=0)

    @classmethod
    def from_budget(cls, vector: object) -> Self:
        return cls(
            **{
                field: int(getattr(vector, field))
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            }
        )

    def is_zero(self) -> bool:
        return all(
            getattr(self, field) == 0 for field in FRAMEWORK_BUDGET_DIMENSIONS
        )


class FrameworkRemainingBudgetVector(WorkbenchV2Contract):
    """Known/unknown framework capacity without provider observations."""

    wall_time_ms: BudgetMeasurement
    active_time_ms: BudgetMeasurement
    tool_cost_units: BudgetMeasurement
    search_queries: BudgetMeasurement
    page_reads: BudgetMeasurement
    site_rate_units: BudgetMeasurement
    model_retries: BudgetMeasurement
    tool_retries: BudgetMeasurement
    protocol_corrections: BudgetMeasurement
    main_lease_ms: BudgetMeasurement
    child_lease_ms: BudgetMeasurement
    artifact_bytes: BudgetMeasurement
    model_projection_bytes: BudgetMeasurement
    ui_projection_bytes: BudgetMeasurement
    step_working_set_bytes: BudgetMeasurement
    database_write_bytes: BudgetMeasurement

    @classmethod
    def from_budget(cls, vector: object) -> Self:
        return cls(
            **{
                field: getattr(vector, field)
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            }
        )

    def unknown_dimensions(self) -> tuple[str, ...]:
        return tuple(
            field
            for field in FRAMEWORK_BUDGET_DIMENSIONS
            if getattr(self, field).state is MeasurementState.UNKNOWN
        )


class FrameworkBudgetProjection(WorkbenchV2Contract):
    """One projection of the canonical B06 state for fresh external surfaces."""

    schema_version: Literal["framework-budget.v1"] = "framework-budget.v1"
    source: Literal["b06", "final-ledger"]
    mode: Literal["active", "closure_only", "fused"] | None = None
    hard_envelope_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    hard_limits: FrameworkBudgetVector | None = None
    soft_remaining: FrameworkBudgetVector | None = None
    total_granted: FrameworkBudgetVector | None = None
    total_consumed: FrameworkBudgetVector
    total_refunded: FrameworkBudgetVector | None = None
    remaining: FrameworkRemainingBudgetVector
    grant_count: int = Field(ge=0)
    reservation_count: int = Field(ge=0)
    dispatch_count: int = Field(ge=0)
    settlement_count: int = Field(ge=0)
    unknown_liability_refs: tuple[str, ...] = Field(default=(), max_length=100_000)
    emergency_fused: bool
    canonical_budget_state_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_projection(self) -> Self:
        if len(set(self.unknown_liability_refs)) != len(
            self.unknown_liability_refs
        ):
            raise ValueError("framework budget liability refs must be unique")
        if self.remaining.unknown_dimensions() and not self.unknown_liability_refs:
            raise ValueError(
                "unknown framework budget dimensions require liability evidence"
            )
        if self.source == "b06":
            if (
                self.mode is None
                or self.hard_limits is None
                or self.soft_remaining is None
                or self.total_granted is not None
                or self.total_refunded is not None
            ):
                raise ValueError("live framework budget projection is incomplete")
        elif (
            self.mode is not None
            or self.hard_envelope_sha256 is None
            or self.hard_limits is not None
            or self.soft_remaining is not None
            or self.total_granted is None
            or self.total_refunded is None
        ):
            raise ValueError("final framework budget projection is incomplete")
        return self


class ArtifactRef(WorkbenchV2Contract):
    artifact_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    sha256: str = Field(pattern=SHA256_PATTERN)
    media_type: str = Field(min_length=3, max_length=160, pattern=MEDIA_TYPE_PATTERN)
    size_bytes: int = Field(ge=0)


class ProvenanceRef(WorkbenchV2Contract):
    provenance_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    source_kind: ProvenanceSourceKind
    source_ref: str = Field(min_length=1, max_length=512)
    content_sha256: str = Field(pattern=SHA256_PATTERN)
    acquired_at_unix_ms: int = Field(ge=0)

    @field_validator("source_ref")
    @classmethod
    def validate_source_ref(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="source_ref")


class ErrorEnvelope(WorkbenchV2Contract):
    code: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    message: str = Field(min_length=1, max_length=8_192)
    retryable: bool
    details: dict[str, JsonValue] = Field(default_factory=dict)
    cause_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )

    @field_validator("message")
    @classmethod
    def validate_message(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="message")

    @field_validator("details", mode="before")
    @classmethod
    def copy_finite_details(cls, value: Any) -> Any:
        return _deep_copy_finite_json(value, field_name="details")


class FinalLedgerErrorSummary(WorkbenchV2Contract):
    error_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    code: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    sanitized_summary: str = Field(min_length=1, max_length=2_048)
    retryable: bool
    cause_ref: str | None = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    diagnostic_artifact: ArtifactRef | None
    redacted_for_final_ledger: RequiredTrue

    @field_validator("sanitized_summary")
    @classmethod
    def validate_summary(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="sanitized_summary")


class ChildAllocationProposal(WorkbenchV2Contract):
    candidate_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    objective: str = Field(min_length=1, max_length=16_384)
    completion_contract: AcceptanceContract
    proposed_model_option_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    selection_reason: str = Field(min_length=1, max_length=4_096)
    capability_subset: tuple[str, ...] = Field(default=(), max_length=512)
    requested_tranche: BudgetVector

    @field_validator("objective", "selection_reason")
    @classmethod
    def validate_text(cls, value: str, info) -> str:
        return _validate_visible_text(value, field_name=info.field_name)

    @model_validator(mode="after")
    def validate_tranche(self) -> Self:
        if self.requested_tranche.is_zero():
            raise ValueError("child allocation proposal requires a non-zero tranche")
        if len(set(self.capability_subset)) != len(self.capability_subset):
            raise ValueError("child allocation capability subset must be unique")
        if any(
            re.fullmatch(REFERENCE_PATTERN, capability_ref) is None
            for capability_ref in self.capability_subset
        ):
            raise ValueError("child allocation capability reference is invalid")
        return self


class ContinuationProposal(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    proposal_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    proposed_by: AgentExecutionOwner
    generation: int = Field(ge=1)
    plan_revision_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    completed_plan_item_ids: tuple[str, ...] = Field(default=(), max_length=MAX_PLAN_ITEMS)
    new_evidence: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    unresolved_questions: tuple[str, ...] = Field(default=(), max_length=256)
    failure_class: ProposalFailureClass = ProposalFailureClass.NONE
    next_actions: tuple[str, ...] = Field(default=(), max_length=256)
    requested_tranche: BudgetVector
    child_allocations: tuple[ChildAllocationProposal, ...] = Field(default=(), max_length=64)
    stop_conditions: tuple[str, ...] = Field(default=(), max_length=128)
    submitted_at_unix_ms: int = Field(ge=0)

    @field_validator("unresolved_questions", "next_actions", "stop_conditions")
    @classmethod
    def validate_text_lists(cls, value: tuple[str, ...], info) -> tuple[str, ...]:
        return tuple(_validate_visible_text(item, field_name=info.field_name) for item in value)

    @model_validator(mode="after")
    def validate_proposal(self) -> Self:
        if self.proposed_by.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("only MainAgent can submit a ContinuationProposal to the governor")
        if self.proposed_by.task_execution_id != self.task_execution_id:
            raise ValueError("ContinuationProposal proposer must own the same TaskExecution")
        if len(set(self.completed_plan_item_ids)) != len(self.completed_plan_item_ids):
            raise ValueError("completed plan item IDs must be unique")
        return self


class BudgetGrant(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    grant_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    grantee: AgentExecutionOwner
    grant_kind: BudgetGrantKind
    decision: BudgetDecision
    source_proposal_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    hard_envelope_sha256: str = Field(pattern=SHA256_PATTERN)
    granted_tranche: BudgetVector
    root_remaining_after: BudgetVector
    decision_reason: str = Field(min_length=1, max_length=8_192)
    settings_revision: int = Field(ge=1)
    committed_sequence: int = Field(ge=0)
    committed_at_unix_ms: int = Field(ge=0)
    committed_by_controller: RequiredTrue

    @field_validator("decision_reason")
    @classmethod
    def validate_reason(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="decision_reason")

    @model_validator(mode="after")
    def validate_grant(self) -> Self:
        if self.task_execution_id != self.grantee.task_execution_id:
            raise ValueError("BudgetGrant grantee must belong to the same TaskExecution")
        if self.grant_kind is BudgetGrantKind.CHILD_TRANCHE:
            if self.grantee.identity.agent_kind is not AgentKind.CHILD:
                raise ValueError("child tranche must be granted to a ChildAgent")
        elif self.grantee.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("initial and continuation grants belong to MainAgent")
        if self.grant_kind is BudgetGrantKind.CONTINUATION and self.source_proposal_id is None:
            raise ValueError("continuation grants require their proposal identity")
        if self.decision in {BudgetDecision.APPROVED, BudgetDecision.REDUCED}:
            if self.granted_tranche.is_zero():
                raise ValueError("approved budget decisions require a non-zero soft tranche")
        elif not self.granted_tranche.is_zero():
            raise ValueError("refused or fused budget decisions cannot grant budget")
        return self


class Step(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    step_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    owner: AgentExecutionOwner
    session_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    generation: int = Field(ge=1)
    sequence: int = Field(ge=0)
    state: StepState
    phase: TaskPhase
    plan_revision_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    model_option_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    settings_revision: int = Field(ge=1)
    private_route_fingerprint: str = Field(pattern=SHA256_PATTERN)
    reasoning_option_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    context_revision: int = Field(ge=0)
    compaction_revision: int = Field(ge=0)
    tool_catalog_sha256: str = Field(pattern=SHA256_PATTERN)
    capability_envelope_sha256: str = Field(pattern=SHA256_PATTERN)
    budget_grant_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    unresolved_item_refs: tuple[str, ...] = Field(default=(), max_length=512)
    outcome: StepOutcome | None = None
    created_at_unix_ms: int = Field(ge=0)
    closed_at_unix_ms: int | None = Field(default=None, ge=0)

    @model_validator(mode="after")
    def validate_step(self) -> Self:
        if self.generation < 1:
            raise ValueError("Step requires a fenced AgentSession generation")
        if self.state is StepState.CLOSED:
            if self.outcome is None or self.closed_at_unix_ms is None:
                raise ValueError("closed Step requires an outcome and close time")
        elif self.outcome is not None or self.closed_at_unix_ms is not None:
            raise ValueError("open Step cannot contain terminal facts")
        if self.closed_at_unix_ms is not None and self.closed_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("Step cannot close before creation")
        return self


def _validate_tool_terminal_facts(
    *,
    state: ToolAttemptState,
    disposition: ToolExecutionDisposition,
    requested: bool,
    executed: bool | None,
    effect: bool | None,
    effect_ref: str | None,
    outcome_known: bool,
    receipt_ref: str | None,
    retryable: bool,
    retry_after_unix_ms: int | None,
) -> None:
    if state not in TERMINAL_TOOL_ATTEMPT_STATES:
        raise ValueError("tool terminal facts require a terminal attempt state")
    if not requested:
        raise ValueError("a terminal tool result must preserve the requested fact")

    if state is ToolAttemptState.OUTCOME_UNKNOWN:
        if outcome_known or executed is not None or effect is not None:
            raise ValueError("outcome_unknown cannot invent execution or effect facts")
        if disposition is not ToolExecutionDisposition.OUTCOME_UNKNOWN:
            raise ValueError("outcome_unknown requires an unknown disposition")
        if effect_ref is not None:
            raise ValueError("unknown effects cannot claim a canonical effect record")
        if receipt_ref is None:
            raise ValueError("outcome_unknown requires an owning responsibility receipt")
    else:
        if not outcome_known or executed is None or effect is None:
            raise ValueError("known tool outcomes require explicit execution and effect facts")
        if not executed:
            if effect or disposition is not ToolExecutionDisposition.NOT_EXECUTED:
                raise ValueError("not-executed outcomes cannot claim an effect")
            if effect_ref is not None or receipt_ref is not None:
                raise ValueError("not-executed outcomes cannot claim effect ownership")
        elif effect:
            if disposition is not ToolExecutionDisposition.EXECUTED_WITH_EFFECT:
                raise ValueError("executed effects require an effect disposition")
            if effect_ref is None or receipt_ref is None:
                raise ValueError("executed effects require effect and receipt references")
        else:
            if disposition is not ToolExecutionDisposition.EXECUTED_NO_EFFECT:
                raise ValueError("known no-effect execution requires its exact disposition")
            if effect_ref is not None:
                raise ValueError("no-effect execution cannot claim an effect record")

        if state is ToolAttemptState.REJECTED and executed:
            raise ValueError("rejected tools cannot have executed")
        if state is ToolAttemptState.SUCCEEDED and not executed:
            raise ValueError("succeeded tools must have executed")
        if disposition is ToolExecutionDisposition.OUTCOME_UNKNOWN:
            raise ValueError("known outcomes cannot use the unknown disposition")

    if state is ToolAttemptState.SUCCEEDED and retryable:
        raise ValueError("successful tool outcomes are not retryable")
    if retryable != (retry_after_unix_ms is not None):
        raise ValueError("retryable tool outcomes require exactly one retry-after fact")


def _validate_measured_usage_compatibility(
    *,
    measured_cost: BudgetVector,
    measured_usage: MeasuredBudgetVector | None,
) -> None:
    """Keep the legacy vector as a non-authoritative known lower bound."""

    if measured_usage is None:
        return
    # These two dimensions were absent from the original compatibility
    # vector. Their exact authority remains ``measured_usage``; comparing a
    # defaulted zero here would reject pre-expansion durable facts.
    expanded_fields = {"main_lease_ms", "ui_projection_bytes"}
    for field in FRAMEWORK_BUDGET_DIMENSIONS:
        measurement = getattr(measured_usage, field)
        expected = (
            measurement.value
            if measurement.state is MeasurementState.KNOWN
            else 0
        )
        if field in expanded_fields and getattr(measured_cost, field) == 0:
            # A zero can be a pre-expansion payload default; the exact value
            # remains available in measured_usage and FinalLedger's B06 view.
            continue
        if getattr(measured_cost, field) != expected:
            raise ValueError(
                "legacy measured_cost conflicts with lossless measured_usage"
            )


class ToolResultEnvelope(WorkbenchV2Contract):
    tool_attempt_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    attempt_state: ToolAttemptState
    disposition: ToolExecutionDisposition
    requested: RequiredTrue
    executed: bool | None
    effect: bool | None
    effect_ref: str | None = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    outcome_known: bool
    idempotency_key: str = Field(
        min_length=1,
        max_length=200,
        pattern=IDEMPOTENCY_KEY_PATTERN,
    )
    retryable: bool
    retry_after_unix_ms: int | None = Field(ge=0)
    measured_cost: BudgetVector
    measured_usage: MeasuredBudgetVector | None = None
    receipt_ref: str | None = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    artifacts: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    provenance: tuple[ProvenanceRef, ...] = Field(default=(), max_length=512)
    ledger_projection: dict[str, JsonValue] = Field(default_factory=dict)
    model_projection: dict[str, JsonValue] = Field(default_factory=dict)
    error: ErrorEnvelope | None

    @field_validator("ledger_projection", "model_projection", mode="before")
    @classmethod
    def copy_finite_projections(cls, value: Any, info) -> Any:
        return _deep_copy_finite_json(value, field_name=info.field_name)

    @model_validator(mode="after")
    def validate_result(self) -> Self:
        _validate_tool_terminal_facts(
            state=self.attempt_state,
            disposition=self.disposition,
            requested=self.requested,
            executed=self.executed,
            effect=self.effect,
            effect_ref=self.effect_ref,
            outcome_known=self.outcome_known,
            receipt_ref=self.receipt_ref,
            retryable=self.retryable,
            retry_after_unix_ms=self.retry_after_unix_ms,
        )
        error_required = self.attempt_state in {
            ToolAttemptState.REJECTED,
            ToolAttemptState.FAILED,
            ToolAttemptState.OUTCOME_UNKNOWN,
        }
        if (error_required and self.error is None) or (
            self.error is not None
            and self.attempt_state not in {
                ToolAttemptState.REJECTED, ToolAttemptState.FAILED,
                ToolAttemptState.OUTCOME_UNKNOWN, ToolAttemptState.CANCELLED,
            }
        ):
            raise ValueError("tool error envelope does not match its terminal state")
        _validate_measured_usage_compatibility(
            measured_cost=self.measured_cost,
            measured_usage=self.measured_usage,
        )
        return self


class ToolAttempt(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    tool_attempt_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    step_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    owner: AgentExecutionOwner
    generation: int = Field(ge=1)
    sequence: int = Field(ge=0)
    call_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    idempotency_key: str = Field(
        min_length=1,
        max_length=200,
        pattern=IDEMPOTENCY_KEY_PATTERN,
    )
    tool_descriptor_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    tool_catalog_sha256: str = Field(pattern=SHA256_PATTERN)
    arguments_sha256: str = Field(pattern=SHA256_PATTERN)
    state: ToolAttemptState
    result: ToolResultEnvelope | None = None
    requested_at_unix_ms: int = Field(ge=0)
    closed_at_unix_ms: int | None = Field(default=None, ge=0)

    @model_validator(mode="after")
    def validate_attempt(self) -> Self:
        is_terminal = self.state in TERMINAL_TOOL_ATTEMPT_STATES
        if is_terminal:
            if self.result is None or self.closed_at_unix_ms is None:
                raise ValueError("terminal ToolAttempt requires a closed result envelope")
            if self.result.tool_attempt_id != self.tool_attempt_id or self.result.attempt_state is not self.state:
                raise ValueError("ToolAttempt result must close the same attempt and state")
            if self.result.idempotency_key != self.idempotency_key:
                raise ValueError("ToolAttempt result must preserve the same idempotency key")
            if (
                self.result.retry_after_unix_ms is not None
                and self.result.retry_after_unix_ms < self.requested_at_unix_ms
            ):
                raise ValueError("tool retry-after cannot predate the attempt")
        elif self.result is not None or self.closed_at_unix_ms is not None:
            raise ValueError("open ToolAttempt cannot contain terminal result facts")
        if self.closed_at_unix_ms is not None and self.closed_at_unix_ms < self.requested_at_unix_ms:
            raise ValueError("ToolAttempt cannot close before it was requested")
        return self


class ToolEffectSummary(WorkbenchV2Contract):
    tool_attempt_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    owner: AgentExecutionOwner
    state: ToolAttemptState
    disposition: ToolExecutionDisposition
    requested: RequiredTrue
    executed: bool | None
    effect: bool | None
    effect_ref: str | None = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    outcome_known: bool
    idempotency_key: str = Field(
        min_length=1,
        max_length=200,
        pattern=IDEMPOTENCY_KEY_PATTERN,
    )
    retryable: bool
    retry_after_unix_ms: int | None = Field(ge=0)
    measured_cost: BudgetVector
    measured_usage: MeasuredBudgetVector | None = None
    receipt_ref: str | None = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    artifacts: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)

    @model_validator(mode="after")
    def validate_effect(self) -> Self:
        _validate_tool_terminal_facts(
            state=self.state,
            disposition=self.disposition,
            requested=self.requested,
            executed=self.executed,
            effect=self.effect,
            effect_ref=self.effect_ref,
            outcome_known=self.outcome_known,
            receipt_ref=self.receipt_ref,
            retryable=self.retryable,
            retry_after_unix_ms=self.retry_after_unix_ms,
        )
        _validate_measured_usage_compatibility(
            measured_cost=self.measured_cost,
            measured_usage=self.measured_usage,
        )
        return self


class ChildAssignment(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    created_by_controller: RequiredTrue
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    parent_main_agent: AgentIdentity
    child_identity: AgentIdentity
    child_name_lease: NameLease
    delegated_objective: str = Field(min_length=1, max_length=16_384)
    completion_contract: AcceptanceContract
    input_artifacts: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    capability_subset_sha256: str = Field(pattern=SHA256_PATTERN)
    budget_grant_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    model_option_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    model_selection_reason: str = Field(min_length=1, max_length=4_096)
    private_route_fingerprint: str = Field(pattern=SHA256_PATTERN)
    work_disposition: ChildWorkDisposition
    delivery_state: ChildDeliveryState
    resource_state: ChildResourceState
    current_generation: int = Field(ge=0)
    current_session_id: str | None = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    child_result_record_id: str | None = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    report_missing: bool
    parent_review: ParentReviewDisposition
    created_at_unix_ms: int = Field(ge=0)
    updated_at_unix_ms: int = Field(ge=0)

    @field_validator("delegated_objective", "model_selection_reason")
    @classmethod
    def validate_text(cls, value: str, info) -> str:
        return _validate_visible_text(value, field_name=info.field_name)

    @model_validator(mode="after")
    def validate_assignment(self) -> Self:
        if self.parent_main_agent.agent_kind is not AgentKind.MAIN:
            raise ValueError("ChildAssignment parent must be a MainAgent")
        if self.child_identity.agent_kind is not AgentKind.CHILD:
            raise ValueError("ChildAssignment child must use a ChildAgent identity")
        if (
            self.parent_main_agent.agent_authority_namespace
            != self.child_identity.agent_authority_namespace
        ):
            raise ValueError("parent and child must share an authority namespace")
        if self.child_name_lease.lease_kind is not NameLeaseKind.CHILD:
            raise ValueError("ChildAssignment requires a child name lease")
        if not _same_identity(self.child_identity, self.child_name_lease.agent):
            raise ValueError("ChildAssignment identity must match its name lease")
        if self.child_name_lease.task_execution_id != self.task_execution_id:
            raise ValueError("child name lease must belong to this TaskExecution")
        if self.child_name_lease.assignment_id != self.assignment_id:
            raise ValueError("child name lease must bind the same assignment")
        if self.child_name_lease.parent_main_agent is None or not _same_identity(
            self.parent_main_agent,
            self.child_name_lease.parent_main_agent,
        ):
            raise ValueError("child name lease must bind the same parent MainAgent")

        terminal = self.work_disposition in TERMINAL_CHILD_WORK_DISPOSITIONS
        if terminal:
            if self.child_result_record_id is None or self.delivery_state is ChildDeliveryState.NONE:
                raise ValueError("terminal child assignments require a durable result record")
        else:
            if self.child_result_record_id is not None or self.delivery_state is not ChildDeliveryState.NONE:
                raise ValueError("non-terminal child assignments cannot claim durable delivery")
            if self.parent_review is not ParentReviewDisposition.PENDING:
                raise ValueError("parent cannot review a non-terminal child assignment")

        if self.current_session_id is not None:
            if self.current_generation < 1:
                raise ValueError("child session requires a positive generation fence")
            if self.resource_state not in {
                ChildResourceState.LEASED,
                ChildResourceState.RELEASING,
            }:
                raise ValueError("child session requires leased or releasing resources")
        if self.resource_state is ChildResourceState.RESERVED:
            if self.current_session_id is not None or self.current_generation != 0:
                raise ValueError("reserved child resources cannot claim a runtime generation")
        elif self.resource_state is ChildResourceState.LEASED:
            if self.current_session_id is None or self.current_generation < 1:
                raise ValueError("leased child resources require a live fenced session")
        elif self.resource_state is ChildResourceState.RELEASING:
            if self.current_generation < 1:
                raise ValueError("releasing child resources require a fenced generation")

        if self.work_disposition in {
            ChildWorkDisposition.RUNNING,
            ChildWorkDisposition.REPORTING,
        }:
            if (
                self.resource_state is not ChildResourceState.LEASED
                or self.current_session_id is None
                or self.current_generation < 1
            ):
                raise ValueError("running or reporting child work requires a leased session")
        if self.resource_state is ChildResourceState.RELEASED:
            if not terminal:
                raise ValueError("released child resources require a terminal result")
            if self.current_session_id is not None:
                raise ValueError("released child resources cannot retain a live session")
        if (
            self.child_name_lease.state is NameLeaseState.RELEASED
            and self.resource_state is not ChildResourceState.RELEASED
        ):
            raise ValueError("child name cannot return before all child resources release")
        if self.work_disposition is ChildWorkDisposition.LOST:
            if not self.report_missing or self.current_generation < 1:
                raise ValueError("lost child assignment requires report_missing")
        elif self.report_missing:
            raise ValueError("report_missing is reserved for lost child assignments")
        if self.delivery_state in {
            ChildDeliveryState.NONE,
            ChildDeliveryState.COMMITTED,
            ChildDeliveryState.NOTIFIED,
        }:
            if self.parent_review is not ParentReviewDisposition.PENDING:
                raise ValueError("unconsumed child results cannot have a parent review")
        elif self.delivery_state is ChildDeliveryState.CONSUMED:
            if self.parent_review in {
                ParentReviewDisposition.PENDING,
                ParentReviewDisposition.NOT_REVIEWED_DUE_FUSE,
            }:
                raise ValueError("consumed child results require a semantic parent review")
        elif self.parent_review is ParentReviewDisposition.PENDING:
            raise ValueError("reconciled child results require a terminal review disposition")
        if self.updated_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("ChildAssignment update time cannot precede creation")
        return self


class ChildResultRecord(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    child_result_record_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    parent_main_agent: AgentIdentityRef
    child_identity: AgentIdentity
    child_name_snapshot: AgentNameSnapshot
    terminal_disposition: ChildWorkDisposition
    report_missing: bool
    conclusion_summary: str = Field(min_length=1, max_length=32_768)
    parent_plan_recommendations: tuple[str, ...] = Field(default=(), max_length=256)
    evidence: tuple[ProvenanceRef, ...] = Field(default=(), max_length=512)
    artifacts: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    budget_consumed: _LegacyCompatibleChildBudgetVector
    measured_usage: MeasuredBudgetVector | None = None
    measurement_method_ref: ChildTerminalMeasurementMethodRef | None = None
    budget_refunded: _LegacyCompatibleChildBudgetVector
    unresolved_items: tuple[str, ...] = Field(default=(), max_length=256)
    effects: tuple[ToolEffectSummary, ...] = Field(default=(), max_length=512)
    outcome_unknown: bool = False
    responsibility_receipt_refs: tuple[str, ...] = Field(default=(), max_length=512)
    resource_state: ChildResourceState
    committed_sequence: int = Field(ge=0)
    committed_at_unix_ms: int = Field(ge=0)
    committed_by_controller: RequiredTrue

    @field_validator("budget_consumed", "budget_refunded", mode="before")
    @classmethod
    def accept_framework_budget(cls, value: Any):
        return _coerce_child_terminal_budget(value)

    @model_serializer(mode="wrap")
    def serialize_legacy_shape(self, handler):
        payload = handler(self)
        if self.measured_usage is None:
            payload.pop("measured_usage", None)
            payload.pop("measurement_method_ref", None)
        return _serialize_legacy_child_provider_budgets(
            payload=payload,
            measured_usage=self.measured_usage,
            measurement_method_ref=self.measurement_method_ref,
            budgets={
                "budget_consumed": self.budget_consumed,
                "budget_refunded": self.budget_refunded,
            },
        )

    @field_validator(
        "conclusion_summary",
    )
    @classmethod
    def validate_summary(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="conclusion_summary")

    @field_validator("parent_plan_recommendations", "unresolved_items")
    @classmethod
    def validate_text_lists(cls, value: tuple[str, ...], info) -> tuple[str, ...]:
        return tuple(_validate_visible_text(item, field_name=info.field_name) for item in value)

    @model_validator(mode="after")
    def validate_child_result(self) -> Self:
        validate_child_terminal_measurement(
            measured_usage=self.measured_usage,
            measurement_method_ref=self.measurement_method_ref,
            budget_consumed=self.budget_consumed,
            budget_refunded=self.budget_refunded,
        )
        _validate_legacy_child_provider_budgets(
            measured_usage=self.measured_usage,
            measurement_method_ref=self.measurement_method_ref,
            budget_consumed=self.budget_consumed,
            budget_refunded=self.budget_refunded,
        )
        if self.measured_usage is not None:
            if _framework_child_budget(self.budget_consumed) != BudgetVector(
                **self.measured_usage.known_values()
            ):
                raise ValueError("Child result budget is not its known measurement projection")
            if self.measured_usage.unknown_dimensions() and not self.responsibility_receipt_refs:
                raise ValueError("unknown Child usage requires responsibility")
        if self.terminal_disposition not in TERMINAL_CHILD_WORK_DISPOSITIONS:
            raise ValueError("ChildResultRecord requires a terminal work disposition")
        if self.child_identity.agent_kind is not AgentKind.CHILD:
            raise ValueError("ChildResultRecord requires a ChildAgent identity")
        if (
            self.parent_main_agent.agent_authority_namespace
            != self.child_identity.agent_authority_namespace
        ):
            raise ValueError("child result parent and child must share authority")
        if self.child_name_snapshot.english_name_key != self.child_identity.english_name_key:
            raise ValueError("child result name snapshot must match immutable identity")
        if self.child_name_snapshot.category not in {
            AgentNameCategory.PLANET,
            AgentNameCategory.DWARF_PLANET,
            AgentNameCategory.STAR,
            AgentNameCategory.NATURAL_SATELLITE,
            AgentNameCategory.OTHER_NAMED_CELESTIAL_BODY,
        }:
            raise ValueError("child result name must use an approved celestial category")
        if (self.terminal_disposition is ChildWorkDisposition.LOST) != self.report_missing:
            raise ValueError("only lost child results carry report_missing")
        if self.resource_state is not ChildResourceState.RELEASED:
            raise ValueError("durable ChildResultRecord requires released runtime resources")
        if len(set(self.responsibility_receipt_refs)) != len(
            self.responsibility_receipt_refs
        ):
            raise ValueError("child result responsibility receipts must be unique")
        effect_unknown = any(not effect.outcome_known for effect in self.effects)
        if effect_unknown and not self.outcome_unknown:
            raise ValueError("unknown child effects require outcome_unknown")
        if self.outcome_unknown and not self.responsibility_receipt_refs:
            raise ValueError("outcome_unknown requires a responsibility receipt")
        for effect in self.effects:
            if effect.owner.task_execution_id != self.task_execution_id:
                raise ValueError("child result effect belongs to another TaskExecution")
            if not _same_identity(effect.owner.identity, self.child_identity):
                raise ValueError("child result effect belongs to another Agent")
        return self

    def validate_against_assignment(self, *, assignment: ChildAssignment) -> Self:
        if self.assignment_id != assignment.assignment_id:
            raise ValueError("ChildResultRecord belongs to another assignment")
        if self.task_execution_id != assignment.task_execution_id:
            raise ValueError("ChildResultRecord belongs to another TaskExecution")
        if not _same_identity(self.parent_main_agent, assignment.parent_main_agent):
            raise ValueError("ChildResultRecord belongs to another parent MainAgent")
        if self.child_identity != assignment.child_identity:
            raise ValueError("ChildResultRecord belongs to another ChildAgent")
        if self.child_name_snapshot != assignment.child_name_lease.name_snapshot:
            raise ValueError("ChildResultRecord name snapshot does not match its lease")
        if assignment.work_disposition not in TERMINAL_CHILD_WORK_DISPOSITIONS:
            raise ValueError("ChildResultRecord cannot close non-terminal child work")
        if self.terminal_disposition is not assignment.work_disposition:
            raise ValueError("ChildResultRecord terminal disposition does not match")
        if self.report_missing != assignment.report_missing:
            raise ValueError("ChildResultRecord report_missing does not match")
        if assignment.child_result_record_id != self.child_result_record_id:
            raise ValueError("ChildAssignment does not reference this durable result")
        if assignment.delivery_state is ChildDeliveryState.NONE:
            raise ValueError("ChildResultRecord must be durably committed before delivery")
        resource_order = {
            ChildResourceState.RESERVED: 0,
            ChildResourceState.LEASED: 1,
            ChildResourceState.RELEASING: 2,
            ChildResourceState.RELEASED: 3,
        }
        if resource_order[self.resource_state] > resource_order[assignment.resource_state]:
            raise ValueError("ChildAssignment resource state predates its result snapshot")
        if not (
            assignment.created_at_unix_ms
            <= self.committed_at_unix_ms
            <= assignment.updated_at_unix_ms
        ):
            raise ValueError("ChildResultRecord commit time is outside its assignment")
        return self


class ConsultationDeadlinePolicy(WorkbenchV2Contract):
    reply_deadline_unix_ms: int = Field(ge=0)
    on_timeout: Literal["block_with_evidence", "fail_with_evidence"]
    default_resolution_summary: str = Field(min_length=1, max_length=8_192)

    @field_validator("default_resolution_summary")
    @classmethod
    def validate_summary(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="default_resolution_summary")


class ConsultationRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    envelope_visibility: Literal["internal"]
    request_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    origin: InternalBeichenOriginEnvelope
    requested_by: AgentExecutionOwner
    generation_fence: int = Field(ge=1)
    question: str = Field(min_length=1, max_length=16_384)
    blocking_reason: str = Field(min_length=1, max_length=16_384)
    known_facts: tuple[str, ...] = Field(default=(), max_length=256)
    attempted_evidence: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    requested_answer_schema: dict[str, JsonValue]
    answer_schema_sha256: str = Field(pattern=SHA256_PATTERN)
    deadline_policy: ConsultationDeadlinePolicy
    child_barrier_closed: RequiredTrue
    in_flight_tool_attempts: RequiredZero
    created_at_unix_ms: int = Field(ge=0)

    @field_validator("question", "blocking_reason")
    @classmethod
    def validate_text(cls, value: str, info) -> str:
        return _validate_visible_text(value, field_name=info.field_name)

    @field_validator("known_facts")
    @classmethod
    def validate_known_facts(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        return tuple(_validate_visible_text(item, field_name="known_facts") for item in value)

    @field_validator("requested_answer_schema", mode="before")
    @classmethod
    def copy_finite_answer_schema(cls, value: Any) -> Any:
        return _deep_copy_finite_json(value, field_name="requested_answer_schema")

    @model_validator(mode="after")
    def validate_consultation(self) -> Self:
        if self.requested_by.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("only MainAgent can create a Beichen consultation")
        if self.requested_by.task_execution_id != self.task_execution_id:
            raise ValueError("consultation requester must own the same TaskExecution")
        if (
            self.requested_by.identity.agent_authority_namespace
            != self.origin.owner.owner_namespace
        ):
            raise ValueError("consultation authority must match its authenticated owner scope")
        if canonical_sha256(self.requested_answer_schema) != self.answer_schema_sha256:
            raise ValueError("consultation answer schema digest does not match")
        try:
            Draft202012Validator.check_schema(
                _thaw_json_containers(self.requested_answer_schema)
            )
        except Exception as exc:
            raise ValueError("consultation answer schema is not valid Draft 2020-12 JSON Schema") from exc
        if self.deadline_policy.reply_deadline_unix_ms <= self.created_at_unix_ms:
            raise ValueError("consultation reply deadline must be in the future")
        return self

    def validate_for_open(self, *, task_execution: TaskExecution) -> Self:
        if self.task_execution_id != task_execution.execution_id:
            raise ValueError("consultation belongs to another TaskExecution")
        if task_execution.lifecycle_state is TaskLifecycleState.ACTIVE:
            if task_execution.open_consultation_request_id is not None:
                raise ValueError("active task already has an open consultation")
            if self.created_at_unix_ms < task_execution.updated_at_unix_ms:
                raise ValueError("new consultation predates the active task head")
        elif task_execution.lifecycle_state is TaskLifecycleState.WAITING_FOR_BEICHEN:
            if task_execution.open_consultation_request_id != self.request_id:
                raise ValueError("waiting task is replaying another consultation")
            if self.created_at_unix_ms > task_execution.updated_at_unix_ms:
                raise ValueError("replayed consultation postdates the waiting task head")
        else:
            raise ValueError("consultation can open only from active or waiting replay")
        if (
            task_execution.origin.origin_kind is not TaskOriginKind.BEICHEN
            or not task_execution.origin.beichen_consultation_allowed
        ):
            raise ValueError("TaskExecution lacks authenticated Beichen consultation authority")
        if task_execution.owner != self.origin.owner:
            raise ValueError("consultation owner does not match the TaskExecution")
        if task_execution.origin.caller_ref != self.origin.caller_ref:
            raise ValueError("consultation origin caller does not match the TaskExecution")
        if (
            task_execution.origin.authentication_context_ref
            != self.origin.authentication_context_ref
        ):
            raise ValueError("consultation authentication context does not match")
        if not _same_identity(
            self.requested_by.identity,
            task_execution.main_agent_identity,
        ):
            raise ValueError("consultation requester is not the TaskExecution MainAgent")
        if self.generation_fence != task_execution.generation:
            raise ValueError("consultation generation fence is stale")
        if self.created_at_unix_ms < task_execution.created_at_unix_ms:
            raise ValueError("consultation cannot predate its TaskExecution")
        return self


class ConsultationReply(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    envelope_visibility: Literal["internal"]
    request_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    origin: InternalBeichenOriginEnvelope
    generation_fence: int = Field(ge=1)
    answer_schema_sha256: str = Field(pattern=SHA256_PATTERN)
    answer: JsonValue
    resolution_summary: str = Field(min_length=1, max_length=8_192)
    replied_at_unix_ms: int = Field(ge=0)

    @field_validator("resolution_summary")
    @classmethod
    def validate_resolution(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="resolution_summary")

    @field_validator("answer", mode="before")
    @classmethod
    def copy_finite_answer(cls, value: Any) -> Any:
        return _deep_copy_finite_json(value, field_name="answer")

    def validate_for_apply(
        self,
        *,
        request: ConsultationRequest,
        task_execution: TaskExecution,
    ) -> Self:
        request.validate_for_open(task_execution=task_execution)
        if task_execution.lifecycle_state is not TaskLifecycleState.WAITING_FOR_BEICHEN:
            raise ValueError("consultation reply applies only to waiting_for_beichen")
        if task_execution.open_consultation_request_id != request.request_id:
            raise ValueError("consultation request is not the task's unique open request")
        if self.request_id != request.request_id:
            raise ValueError("consultation reply request fence does not match")
        if self.task_execution_id != request.task_execution_id:
            raise ValueError("consultation reply execution does not match its request")
        if self.task_execution_id != task_execution.execution_id:
            raise ValueError("consultation reply does not belong to the waiting TaskExecution")
        if self.generation_fence != request.generation_fence:
            raise ValueError("consultation reply generation does not match its request")
        if self.generation_fence != task_execution.generation:
            raise ValueError("consultation reply generation is stale for the TaskExecution")
        if self.answer_schema_sha256 != request.answer_schema_sha256:
            raise ValueError("consultation reply schema digest does not match its request")
        if task_execution.owner != request.origin.owner or self.origin.owner != task_execution.owner:
            raise ValueError("consultation reply authority does not match the task owner")
        if (
            task_execution.origin.origin_kind is not TaskOriginKind.BEICHEN
            or not task_execution.origin.beichen_consultation_allowed
        ):
            raise ValueError("TaskExecution does not possess Beichen consultation authority")
        if not _same_identity(
            request.requested_by.identity,
            task_execution.main_agent_identity,
        ):
            raise ValueError("consultation requester is not the TaskExecution MainAgent")
        if self.replied_at_unix_ms < request.created_at_unix_ms:
            raise ValueError("consultation reply cannot predate its request")
        if self.replied_at_unix_ms > request.deadline_policy.reply_deadline_unix_ms:
            raise ValueError("consultation reply arrived after the durable deadline")

        validator = Draft202012Validator(
            _thaw_json_containers(request.requested_answer_schema)
        )
        error = next(validator.iter_errors(_thaw_json_containers(self.answer)), None)
        if error is not None:
            raise ValueError(f"consultation answer violates its frozen schema: {error.message}")
        return self


class BudgetSummary(WorkbenchV2Contract):
    hard_envelope_sha256: str = Field(pattern=SHA256_PATTERN)
    total_granted: BudgetVector
    total_consumed: BudgetVector
    total_refunded: BudgetVector
    remaining_at_finalization: BudgetVector
    grant_count: int = Field(ge=0)
    settlement_count: int = Field(ge=0)
    emergency_fused: bool
    remaining_unknown_dimensions: tuple[str, ...] = Field(
        default=(), max_length=64
    )
    unknown_liability_refs: tuple[str, ...] = Field(default=(), max_length=100_000)
    canonical_budget_state_sha256: str | None = Field(
        default=None, pattern=SHA256_PATTERN
    )

    @model_validator(mode="after")
    def validate_unknown_budget_state(self) -> Self:
        dimensions = set(BudgetVector.model_fields)
        if (
            len(set(self.remaining_unknown_dimensions))
            != len(self.remaining_unknown_dimensions)
            or set(self.remaining_unknown_dimensions) - dimensions
        ):
            raise ValueError("FinalLedger budget unknown dimensions are invalid")
        if len(set(self.unknown_liability_refs)) != len(
            self.unknown_liability_refs
        ):
            raise ValueError("FinalLedger budget liability refs must be unique")
        if self.remaining_unknown_dimensions and (
            not self.unknown_liability_refs
            or self.canonical_budget_state_sha256 is None
        ):
            raise ValueError(
                "unknown FinalLedger budget dimensions require canonical liability evidence"
            )
        return self


class FinalMainAgentSnapshot(WorkbenchV2Contract):
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    identity: AgentIdentity
    name_lease_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    name_lease_state_at_finalization: Literal[NameLeaseState.RESERVED]
    name_snapshot: AgentNameSnapshot
    title_snapshot: TitleSourcePolicySnapshot

    @model_validator(mode="after")
    def validate_main_snapshot(self) -> Self:
        if self.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("FinalLedger main snapshot requires MainAgent identity")
        if self.name_snapshot.category is not AgentNameCategory.CONSTELLATION:
            raise ValueError("FinalLedger main snapshot requires constellation name")
        if self.name_snapshot.english_name_key != self.identity.english_name_key:
            raise ValueError("FinalLedger main name snapshot must match identity")
        if self.title_snapshot.task_port_ref != self.task_port_ref:
            raise ValueError("FinalLedger main title must match its frozen task port")
        return self


class ChildContributionSummary(WorkbenchV2Contract):
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    parent_main_agent: AgentIdentityRef
    child_identity: AgentIdentity
    child_name_snapshot: AgentNameSnapshot
    terminal_disposition: ChildWorkDisposition
    report_missing: bool
    conclusion_summary: str = Field(min_length=1, max_length=16_384)
    artifacts: tuple[ArtifactRef, ...] = Field(max_length=512)
    budget_consumed: BudgetVector
    parent_review: ParentReviewDisposition
    delivery_state: ChildDeliveryState
    resource_state: Literal[ChildResourceState.RELEASED]

    @field_validator("conclusion_summary")
    @classmethod
    def validate_summary(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="conclusion_summary")

    @model_validator(mode="after")
    def validate_contribution(self) -> Self:
        if self.child_identity.agent_kind is not AgentKind.CHILD:
            raise ValueError("child contribution requires ChildAgent identity")
        if (
            self.parent_main_agent.agent_authority_namespace
            != self.child_identity.agent_authority_namespace
            or self.parent_main_agent.agent_id == self.child_identity.agent_id
        ):
            raise ValueError("child contribution requires a scoped parent MainAgent")
        if self.child_name_snapshot.english_name_key != self.child_identity.english_name_key:
            raise ValueError("child contribution name snapshot must match identity")
        if self.child_name_snapshot.category not in CHILD_NAME_CATEGORIES:
            raise ValueError("child contribution requires an approved celestial name")
        if self.terminal_disposition not in TERMINAL_CHILD_WORK_DISPOSITIONS:
            raise ValueError("child contribution must be terminal")
        if (self.terminal_disposition is ChildWorkDisposition.LOST) != self.report_missing:
            raise ValueError("lost child contribution must preserve report_missing")
        if self.delivery_state is ChildDeliveryState.NONE:
            raise ValueError("child contribution requires a durable result delivery fact")
        if self.delivery_state in {
            ChildDeliveryState.COMMITTED,
            ChildDeliveryState.NOTIFIED,
        }:
            if self.parent_review is not ParentReviewDisposition.PENDING:
                raise ValueError("unconsumed child contribution cannot claim parent review")
        elif self.parent_review is ParentReviewDisposition.PENDING:
            raise ValueError("consumed child contribution requires parent review")
        return self


def _validate_reference_tuple(value: tuple[str, ...], *, field_name: str) -> tuple[str, ...]:
    if len(set(value)) != len(value):
        raise ValueError(f"{field_name} must be unique")
    for item in value:
        if not 1 <= len(item) <= 192 or re.fullmatch(REFERENCE_PATTERN, item) is None:
            raise ValueError(f"{field_name} contains a non-canonical reference")
    return value


class CleanupTarget(WorkbenchV2Contract):
    target_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    target_kind: CleanupTargetKind
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    agent_owner: AgentIdentityRef | None

    @model_validator(mode="after")
    def validate_target(self) -> Self:
        if self.target_kind is CleanupTargetKind.TASK_EXECUTION:
            if self.target_ref != self.task_execution_id or self.agent_owner is not None:
                raise ValueError("TaskExecution cleanup target must be self-scoped")
        elif self.agent_owner is None:
            raise ValueError("non-task cleanup targets require a scoped Agent owner")
        if (
            self.target_kind is CleanupTargetKind.MAIN_AGENT
            and self.agent_owner is not None
            and self.target_ref != self.agent_owner.agent_id
        ):
            raise ValueError("MainAgent cleanup target must use its immutable Agent ID")
        return self


class CleanupCompletion(WorkbenchV2Contract):
    target_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    cleanup_receipt_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )


class CleanupContinuation(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    cleanup_continuation_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    final_record_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    final_record_sha256: str = Field(pattern=SHA256_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    owner: OwnerRef
    post_final_record_commit: RequiredTrue
    state: CleanupContinuationState
    generation: int = Field(ge=1)
    cleanup_targets: tuple[CleanupTarget, ...] = Field(min_length=1, max_length=1_024)
    pending_target_refs: tuple[str, ...] = Field(max_length=1_024)
    completed_bindings: tuple[CleanupCompletion, ...] = Field(max_length=1_024)
    last_committed_sequence: int = Field(ge=0)
    created_at_unix_ms: int = Field(ge=0)
    updated_at_unix_ms: int = Field(ge=0)
    completed_at_unix_ms: int | None = Field(ge=0)
    committed_by_controller: RequiredTrue

    @field_validator("pending_target_refs")
    @classmethod
    def validate_reference_lists(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        return _validate_reference_tuple(value, field_name="pending_target_refs")

    @model_validator(mode="after")
    def validate_continuation(self) -> Self:
        target_refs = [target.target_ref for target in self.cleanup_targets]
        if len(set(target_refs)) != len(target_refs):
            raise ValueError("cleanup target references must be unique")
        if any(
            target.task_execution_id != self.task_execution_id
            for target in self.cleanup_targets
        ):
            raise ValueError("cleanup targets must belong to the same TaskExecution")
        completion_target_refs = [
            binding.target_ref for binding in self.completed_bindings
        ]
        completion_receipt_ids = [
            binding.cleanup_receipt_id for binding in self.completed_bindings
        ]
        if len(set(completion_target_refs)) != len(completion_target_refs):
            raise ValueError("each cleanup target can have only one completion binding")
        if len(set(completion_receipt_ids)) != len(completion_receipt_ids):
            raise ValueError("each cleanup receipt can close only one target")
        all_refs = set(target_refs)
        pending = set(self.pending_target_refs)
        completed = set(completion_target_refs)
        if pending & completed or pending | completed != all_refs:
            raise ValueError("cleanup pending/completed refs must partition the frozen cleanup plan")
        if self.updated_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("cleanup continuation update cannot predate creation")
        if self.state is CleanupContinuationState.COMPLETED:
            if self.pending_target_refs or self.completed_at_unix_ms is None:
                raise ValueError("completed cleanup continuation cannot retain pending work")
        elif self.completed_at_unix_ms is not None:
            raise ValueError("non-terminal cleanup continuation cannot claim completion")
        if (
            self.completed_at_unix_ms is not None
            and self.completed_at_unix_ms < self.updated_at_unix_ms
        ):
            raise ValueError("cleanup completion cannot predate its last update")
        return self

    def validate_against_final_record(
        self,
        *,
        final_record: FinalLedgerRecord,
    ) -> Self:
        if self.final_record_id != final_record.final_record_id:
            raise ValueError("cleanup continuation belongs to another FinalLedgerRecord")
        if self.final_record_sha256 != canonical_sha256(final_record):
            raise ValueError("cleanup continuation FinalLedger digest does not match")
        if self.task_execution_id != final_record.task_execution_id:
            raise ValueError("cleanup continuation belongs to another TaskExecution")
        if self.owner != final_record.owner:
            raise ValueError("cleanup continuation owner does not match FinalLedger")
        if self.cleanup_continuation_id != final_record.cleanup_continuation_id:
            raise ValueError("cleanup continuation identity does not match FinalLedger")
        if self.cleanup_targets != final_record.pending_cleanup_targets:
            raise ValueError("cleanup continuation must preserve the frozen pending plan")
        if self.last_committed_sequence <= final_record.last_ledger_sequence:
            raise ValueError("cleanup continuation sequence must follow FinalLedger commit")
        if self.created_at_unix_ms < final_record.finalized_at_unix_ms:
            raise ValueError("cleanup continuation must start after FinalLedger finalization")
        return self


class CleanupReceipt(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    cleanup_receipt_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    cleanup_continuation_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    final_record_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    target: CleanupTarget
    post_final_record_commit: RequiredTrue
    disposition: CleanupReceiptDisposition
    outcome_known: bool
    responsibility_receipt_ref: str | None = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    error: ErrorEnvelope | None
    committed_sequence: int = Field(ge=0)
    committed_at_unix_ms: int = Field(ge=0)
    committed_by_controller: RequiredTrue

    @model_validator(mode="after")
    def validate_receipt(self) -> Self:
        if self.target.task_execution_id != self.task_execution_id:
            raise ValueError("cleanup receipt target belongs to another TaskExecution")
        if (
            self.target.target_kind in INTERNAL_CLEANUP_TARGET_KINDS
            and self.disposition is not CleanupReceiptDisposition.RELEASED
        ):
            raise ValueError("internal live cleanup targets require confirmed release")
        if self.disposition is CleanupReceiptDisposition.RELEASED:
            if not self.outcome_known or self.responsibility_receipt_ref is not None or self.error is not None:
                raise ValueError("released cleanup requires a known clean outcome")
        else:
            if self.outcome_known or self.responsibility_receipt_ref is None or self.error is None:
                raise ValueError("unknown or handed-off cleanup requires receipt ownership and error")
        return self

    def validate_against_continuation(
        self,
        *,
        continuation: CleanupContinuation,
        final_record: FinalLedgerRecord,
    ) -> Self:
        continuation.validate_against_final_record(final_record=final_record)
        if self.cleanup_continuation_id != continuation.cleanup_continuation_id:
            raise ValueError("cleanup receipt belongs to another continuation")
        if self.final_record_id != continuation.final_record_id:
            raise ValueError("cleanup receipt belongs to another FinalLedgerRecord")
        if self.task_execution_id != continuation.task_execution_id:
            raise ValueError("cleanup receipt belongs to another TaskExecution")
        targets_by_ref = {
            target.target_ref: target for target in continuation.cleanup_targets
        }
        if targets_by_ref.get(self.target.target_ref) != self.target:
            raise ValueError("cleanup receipt target does not match the frozen cleanup plan")
        binding = next(
            (
                item
                for item in continuation.completed_bindings
                if item.target_ref == self.target.target_ref
            ),
            None,
        )
        if binding is None or binding.cleanup_receipt_id != self.cleanup_receipt_id:
            raise ValueError("cleanup receipt does not match its unique completion binding")
        if self.committed_sequence > continuation.last_committed_sequence:
            raise ValueError("cleanup receipt sequence is beyond the continuation head")
        if self.committed_sequence <= final_record.last_ledger_sequence:
            raise ValueError("cleanup receipt sequence must follow FinalLedger commit")
        if self.committed_at_unix_ms < final_record.finalized_at_unix_ms:
            raise ValueError("cleanup receipt cannot predate FinalLedger finalization")
        if self.committed_at_unix_ms < continuation.created_at_unix_ms:
            raise ValueError("cleanup receipt cannot predate its continuation")
        if self.committed_at_unix_ms > continuation.updated_at_unix_ms:
            raise ValueError("cleanup receipt time is beyond the continuation snapshot")
        return self


class FinalLedgerRecord(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    final_record_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    external_task_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    owner: OwnerRef
    origin_kind: TaskOriginKind
    caller_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    main_agent: FinalMainAgentSnapshot
    lifecycle_state: Literal[TaskLifecycleState.TERMINAL]
    terminal_disposition: TerminalDisposition
    terminal_reason: str = Field(min_length=1, max_length=16_384)
    goal_summary: str = Field(min_length=1, max_length=16_384)
    final_plan_summary: str = Field(min_length=1, max_length=32_768)
    budget_summary: BudgetSummary | FrameworkBudgetProjection
    evidence: tuple[ProvenanceRef, ...] = Field(max_length=2_048)
    artifacts: tuple[ArtifactRef, ...] = Field(max_length=2_048)
    tool_effects: tuple[ToolEffectSummary, ...] = Field(max_length=2_048)
    child_contributions: tuple[ChildContributionSummary, ...] = Field(
        max_length=1_024,
    )
    errors: tuple[FinalLedgerErrorSummary, ...] = Field(max_length=1_024)
    cleanup_continuation_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    pending_cleanup_targets: tuple[CleanupTarget, ...] = Field(
        min_length=1,
        max_length=1_024,
    )
    finalization_barrier_committed: RequiredTrue
    acceptance_coverage_verified: bool
    required_evidence_committed: bool
    structured_self_review_committed: bool
    open_consultation_request_id: Literal[None]
    unclosed_child_assignment_ids: tuple[str, ...] = Field(
        default=(), max_length=1_024
    )
    unclosed_tool_attempt_ids: tuple[()]
    continuation_allowed: RequiredFalse
    committed_by_controller: RequiredTrue
    finalization_barrier_sequence: int = Field(ge=0)
    finalization_barrier_at_unix_ms: int = Field(ge=0)
    finalization_barrier_transaction_sha256: str | None = Field(
        default=None, pattern=SHA256_PATTERN
    )
    authority_heads_sha256: str | None = Field(
        default=None, pattern=SHA256_PATTERN
    )
    last_ledger_sequence: int = Field(ge=0)
    created_at_unix_ms: int = Field(ge=0)
    finalized_at_unix_ms: int = Field(ge=0)

    @field_validator("terminal_reason", "goal_summary", "final_plan_summary")
    @classmethod
    def validate_summary_text(cls, value: str, info) -> str:
        if info.field_name == "terminal_reason":
            return validate_delivery_text(value, field_name=info.field_name)
        return _validate_visible_text(value, field_name=info.field_name)

    @model_validator(mode="after")
    def validate_final_record(self) -> Self:
        if self.finalized_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("FinalLedger cannot predate the TaskExecution")
        if self.terminal_disposition is TerminalDisposition.COMPLETED and not all(
            (
                self.acceptance_coverage_verified,
                self.required_evidence_committed,
                self.structured_self_review_committed,
            )
        ):
            raise ValueError(
                "completed FinalLedger requires verified acceptance, evidence, and review"
            )
        if self.main_agent.task_execution_id != self.task_execution_id:
            raise ValueError("FinalLedger MainAgent snapshot belongs to another task")
        if self.main_agent.task_port_ref != self.task_port_ref:
            raise ValueError("FinalLedger MainAgent task port does not match")
        if self.main_agent.identity.agent_authority_namespace != self.owner.owner_namespace:
            raise ValueError("FinalLedger MainAgent authority must match the task owner")
        if self.main_agent.title_snapshot.task_port_ref != self.task_port_ref:
            raise ValueError("FinalLedger title policy must match the task port")
        cleanup_target_refs = [
            target.target_ref for target in self.pending_cleanup_targets
        ]
        if len(set(cleanup_target_refs)) != len(cleanup_target_refs):
            raise ValueError("FinalLedger cleanup targets must be unique")
        if any(
            target.task_execution_id != self.task_execution_id
            for target in self.pending_cleanup_targets
        ):
            raise ValueError("FinalLedger cleanup targets belong to another task")
        for target in self.pending_cleanup_targets:
            if (
                target.agent_owner is not None
                and target.agent_owner.agent_authority_namespace
                != self.owner.owner_namespace
            ):
                raise ValueError("FinalLedger cleanup target authority does not match")
        required_live_cleanup_targets = {
            (CleanupTargetKind.TASK_EXECUTION, self.task_execution_id),
            (CleanupTargetKind.MAIN_AGENT, self.main_agent.identity.agent_id),
            (CleanupTargetKind.NAME_LEASE, self.main_agent.name_lease_id),
        }
        actual_cleanup_targets = {
            (target.target_kind, target.target_ref)
            for target in self.pending_cleanup_targets
        }
        if not required_live_cleanup_targets <= actual_cleanup_targets:
            raise ValueError(
                "FinalLedger must preserve TaskExecution, MainAgent, and name lease cleanup"
            )
        for target in self.pending_cleanup_targets:
            if target.target_kind in {
                CleanupTargetKind.MAIN_AGENT,
                CleanupTargetKind.NAME_LEASE,
            } and not _same_identity(
                target.agent_owner,
                self.main_agent.identity,
            ):
                raise ValueError("FinalLedger MainAgent cleanup target owner does not match")
        assignment_ids = [item.assignment_id for item in self.child_contributions]
        if len(set(assignment_ids)) != len(assignment_ids):
            raise ValueError("FinalLedger child assignments must be unique")
        unclosed = self.unclosed_child_assignment_ids
        if unclosed != tuple(sorted(set(unclosed))):
            raise ValueError(
                "FinalLedger unclosed Child assignments must be sorted and unique"
            )
        if set(unclosed) & set(assignment_ids):
            raise ValueError(
                "FinalLedger cannot both settle and defer one Child assignment"
            )
        if unclosed and self.terminal_disposition is not TerminalDisposition.COMPLETED:
            raise ValueError(
                "only successful Main completion may leave Child settlement obligations"
            )
        child_identity_refs = {
            (
                item.child_identity.agent_authority_namespace,
                item.child_identity.agent_id,
            )
            for item in self.child_contributions
        }
        if len(child_identity_refs) != len(self.child_contributions):
            raise ValueError("FinalLedger ChildAgent identities must be unique")
        for item in self.child_contributions:
            if item.task_execution_id != self.task_execution_id:
                raise ValueError("FinalLedger child contribution belongs to another task")
            if not _same_identity(
                item.parent_main_agent,
                self.main_agent.identity,
            ):
                raise ValueError("FinalLedger child contribution belongs to another MainAgent")
            if (
                item.child_identity.agent_authority_namespace
                != self.main_agent.identity.agent_authority_namespace
            ):
                raise ValueError("FinalLedger child authority must match its MainAgent")
            if item.child_identity.agent_id == self.main_agent.identity.agent_id:
                raise ValueError("FinalLedger child identity cannot equal its MainAgent")
        tool_attempt_ids = [item.tool_attempt_id for item in self.tool_effects]
        if len(set(tool_attempt_ids)) != len(tool_attempt_ids):
            raise ValueError("FinalLedger tool attempts must be unique")
        allowed_tool_owners = {
            (
                self.main_agent.identity.agent_authority_namespace,
                self.main_agent.identity.agent_id,
            ),
            *child_identity_refs,
        }
        for item in self.tool_effects:
            if item.owner.task_execution_id != self.task_execution_id:
                raise ValueError("FinalLedger tool effect belongs to another task")
            if item.owner.identity.agent_authority_namespace != self.owner.owner_namespace:
                raise ValueError("FinalLedger tool effect authority does not match")
            scoped_owner = (
                item.owner.identity.agent_authority_namespace,
                item.owner.identity.agent_id,
            )
            if scoped_owner not in allowed_tool_owners:
                raise ValueError("FinalLedger tool effect has no recorded Agent owner")
        if self.finalization_barrier_sequence > self.last_ledger_sequence:
            raise ValueError("FinalLedger cannot precede its finalization barrier")
        if self.finalization_barrier_at_unix_ms > self.finalized_at_unix_ms:
            raise ValueError("FinalLedger cannot predate its finalization barrier")
        return self

    def validate_against_task_execution_and_main_agent(
        self,
        *,
        task_execution: TaskExecution,
        main_agent: MainAgent,
        live_agent_sessions: tuple[AgentSession, ...],
    ) -> Self:
        if task_execution.lifecycle_state is not TaskLifecycleState.TERMINAL:
            raise ValueError("FinalLedger requires a terminal TaskExecution snapshot")
        if task_execution.final_ledger_record_id != self.final_record_id:
            raise ValueError("TaskExecution does not reference this FinalLedgerRecord")
        if task_execution.ledger_sequence != self.last_ledger_sequence:
            raise ValueError("FinalLedger is not the current TaskExecution ledger head")
        if task_execution.execution_id != self.task_execution_id:
            raise ValueError("FinalLedger belongs to another TaskExecution")
        if task_execution.external_task_ref != self.external_task_ref:
            raise ValueError(
                "FinalLedger external task reference does not match the TaskExecution"
            )
        if task_execution.owner != self.owner:
            raise ValueError("FinalLedger owner does not match the TaskExecution")
        if task_execution.origin.origin_kind is not self.origin_kind:
            raise ValueError("FinalLedger origin does not match the TaskExecution")
        if task_execution.origin.caller_ref != self.caller_ref:
            raise ValueError("FinalLedger caller does not match the TaskExecution")
        if task_execution.task_port_ref != self.task_port_ref:
            raise ValueError("FinalLedger task port does not match the TaskExecution")
        if task_execution.terminal_disposition is not self.terminal_disposition:
            raise ValueError("FinalLedger terminal disposition does not match")
        if task_execution.main_agent_identity != self.main_agent.identity:
            raise ValueError("FinalLedger MainAgent identity does not match the task")
        if main_agent.task_execution_id != self.task_execution_id:
            raise ValueError("MainAgent belongs to another TaskExecution")
        if main_agent.task_port_ref != self.task_port_ref:
            raise ValueError("MainAgent task port does not match FinalLedger")
        if main_agent.identity != self.main_agent.identity:
            raise ValueError("FinalLedger MainAgent snapshot has another identity")
        if main_agent.name_lease.lease_id != self.main_agent.name_lease_id:
            raise ValueError("FinalLedger MainAgent name lease does not match")
        if main_agent.name_lease.state is not NameLeaseState.RESERVED:
            raise ValueError("MainAgent name lease must remain reserved through final commit")
        if main_agent.name_lease.name_snapshot != self.main_agent.name_snapshot:
            raise ValueError("FinalLedger bilingual MainAgent name snapshot does not match")
        if main_agent.title_snapshot != self.main_agent.title_snapshot:
            raise ValueError("FinalLedger title snapshot does not match MainAgent")
        if main_agent.state not in {
            AgentLogicalState.FINALIZING,
            AgentLogicalState.TERMINAL,
        }:
            raise ValueError("MainAgent must be finalizing or terminal at final commit")
        if main_agent.current_generation != task_execution.generation:
            raise ValueError("MainAgent generation does not match the TaskExecution")
        if self.created_at_unix_ms != task_execution.created_at_unix_ms:
            raise ValueError("FinalLedger must preserve TaskExecution creation time")
        if self.finalized_at_unix_ms > task_execution.updated_at_unix_ms:
            raise ValueError("FinalLedger finalization is beyond the terminal task head")
        if self.finalized_at_unix_ms < main_agent.created_at_unix_ms:
            raise ValueError("FinalLedger cannot predate its MainAgent")
        if main_agent.updated_at_unix_ms > self.finalized_at_unix_ms:
            raise ValueError("FinalLedger cannot predate the MainAgent snapshot")

        session_ids = [session.session_id for session in live_agent_sessions]
        if len(set(session_ids)) != len(session_ids):
            raise ValueError("live AgentSession cleanup inputs must be unique")
        cleanup_targets_by_ref = {
            target.target_ref: target for target in self.pending_cleanup_targets
        }
        for session in live_agent_sessions:
            if session.owner.task_execution_id != self.task_execution_id:
                raise ValueError("cleanup AgentSession belongs to another task")
            if not _same_identity(session.owner.identity, main_agent.identity):
                raise ValueError("cleanup AgentSession belongs to another Agent")
            expected_target = CleanupTarget(
                target_ref=session.session_id,
                target_kind=CleanupTargetKind.AGENT_SESSION,
                task_execution_id=self.task_execution_id,
                agent_owner=main_agent.identity.as_ref(),
            )
            if cleanup_targets_by_ref.get(session.session_id) != expected_target:
                raise ValueError("live AgentSession lacks its typed cleanup target")
        if main_agent.current_session_id is not None:
            current_session = next(
                (
                    session
                    for session in live_agent_sessions
                    if session.session_id == main_agent.current_session_id
                ),
                None,
            )
            if current_session is None:
                raise ValueError("current MainAgent session is missing from cleanup inputs")
            if current_session.generation != main_agent.current_generation:
                raise ValueError("current MainAgent session generation does not match")
        return self


class TaskSubmitResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.submit.result"]
    caller_idempotency_key: str = Field(
        min_length=1,
        max_length=200,
        pattern=IDEMPOTENCY_KEY_PATTERN,
    )
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    disposition: TaskSubmitDisposition
    admitted: bool
    idempotency_key_bound: bool
    retryable: bool
    retry_after_unix_ms: int | None = Field(ge=0)
    execution_id: str | None = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    main_agent_identity: AgentIdentity | None
    main_name_snapshot: AgentNameSnapshot | None
    title_snapshot: TitleSourcePolicySnapshot | None
    error: ErrorEnvelope | None

    @model_validator(mode="after")
    def validate_submit_result(self) -> Self:
        identity_facts = (
            self.execution_id,
            self.main_agent_identity,
            self.main_name_snapshot,
            self.title_snapshot,
        )
        if self.disposition is TaskSubmitDisposition.ADMITTED:
            if not self.admitted or not self.idempotency_key_bound or self.retryable:
                raise ValueError("admitted submit result requires a bound successful idempotency fact")
            if any(value is None for value in identity_facts):
                raise ValueError("admitted submit result requires the frozen MainAgent identity")
            if self.retry_after_unix_ms is not None or self.error is not None:
                raise ValueError("admitted submit result cannot carry retry or error facts")
            assert self.main_agent_identity is not None
            assert self.main_name_snapshot is not None
            assert self.title_snapshot is not None
            if self.main_agent_identity.agent_kind is not AgentKind.MAIN:
                raise ValueError("submit result identity must be a MainAgent")
            if self.main_agent_identity.english_name_key != self.main_name_snapshot.english_name_key:
                raise ValueError("submit result identity must match the name snapshot")
            if self.main_name_snapshot.category is not AgentNameCategory.CONSTELLATION:
                raise ValueError("submit result MainAgent requires a constellation name")
            if self.title_snapshot.task_port_ref != self.task_port_ref:
                raise ValueError("submit result title policy must match the admitted task port")
        else:
            if self.admitted or self.idempotency_key_bound or not self.retryable:
                raise ValueError("pool exhaustion is transient, unadmitted, and does not bind idempotency")
            if any(value is not None for value in identity_facts):
                raise ValueError("pool exhaustion cannot create a partial TaskExecution or MainAgent")
            if self.retry_after_unix_ms is None or self.error is None:
                raise ValueError("pool exhaustion requires retry guidance and an error envelope")
            if self.error.code != "agent_name_pool_exhausted" or not self.error.retryable:
                raise ValueError("pool exhaustion requires its canonical retryable error")
        return self


class TaskGetResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.get.result"]
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    disposition: TaskLookupDisposition
    active_task: TaskExecution | None
    final_record: FinalLedgerRecord | None
    error: ErrorEnvelope | None

    @model_validator(mode="after")
    def validate_get_result(self) -> Self:
        if self.disposition is TaskLookupDisposition.ACTIVE:
            if self.active_task is None or self.final_record is not None or self.error is not None:
                raise ValueError("active task lookup requires exactly one TaskExecution")
            if self.active_task.execution_id != self.execution_id:
                raise ValueError("active lookup execution ID does not match")
            if self.active_task.lifecycle_state is TaskLifecycleState.TERMINAL:
                raise ValueError("terminal history must be returned as FinalLedgerRecord")
        elif self.disposition is TaskLookupDisposition.FINAL:
            if self.final_record is None or self.active_task is not None or self.error is not None:
                raise ValueError("final task lookup requires exactly one FinalLedgerRecord")
            if self.final_record.task_execution_id != self.execution_id:
                raise ValueError("final lookup execution ID does not match")
        else:
            if self.active_task is not None or self.final_record is not None or self.error is None:
                raise ValueError("not-found lookup requires only its error envelope")
            if self.error.code != "task_not_found" or self.error.retryable:
                raise ValueError("not-found lookup requires its canonical non-retryable error")
        return self


class TaskListResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.list.result"]
    active_tasks: tuple[TaskExecution, ...] = Field(max_length=200)
    final_records: tuple[FinalLedgerRecord, ...] = Field(max_length=200)
    next_cursor: str | None = Field(min_length=1, max_length=512)

    @model_validator(mode="after")
    def validate_list_result(self) -> Self:
        active_ids = [item.execution_id for item in self.active_tasks]
        final_ids = [item.task_execution_id for item in self.final_records]
        if len(set(active_ids)) != len(active_ids) or len(set(final_ids)) != len(final_ids):
            raise ValueError("task list results must not contain duplicate executions")
        if set(active_ids) & set(final_ids):
            raise ValueError("an execution cannot be both active and final")
        if any(item.lifecycle_state is TaskLifecycleState.TERMINAL for item in self.active_tasks):
            raise ValueError("terminal history belongs in FinalLedgerRecord results")
        return self


class TaskCancelResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.cancel.result"]
    caller_idempotency_key: str = Field(
        min_length=1,
        max_length=200,
        pattern=IDEMPOTENCY_KEY_PATTERN,
    )
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    disposition: TaskCancelDisposition
    idempotency_key_bound: bool
    lifecycle_state: TaskLifecycleState | None
    final_record_id: str | None = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    error: ErrorEnvelope | None

    @model_validator(mode="after")
    def validate_cancel_result(self) -> Self:
        if self.disposition in {
            TaskCancelDisposition.CANCELLING,
            TaskCancelDisposition.ALREADY_CANCELLING,
        }:
            if (
                not self.idempotency_key_bound
                or self.lifecycle_state is not TaskLifecycleState.CANCELLING
                or self.final_record_id is not None
                or self.error is not None
            ):
                raise ValueError("cancelling result requires a bound cancelling lifecycle")
        elif self.disposition is TaskCancelDisposition.ALREADY_TERMINAL:
            if (
                not self.idempotency_key_bound
                or self.lifecycle_state is not TaskLifecycleState.TERMINAL
                or self.final_record_id is None
                or self.error is not None
            ):
                raise ValueError("already-terminal cancellation requires its FinalLedger reference")
        else:
            if (
                self.idempotency_key_bound
                or self.lifecycle_state is not None
                or self.final_record_id is not None
                or self.error is None
            ):
                raise ValueError("not-found cancellation cannot bind an execution")
            if self.error.code != "task_not_found" or self.error.retryable:
                raise ValueError("not-found cancellation requires its canonical error")
        return self


__all__ = [
    "WORKBENCH_V2_SCHEMA_VERSION",
    "CHILD_FRAMEWORK_USAGE_METHOD_V4",
    "CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3",
    "AcceptanceContract",
    "AgentExecutionOwner",
    "AgentLogicalState",
    "AgentSession",
    "AgentSessionState",
    "ArtifactRef",
    "AssetBinding",
    "BudgetDecision",
    "BudgetGrant",
    "BudgetGrantKind",
    "BudgetSummary",
    "BudgetVector",
    "ChildAllocationProposal",
    "ChildAssignment",
    "ChildContributionSummary",
    "ChildDeliveryState",
    "ChildResourceState",
    "ChildResultRecord",
    "ChildTerminalMeasurementMethodRef",
    "ChildWorkDisposition",
    "CleanupCompletion",
    "CleanupContinuation",
    "CleanupContinuationState",
    "CleanupReceipt",
    "CleanupReceiptDisposition",
    "CleanupTarget",
    "CleanupTargetKind",
    "ConsultationDeadlinePolicy",
    "ConsultationReply",
    "ConsultationRequest",
    "ContinuationProposal",
    "ErrorEnvelope",
    "FinalLedgerErrorSummary",
    "FinalLedgerRecord",
    "FinalMainAgentSnapshot",
    "InternalBeichenOriginEnvelope",
    "MainAgent",
    "OwnerRef",
    "ParentReviewDisposition",
    "ParallelPlanGroup",
    "PlanAcceptanceCoverage",
    "PlanEvidenceRequirement",
    "PlanItem",
    "PlanItemState",
    "PlanRevision",
    "PlanUnknown",
    "ProposalFailureClass",
    "ProvenanceRef",
    "ProvenanceSourceKind",
    "Step",
    "StepOutcome",
    "StepState",
    "StepToolDisclosureIntent",
    "TaskCancelRequest",
    "TaskCancelDisposition",
    "TaskCancelResponse",
    "TaskExecution",
    "TaskFileBinding",
    "TaskGetRequest",
    "TaskGetResponse",
    "TaskLifecycleState",
    "TaskLookupDisposition",
    "TaskListRequest",
    "TaskListResponse",
    "TaskOriginEnvelope",
    "TaskOriginKind",
    "TaskPhase",
    "TaskSubmitRequest",
    "TaskSubmitDisposition",
    "TaskSubmitResponse",
    "TerminalDisposition",
    "ToolAttempt",
    "ToolAttemptState",
    "ToolEffectSummary",
    "ToolExecutionDisposition",
    "ToolResultEnvelope",
    "WorkbenchV2Contract",
    "canonical_json_bytes",
    "canonical_sha256",
    "validate_delivery_text",
    "validate_child_terminal_measurement",
]
