from __future__ import annotations

import threading
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from typing import Any, Literal, Self

from pydantic import Field, ValidationInfo, model_validator

from ..contracts import (
    ArtifactRef,
    RequiredTrue,
    WorkbenchV2Contract,
    canonical_json_bytes,
    _is_runtime_accepted_contract,
)
from ..generated_digests import create_with_digests, set_or_check_digest
from .descriptors import (
    ToolAvailabilityState,
    UnifiedToolDescriptor,
    canonical_tool_sha256 as canonical_sha256,
)


TOOL_REGISTRY_SCHEMA_VERSION: Literal["1.0"] = "1.0"
SHA256_PATTERN = r"^[0-9a-f]{64}$"
INITIAL_WEB_RESEARCH_DESCRIPTOR_REFS = tuple(
    sorted(
        (
            "workbench.common.web.open.v1",
            "workbench.common.web.search.v1",
        )
    )
)
_WEB_INITIAL_RESEARCH_PAIR = frozenset(INITIAL_WEB_RESEARCH_DESCRIPTOR_REFS)


@dataclass(frozen=True, slots=True)
class _AcceptedTaskToolCatalog:
    envelope: "TaskToolEnvelope"
    artifact: ArtifactRef


class _AcceptedTaskToolCatalogCell:
    """One current Task-generation catalog slot owned by a live runtime epoch."""

    __slots__ = ("_key", "_catalog", "_lock")

    def __init__(self) -> None:
        self._key: tuple[object, ...] | None = None
        self._catalog: _AcceptedTaskToolCatalog | None = None
        self._lock = threading.Lock()

    def resolve(
        self,
        *,
        key: tuple[object, ...],
        artifact: ArtifactRef | None,
        builder: Callable[[], _AcceptedTaskToolCatalog],
    ) -> _AcceptedTaskToolCatalog:
        with self._lock:
            if self._key == key and self._catalog is not None:
                if artifact is not None and self._catalog.artifact != artifact:
                    raise ToolEnvelopeViolation(
                        "Task tool catalog cache differs from its reference"
                    )
                return self._catalog
            catalog = builder()
            if type(catalog) is not _AcceptedTaskToolCatalog:
                raise ToolEnvelopeViolation(
                    "Task tool catalog acceptance returned a foreign value"
                )
            if artifact is not None and catalog.artifact != artifact:
                raise ToolEnvelopeViolation(
                    "Task tool catalog acceptance differs from its reference"
                )
            self._key = key
            self._catalog = catalog
            return catalog


def task_tool_catalog_cache_key(reference: object) -> tuple[object, ...]:
    return (
        getattr(reference, "generation"),
        getattr(reference, "management_registry_sha256"),
        tuple(getattr(reference, "descriptor_refs")),
        tuple(getattr(reference, "allowed_capability_refs")),
        tuple(getattr(reference, "allowed_permission_refs")),
        getattr(reference, "policy_ref"),
        getattr(reference, "frozen_at_unix_ms"),
    )


class ToolRegistryError(RuntimeError):
    code = "llm.workbench.v2.tool_registry_error"


class ToolRegistryFrozenError(ToolRegistryError):
    code = "llm.workbench.v2.tool_registry_frozen"


class RuntimeToolMutationDenied(ToolRegistryError):
    code = "llm.workbench.v2.runtime_tool_mutation_denied"


class ToolEnvelopeViolation(ToolRegistryError):
    code = "llm.workbench.v2.tool_envelope_violation"


def controller_step_disclosure_refs(
    *,
    allowed_descriptor_refs: tuple[str, ...],
    disclosure_intent: str,
) -> tuple[str, ...]:
    """Expose the complete Task-approved tool set to the autonomous agent.

    The Task-port capability remains the security boundary.  The framework no
    longer infers business intent and withholds a tool until a scripted Step;
    the model sees every approved external tool and decides whether to use it.
    Legacy intent values remain readable because they now select the same set.
    """

    allowed = tuple(sorted(set(allowed_descriptor_refs)))
    if allowed != allowed_descriptor_refs:
        raise ToolEnvelopeViolation(
            "controller disclosure allowed refs must be sorted and unique"
        )
    _require_atomic_research_pair(
        selected=frozenset(allowed),
        available=frozenset(allowed),
    )
    if disclosure_intent in {"generic", "web_research"}:
        if disclosure_intent == "web_research" and not (
            _WEB_INITIAL_RESEARCH_PAIR <= set(allowed)
        ):
            raise ToolEnvelopeViolation(
                "web research disclosure requires the frozen complete web pair"
            )
        return allowed
    raise ToolEnvelopeViolation("controller disclosure intent is not recognized")


def task_port_tool_capability_material(
    *,
    task_port_ref: str,
    management_registry_sha256: str,
    descriptors: Sequence[UnifiedToolDescriptor],
) -> dict[str, Any]:
    """Canonical management fact binding one Task port to approved tools."""

    if not isinstance(task_port_ref, str) or not task_port_ref:
        raise ToolRegistryError("Task-port tool capability has an invalid port ref")
    if (
        not isinstance(management_registry_sha256, str)
        or len(management_registry_sha256) != 64
        or any(character not in "0123456789abcdef" for character in management_registry_sha256)
    ):
        raise ToolRegistryError(
            "Task-port tool capability has an invalid registry digest"
        )
    normalized = tuple(descriptors)
    if any(type(item) is not UnifiedToolDescriptor for item in normalized):
        raise ToolRegistryError(
            "Task-port tool capability contains a foreign descriptor"
        )
    refs = tuple(item.descriptor_ref for item in normalized)
    if refs != tuple(sorted(set(refs))):
        raise ToolRegistryError(
            "Task-port tool capability descriptors must be sorted and unique"
        )
    return {
        "kind": "workbench.task-port-tool-capability.v1",
        "task_port_ref": task_port_ref,
        "management_registry_sha256": management_registry_sha256,
        "descriptors": [
            {
                "descriptor_ref": descriptor.descriptor_ref,
                "descriptor_sha256": descriptor.descriptor_sha256,
                "source_kind": descriptor.origin.source_kind.value,
                "origin_ref": descriptor.origin.origin_ref,
                "origin_authority_ref": descriptor.origin.origin_authority_ref,
                "origin_sha256": descriptor.origin.origin_sha256,
                "execution_authority_ref": (
                    descriptor.origin.execution_authority_ref
                ),
            }
            for descriptor in normalized
        ],
    }


def task_port_tool_capability_sha256(
    *,
    task_port_ref: str,
    management_registry_sha256: str,
    descriptors: Sequence[UnifiedToolDescriptor],
) -> str:
    return canonical_sha256(
        task_port_tool_capability_material(
            task_port_ref=task_port_ref,
            management_registry_sha256=management_registry_sha256,
            descriptors=descriptors,
        )
    )


class ManagementToolRegistrySnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_REGISTRY_SCHEMA_VERSION
    registry_revision: int = Field(ge=1)
    descriptors: tuple[UnifiedToolDescriptor, ...] = Field(
        default=(), max_length=4_096
    )
    sealed_at_unix_ms: int = Field(ge=0)
    registry_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_registry(self, info: ValidationInfo) -> Self:
        refs = tuple(item.descriptor_ref for item in self.descriptors)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("registry descriptors must be sorted by unique ref")
        digests = tuple(item.descriptor_sha256 for item in self.descriptors)
        if len(set(digests)) != len(digests):
            raise ValueError("registry descriptor digests must be unique")
        _validate_atomic_research_pair_contract(refs, "management registry")
        unsigned = self.model_dump(mode="json", exclude={"registry_sha256"})
        set_or_check_digest(
            self, info, "registry_sha256", canonical_sha256(unsigned),
            "management tool registry digest does not match",
        )
        return self


class TaskToolEnvelopeRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_REGISTRY_SCHEMA_VERSION
    created_by_controller: RequiredTrue
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    management_registry_sha256: str = Field(pattern=SHA256_PATTERN)
    allowed_tool_refs: tuple[str, ...] = Field(default=(), max_length=2_048)
    allowed_capability_refs: tuple[str, ...] = Field(default=(), max_length=1_024)
    allowed_permission_refs: tuple[str, ...] = Field(default=(), max_length=1_024)
    policy_ref: str = Field(min_length=1, max_length=192)
    frozen_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_sets(self) -> Self:
        for values, label in (
            (self.allowed_tool_refs, "tool refs"),
            (self.allowed_capability_refs, "capability refs"),
            (self.allowed_permission_refs, "permission refs"),
        ):
            if tuple(sorted(set(values))) != values:
                raise ValueError(f"allowed {label} must be sorted and unique")
        return self


class TaskToolEnvelope(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_REGISTRY_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    management_registry_sha256: str = Field(pattern=SHA256_PATTERN)
    descriptors: tuple[UnifiedToolDescriptor, ...] = Field(
        default=(), max_length=2_048
    )
    allowed_capability_refs: tuple[str, ...] = Field(default=(), max_length=1_024)
    allowed_permission_refs: tuple[str, ...] = Field(default=(), max_length=1_024)
    policy_ref: str = Field(min_length=1, max_length=192)
    frozen_at_unix_ms: int = Field(ge=0)
    envelope_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_envelope(self, info: ValidationInfo) -> Self:
        refs = tuple(item.descriptor_ref for item in self.descriptors)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("task tool envelope descriptors must be sorted and unique")
        _validate_atomic_research_pair_contract(refs, "task tool envelope")
        capabilities = set(self.allowed_capability_refs)
        permissions = set(self.allowed_permission_refs)
        for descriptor in self.descriptors:
            if not set(descriptor.required_capability_refs) <= capabilities:
                raise ValueError("task tool envelope exceeds its capability subset")
            if not set(descriptor.security.permission_refs) <= permissions:
                raise ValueError("task tool envelope exceeds its permission subset")
            if descriptor.health.state in {
                ToolAvailabilityState.UNAVAILABLE,
                ToolAvailabilityState.DORMANT,
            }:
                raise ValueError("task tool envelope contains an unavailable tool")
        unsigned = self.model_dump(mode="json", exclude={"envelope_sha256"})
        set_or_check_digest(
            self, info, "envelope_sha256", canonical_sha256(unsigned),
            "task tool envelope digest does not match",
        )
        return self

    @property
    def descriptor_refs(self) -> tuple[str, ...]:
        return tuple(item.descriptor_ref for item in self.descriptors)

    def descriptor(self, descriptor_ref: str) -> UnifiedToolDescriptor | None:
        return next(
            (
                item
                for item in self.descriptors
                if item.descriptor_ref == descriptor_ref
            ),
            None,
        )


class StepToolDisclosure(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_REGISTRY_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    step_id: str = Field(min_length=1, max_length=192)
    envelope_sha256: str = Field(pattern=SHA256_PATTERN)
    disclosed_descriptors: tuple[UnifiedToolDescriptor, ...] = Field(
        default=(), max_length=1_024
    )
    disclosure_revision: int = Field(ge=1)
    policy_receipt_ref: str = Field(min_length=1, max_length=192)
    disclosed_at_unix_ms: int = Field(ge=0)
    disclosure_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_disclosure(self, info: ValidationInfo) -> Self:
        refs = tuple(item.descriptor_ref for item in self.disclosed_descriptors)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("disclosed descriptors must be sorted and unique")
        _validate_atomic_research_pair_contract(refs, "Step tool disclosure")
        unsigned = self.model_dump(mode="json", exclude={"disclosure_sha256"})
        set_or_check_digest(
            self, info, "disclosure_sha256", canonical_sha256(unsigned),
            "Step tool disclosure digest does not match",
        )
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        return create_with_digests(cls, digest_fields=("disclosure_sha256",), **values)

    @property
    def descriptor_refs(self) -> tuple[str, ...]:
        return tuple(item.descriptor_ref for item in self.disclosed_descriptors)


class UnifiedToolRegistry:
    """Management-only mutable registry followed by immutable task envelopes."""

    def __init__(self, *, clock: Callable[[], int] | None = None) -> None:
        self._clock = clock or (lambda: time.time_ns() // 1_000_000)
        self._descriptors: dict[str, UnifiedToolDescriptor] = {}
        self._snapshot: ManagementToolRegistrySnapshot | None = None
        self._revision = 0
        self._lock = threading.RLock()

    def register_management_descriptor(
        self, descriptor: UnifiedToolDescriptor
    ) -> None:
        with self._lock:
            if self._snapshot is not None:
                raise ToolRegistryFrozenError("management registry is already sealed")
            existing = self._descriptors.get(descriptor.descriptor_ref)
            if existing is not None:
                if existing == descriptor:
                    return
                raise ToolRegistryError("tool descriptor ref is already registered")
            if any(
                item.descriptor_sha256 == descriptor.descriptor_sha256
                for item in self._descriptors.values()
            ):
                raise ToolRegistryError("tool descriptor digest is already registered")
            self._descriptors[descriptor.descriptor_ref] = descriptor
            self._revision += 1

    def seal_management_registry(self) -> ManagementToolRegistrySnapshot:
        with self._lock:
            if self._snapshot is not None:
                return self._snapshot
            _require_atomic_research_pair(
                selected=frozenset(self._descriptors),
                available=frozenset(self._descriptors),
                partial_registry_is_error=True,
            )
            values: dict[str, Any] = {
                "schema_version": TOOL_REGISTRY_SCHEMA_VERSION,
                "registry_revision": max(1, self._revision),
                "descriptors": tuple(
                    self._descriptors[ref]
                    for ref in sorted(self._descriptors)
                ),
                "sealed_at_unix_ms": self._clock(),
            }
            self._snapshot = create_with_digests(
                ManagementToolRegistrySnapshot, digest_fields=("registry_sha256",),
                **values,
            )
            return self._snapshot

    @property
    def management_snapshot(self) -> ManagementToolRegistrySnapshot:
        with self._lock:
            if self._snapshot is None:
                raise ToolRegistryError("management registry is not sealed")
            return self._snapshot

    def freeze_task_envelope(
        self, request: TaskToolEnvelopeRequest
    ) -> TaskToolEnvelope:
        snapshot = self.management_snapshot
        if request.management_registry_sha256 != snapshot.registry_sha256:
            raise ToolEnvelopeViolation("task request names another registry snapshot")
        by_ref = {item.descriptor_ref: item for item in snapshot.descriptors}
        if any(ref not in by_ref for ref in request.allowed_tool_refs):
            raise ToolEnvelopeViolation("task requested an unregistered tool ref")
        _require_atomic_research_pair(
            selected=frozenset(request.allowed_tool_refs),
            available=frozenset(by_ref),
        )
        capabilities = set(request.allowed_capability_refs)
        permissions = set(request.allowed_permission_refs)
        descriptors = tuple(by_ref[ref] for ref in request.allowed_tool_refs)
        for descriptor in descriptors:
            if not set(descriptor.required_capability_refs) <= capabilities:
                raise ToolEnvelopeViolation(
                    "task tool requires a capability outside the frozen subset"
                )
            if not set(descriptor.security.permission_refs) <= permissions:
                raise ToolEnvelopeViolation(
                    "task tool requires a permission outside the frozen subset"
                )
            if descriptor.health.state in {
                ToolAvailabilityState.UNAVAILABLE,
                ToolAvailabilityState.DORMANT,
            }:
                raise ToolEnvelopeViolation("task tried to freeze an unhealthy tool")
        values = {
            "schema_version": TOOL_REGISTRY_SCHEMA_VERSION,
            "execution_id": request.execution_id,
            "generation": request.generation,
            "management_registry_sha256": snapshot.registry_sha256,
            "descriptors": descriptors,
            "allowed_capability_refs": request.allowed_capability_refs,
            "allowed_permission_refs": request.allowed_permission_refs,
            "policy_ref": request.policy_ref,
            "frozen_at_unix_ms": request.frozen_at_unix_ms,
        }
        return create_with_digests(
            TaskToolEnvelope, digest_fields=("envelope_sha256",), **values,
        )

    def disclose_step_tools(
        self,
        *,
        envelope: TaskToolEnvelope,
        step_id: str,
        descriptor_refs: tuple[str, ...],
        policy_receipt_ref: str,
        previous: StepToolDisclosure | None = None,
        disclosed_at_unix_ms: int | None = None,
    ) -> StepToolDisclosure:
        requested = tuple(sorted(set(descriptor_refs)))
        if requested != descriptor_refs:
            raise ToolEnvelopeViolation("Step disclosure refs must be sorted and unique")
        allowed = set(envelope.descriptor_refs)
        if not set(requested) <= allowed:
            raise ToolEnvelopeViolation(
                "Step disclosure cannot exceed the frozen task envelope"
            )
        _require_atomic_research_pair(
            selected=frozenset(requested),
            available=frozenset(allowed),
        )
        if previous is not None:
            if (
                previous.execution_id != envelope.execution_id
                or previous.generation != envelope.generation
                or previous.step_id != step_id
                or previous.envelope_sha256 != envelope.envelope_sha256
            ):
                raise ToolEnvelopeViolation("prior disclosure belongs to another Step")
            if not set(previous.descriptor_refs) <= set(requested):
                raise ToolEnvelopeViolation(
                    "progressive disclosure cannot silently revoke a prior reveal"
                )
            revision = previous.disclosure_revision + 1
        else:
            revision = 1
        by_ref = {item.descriptor_ref: item for item in envelope.descriptors}
        values = {
            "schema_version": TOOL_REGISTRY_SCHEMA_VERSION,
            "execution_id": envelope.execution_id,
            "generation": envelope.generation,
            "step_id": step_id,
            "envelope_sha256": envelope.envelope_sha256,
            "disclosed_descriptors": tuple(by_ref[ref] for ref in requested),
            "disclosure_revision": revision,
            "policy_receipt_ref": policy_receipt_ref,
            "disclosed_at_unix_ms": (
                self._clock()
                if disclosed_at_unix_ms is None
                else disclosed_at_unix_ms
            ),
        }
        disclosure = StepToolDisclosure.create(**values)
        object.__setattr__(envelope, "_runtime_current_disclosure", disclosure)
        return disclosure

    def accept_referenced_task_envelope(
        self,
        reference: object,
        encoded_catalog: bytes,
    ) -> TaskToolEnvelope:
        """Accept one persisted catalog, then fence it to this exact registry."""

        snapshot = self.management_snapshot
        if (
            getattr(reference, "management_registry_sha256", None)
            != snapshot.registry_sha256
        ):
            raise ToolEnvelopeViolation(
                "Task tool catalog reference names another registry snapshot"
            )
        try:
            envelope = TaskToolEnvelope.model_validate_json(encoded_catalog)
        except (TypeError, ValueError) as error:
            raise ToolEnvelopeViolation(
                "persisted Task tool catalog is not a valid frozen envelope"
            ) from error
        if canonical_json_bytes(envelope) != encoded_catalog:
            raise ToolEnvelopeViolation("persisted Task tool catalog is not canonical")
        descriptor_refs = tuple(getattr(reference, "descriptor_refs", ()))
        current_by_ref = {
            item.descriptor_ref: item for item in snapshot.descriptors
        }
        if (
            envelope.execution_id != getattr(reference, "execution_id", None)
            or envelope.generation != getattr(reference, "generation", None)
            or envelope.management_registry_sha256 != snapshot.registry_sha256
            or envelope.envelope_sha256
            != getattr(reference, "envelope_sha256", None)
            or envelope.descriptor_refs != descriptor_refs
            or envelope.allowed_capability_refs
            != tuple(getattr(reference, "allowed_capability_refs", ()))
            or envelope.allowed_permission_refs
            != tuple(getattr(reference, "allowed_permission_refs", ()))
            or envelope.policy_ref != getattr(reference, "policy_ref", None)
            or envelope.frozen_at_unix_ms
            != getattr(reference, "frozen_at_unix_ms", None)
            or any(
                current_by_ref.get(item.descriptor_ref) != item
                for item in envelope.descriptors
            )
        ):
            raise ToolEnvelopeViolation(
                "persisted Task tool catalog differs from its frozen reference"
            )
        return envelope

    @staticmethod
    def accept_referenced_step_disclosure(
        *,
        envelope: TaskToolEnvelope,
        reference: object,
    ) -> StepToolDisclosure:
        """Resolve a Step-local ref without copying its Task catalog descriptors."""

        descriptor_refs = tuple(getattr(reference, "descriptor_refs", ()))
        accepted = envelope.__dict__.get("_runtime_current_disclosure")
        if (
            type(accepted) is StepToolDisclosure
            and _is_runtime_accepted_contract(envelope)
            and _is_runtime_accepted_contract(accepted)
            and accepted.envelope_sha256 == envelope.envelope_sha256
            and accepted.descriptor_refs == descriptor_refs
            and all(
                getattr(accepted, field) == getattr(reference, field, None)
                for field in (
                    "execution_id", "generation", "step_id", "disclosure_revision",
                    "policy_receipt_ref", "disclosed_at_unix_ms", "disclosure_sha256",
                )
            )
        ):
            return accepted
        by_ref = {item.descriptor_ref: item for item in envelope.descriptors}
        if any(ref not in by_ref for ref in descriptor_refs):
            raise ToolEnvelopeViolation(
                "Step disclosure reference exceeds its frozen Task catalog"
            )
        values = {
            "schema_version": TOOL_REGISTRY_SCHEMA_VERSION,
            "execution_id": getattr(reference, "execution_id"),
            "generation": getattr(reference, "generation"),
            "step_id": getattr(reference, "step_id"),
            "envelope_sha256": envelope.envelope_sha256,
            "disclosed_descriptors": tuple(by_ref[ref] for ref in descriptor_refs),
            "disclosure_revision": getattr(reference, "disclosure_revision"),
            "policy_receipt_ref": getattr(reference, "policy_receipt_ref"),
            "disclosed_at_unix_ms": getattr(reference, "disclosed_at_unix_ms"),
        }
        try:
            disclosure = StepToolDisclosure(
                **values,
                disclosure_sha256=getattr(reference, "disclosure_sha256"),
            )
            object.__setattr__(envelope, "_runtime_current_disclosure", disclosure)
            return disclosure
        except (TypeError, ValueError) as error:
            raise ToolEnvelopeViolation(
                "Step disclosure reference does not reconstruct its frozen disclosure"
            ) from error

    @staticmethod
    def reject_runtime_install(*_args: Any, **_kwargs: Any) -> None:
        raise RuntimeToolMutationDenied(
            "tools and Skills can only be installed during management"
        )

    @staticmethod
    def reject_runtime_connect(*_args: Any, **_kwargs: Any) -> None:
        raise RuntimeToolMutationDenied(
            "MCP connections can only be configured during management"
        )


def _require_atomic_research_pair(
    *,
    selected: frozenset[str],
    available: frozenset[str],
    partial_registry_is_error: bool = False,
) -> None:
    present = available & _WEB_INITIAL_RESEARCH_PAIR
    if present and present != _WEB_INITIAL_RESEARCH_PAIR:
        error_type = ToolRegistryError if partial_registry_is_error else ToolEnvelopeViolation
        raise error_type("registry contains only half of the atomic research pair")
    if selected & _WEB_INITIAL_RESEARCH_PAIR and not _WEB_INITIAL_RESEARCH_PAIR <= selected:
        raise ToolEnvelopeViolation(
            "web tools must freeze and disclose as one atomic research pair"
        )


def _validate_atomic_research_pair_contract(
    descriptor_refs: tuple[str, ...],
    owner: str,
) -> None:
    selected = frozenset(descriptor_refs)
    if selected & _WEB_INITIAL_RESEARCH_PAIR and not (
        _WEB_INITIAL_RESEARCH_PAIR <= selected
    ):
        raise ValueError(f"{owner} contains only half of the atomic research pair")


__all__ = [
    "INITIAL_WEB_RESEARCH_DESCRIPTOR_REFS",
    "ManagementToolRegistrySnapshot",
    "RuntimeToolMutationDenied",
    "StepToolDisclosure",
    "TaskToolEnvelope",
    "TaskToolEnvelopeRequest",
    "ToolEnvelopeViolation",
    "ToolRegistryError",
    "ToolRegistryFrozenError",
    "UnifiedToolRegistry",
    "controller_step_disclosure_refs",
    "task_port_tool_capability_material",
    "task_port_tool_capability_sha256",
]
