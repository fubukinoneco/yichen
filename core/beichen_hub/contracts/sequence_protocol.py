from __future__ import annotations

import hashlib
import json
from datetime import datetime
from enum import StrEnum
from typing import Any
from pydantic import Field, field_validator, model_validator

from .capability import CapabilityDefinition
from .common import (
    ContractModel,
    InvocationId,
    ensure_json_serializable,
    ensure_utc,
    utc_now,
)
from .content import AttachmentReference


def sequence_canonical_hash(value: Any) -> str:
    payload = json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


class ProtocolDisclosure(StrEnum):
    CORE = "core"
    ON_REQUEST = "on_request"


class ProtocolNodeType(StrEnum):
    TOOL = "tool"
    MCP = "mcp"
    SKILL = "skill"
    SCRIPT = "script"
    PROTOCOL = "protocol"
    LLM_STEP = "llm_step"
    CONDITION = "condition"
    FRONTEND = "frontend"
    MEMORY = "memory"
    OUTPUT = "output"
    POLICY = "policy"


class ProtocolInterfaceKind(StrEnum):
    TOOL = "tool"
    MCP = "mcp"
    SKILL = "skill"
    SCRIPT = "script"
    FRONTEND = "frontend"
    MEMORY = "memory"


INTERFACE_NODE_KINDS = {
    ProtocolNodeType.TOOL: ProtocolInterfaceKind.TOOL,
    ProtocolNodeType.MCP: ProtocolInterfaceKind.MCP,
    ProtocolNodeType.SKILL: ProtocolInterfaceKind.SKILL,
    ProtocolNodeType.SCRIPT: ProtocolInterfaceKind.SCRIPT,
    ProtocolNodeType.FRONTEND: ProtocolInterfaceKind.FRONTEND,
    ProtocolNodeType.MEMORY: ProtocolInterfaceKind.MEMORY,
}


class ProtocolInterfaceRef(ContractModel):
    kind: ProtocolInterfaceKind
    ref_id: str = Field(min_length=1, max_length=512)
    display_name: str | None = Field(default=None, max_length=128)
    registry_hint: str | None = Field(default=None, max_length=128)

    @field_validator("ref_id", "display_name", "registry_hint")
    @classmethod
    def validate_non_blank(
        cls,
        value: str | None,
    ) -> str | None:
        if value is not None and not value.strip():
            raise ValueError("text fields cannot be blank")
        return value


class ProtocolInterfaceCard(ContractModel):
    kind: ProtocolInterfaceKind
    ref_id: str = Field(min_length=1, max_length=512)
    display_name: str = Field(min_length=1, max_length=128)
    description: str = Field(default="", max_length=4096)
    disclosure: ProtocolDisclosure = ProtocolDisclosure.ON_REQUEST
    source: str = Field(default="", max_length=128)
    version: str | None = Field(default=None, max_length=64)
    input_schema: dict[str, Any] | None = None
    output_schema: dict[str, Any] | None = None
    permission_scope: str | None = Field(default=None, max_length=256)
    frontend_fields: dict[str, Any] = Field(default_factory=dict)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator(
        "ref_id",
        "display_name",
        "description",
        "source",
        "version",
        "permission_scope",
    )
    @classmethod
    def validate_text(cls, value: str | None) -> str | None:
        if value is not None and value != value.strip():
            raise ValueError("interface card text fields cannot contain edge spaces")
        if value == "":
            return value
        if value is not None and not value.strip():
            raise ValueError("interface card text fields cannot be blank")
        return value

    @field_validator(
        "input_schema",
        "output_schema",
        "frontend_fields",
        "metadata",
    )
    @classmethod
    def validate_json_payload(
        cls,
        value: dict[str, Any] | None,
        info: Any,
    ) -> dict[str, Any] | None:
        if value is None:
            return None
        return ensure_json_serializable(value, field_name=info.field_name)

    @classmethod
    def from_capability(
        cls,
        definition: CapabilityDefinition,
        *,
        disclosure: ProtocolDisclosure = ProtocolDisclosure.CORE,
        source: str = "capability_registry",
    ) -> "ProtocolInterfaceCard":
        return cls(
            kind=ProtocolInterfaceKind.TOOL,
            ref_id=definition.capability_id,
            display_name=definition.llm_name,
            description=definition.description,
            disclosure=disclosure,
            source=source,
            input_schema=definition.input_schema,
            output_schema=definition.output_schema,
            permission_scope=",".join(
                mode.value for mode in definition.allowed_control_modes
            ),
            metadata={
                "llm_name": definition.llm_name,
                "side_effect": definition.side_effect.value,
                "foundational": definition.foundational,
                "timeout_seconds": definition.timeout_seconds,
            },
        )

    def ref(self) -> ProtocolInterfaceRef:
        return ProtocolInterfaceRef(
            kind=self.kind,
            ref_id=self.ref_id,
            display_name=self.display_name,
            registry_hint=self.source or None,
        )


class ProtocolInterfaceCatalogSnapshot(ContractModel):
    generation: int = Field(ge=0)
    catalog_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    interfaces: list[ProtocolInterfaceCard] = Field(default_factory=list)
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at")
    @classmethod
    def validate_created_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_catalog(self) -> "ProtocolInterfaceCatalogSnapshot":
        keys = [(item.kind.value, item.ref_id) for item in self.interfaces]
        if keys != sorted(keys):
            raise ValueError("interface catalog must use kind/ref_id order")
        if len(keys) != len(set(keys)):
            raise ValueError("interface catalog contains duplicate refs")
        return self

    @classmethod
    def create(
        cls,
        *,
        generation: int,
        interfaces: list[ProtocolInterfaceCard],
    ) -> "ProtocolInterfaceCatalogSnapshot":
        ordered = sorted(
            interfaces,
            key=lambda item: (item.kind.value, item.ref_id),
        )
        return cls(
            generation=generation,
            catalog_hash=cls.calculate_hash(
                generation=generation,
                interfaces=ordered,
            ),
            interfaces=ordered,
        )

    @staticmethod
    def calculate_hash(
        *,
        generation: int,
        interfaces: list[ProtocolInterfaceCard],
    ) -> str:
        return sequence_canonical_hash(
            {
                "generation": generation,
                "interfaces": [
                    item.model_dump(mode="json")
                    for item in interfaces
                ],
            }
        )

    def contains(self, ref: ProtocolInterfaceRef) -> bool:
        return any(
            item.kind == ref.kind and item.ref_id == ref.ref_id
            for item in self.interfaces
        )

    def by_kind(
        self,
        kind: ProtocolInterfaceKind,
    ) -> list[ProtocolInterfaceCard]:
        return [item for item in self.interfaces if item.kind == kind]


class ProtocolNode(ContractModel):
    node_id: str = Field(
        pattern=r"^[a-z][a-z0-9_]*(?:[.-][a-z0-9_]+)*$",
        max_length=128,
    )
    node_type: ProtocolNodeType
    title: str = Field(min_length=1, max_length=128)
    description: str = Field(default="", max_length=2048)
    interface_ref: ProtocolInterfaceRef | None = None
    instruction: str | None = Field(default=None, max_length=8192)
    frontend_fields: dict[str, Any] = Field(default_factory=dict)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("frontend_fields", "metadata")
    @classmethod
    def validate_json_object(
        cls,
        value: dict[str, Any],
        info: Any,
    ) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name=info.field_name)

    @model_validator(mode="after")
    def validate_interface_ref(self) -> "ProtocolNode":
        expected = INTERFACE_NODE_KINDS.get(self.node_type)
        if expected is None:
            if self.interface_ref is not None:
                raise ValueError(
                    "non-interface nodes cannot include interface_ref"
                )
            return self
        if self.interface_ref is None:
            raise ValueError("interface nodes require interface_ref")
        if self.interface_ref.kind != expected:
            raise ValueError("interface_ref kind does not match node_type")
        return self


class ProtocolBinding(ContractModel):
    from_node: str = Field(min_length=1, max_length=128)
    to_node: str = Field(min_length=1, max_length=128)
    label: str | None = Field(default=None, max_length=128)
    condition: str | None = Field(default=None, max_length=2048)
    is_default: bool = False

    @field_validator("from_node", "to_node", "label", "condition")
    @classmethod
    def validate_non_blank(
        cls,
        value: str | None,
    ) -> str | None:
        if value is not None and not value.strip():
            raise ValueError("binding text fields cannot be blank")
        return value


class ProtocolRuntimeStatus(StrEnum):
    COMPLETED = "completed"
    AWAITING_CHILD = "awaiting_child"
    BLOCKED = "blocked"
    FAILED = "failed"
    UNCERTAIN = "uncertain"
    CANCELLED_PARTIAL = "cancelled_partial"


class ProtocolRuntimeStepOutcome(StrEnum):
    VISITED = "visited"
    COMPLETED = "completed"
    BLOCKED = "blocked"
    FAILED = "failed"
    GUARD_REJECTED = "guard_rejected"
    UNCERTAIN = "uncertain"
    AWAITING_CHILD = "awaiting_child"


class ProtocolReferenceIssue(ContractModel):
    issue_code: str = Field(min_length=1, max_length=128)
    message: str = Field(min_length=1, max_length=2048)
    node_id: str | None = Field(default=None, max_length=128)
    kind: ProtocolInterfaceKind | None = None
    ref_id: str | None = Field(default=None, max_length=512)


class ProtocolReferenceCheckResult(ContractModel):
    valid: bool
    issues: list[ProtocolReferenceIssue] = Field(default_factory=list)

    @model_validator(mode="after")
    def validate_result(self) -> "ProtocolReferenceCheckResult":
        if self.valid and self.issues:
            raise ValueError("valid reference checks cannot contain issues")
        if not self.valid and not self.issues:
            raise ValueError("invalid reference checks require issues")
        return self

    @classmethod
    def ok(cls) -> "ProtocolReferenceCheckResult":
        return cls(valid=True, issues=[])


class AbilityProtocolSummary(ContractModel):
    protocol_id: str
    protocol_name: str
    version: str
    description: str
    disclosure: ProtocolDisclosure
    group_id: str | None = None
    entry_node: str
    node_count: int = Field(ge=0)
    interface_refs: list[ProtocolInterfaceRef] = Field(default_factory=list)
    allow_normal_users: bool = False
    tags: list[str] = Field(default_factory=list)


class AbilityProtocol(ContractModel):
    protocol_id: str = Field(
        pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$",
        max_length=256,
    )
    protocol_name: str = Field(min_length=1, max_length=128)
    version: str = Field(
        default="0.1.0",
        min_length=1,
        max_length=64,
    )
    description: str = Field(min_length=1, max_length=4096)
    disclosure: ProtocolDisclosure = ProtocolDisclosure.ON_REQUEST
    group_id: str | None = Field(default=None, max_length=128)
    entry_node: str = Field(min_length=1, max_length=128)
    nodes: list[ProtocolNode] = Field(default_factory=list)
    bindings: list[ProtocolBinding] = Field(default_factory=list)
    allowed_node_types: tuple[ProtocolNodeType, ...] = tuple(
        ProtocolNodeType
    )
    when_to_use: str = Field(default="", max_length=4096)
    when_not_to_use: str = Field(default="", max_length=4096)
    output_contract: str = Field(default="", max_length=4096)
    repair_notes: str = Field(default="", max_length=8192)
    allow_normal_users: bool = False
    frontend_fields: dict[str, Any] = Field(default_factory=dict)
    metadata: dict[str, Any] = Field(default_factory=dict)
    tags: list[str] = Field(default_factory=list)

    @field_validator("frontend_fields", "metadata")
    @classmethod
    def validate_json_object(
        cls,
        value: dict[str, Any],
        info: Any,
    ) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name=info.field_name)

    @field_validator("allowed_node_types")
    @classmethod
    def validate_allowed_node_types(
        cls,
        value: tuple[ProtocolNodeType, ...],
    ) -> tuple[ProtocolNodeType, ...]:
        if not value:
            raise ValueError("allowed_node_types cannot be empty")
        if len(value) != len(set(value)):
            raise ValueError("allowed_node_types cannot contain duplicates")
        order = {item: index for index, item in enumerate(ProtocolNodeType)}
        return tuple(sorted(value, key=order.__getitem__))

    @field_validator("tags")
    @classmethod
    def validate_tags(cls, value: list[str]) -> list[str]:
        if any(not item.strip() for item in value):
            raise ValueError("tags cannot be blank")
        return sorted(set(value))

    @model_validator(mode="after")
    def validate_graph(self) -> "AbilityProtocol":
        node_ids = [node.node_id for node in self.nodes]
        if len(node_ids) != len(set(node_ids)):
            raise ValueError("protocol node IDs must be unique")
        known = set(node_ids)
        if self.entry_node not in known:
            raise ValueError("entry_node must reference a protocol node")
        allowed = set(self.allowed_node_types)
        if any(node.node_type not in allowed for node in self.nodes):
            raise ValueError("protocol includes a disallowed node type")
        for binding in self.bindings:
            if binding.from_node not in known or binding.to_node not in known:
                raise ValueError("bindings must reference known nodes")
        return self

    def interface_refs(self) -> list[ProtocolInterfaceRef]:
        refs: list[ProtocolInterfaceRef] = []
        seen: set[tuple[str, str]] = set()
        for node in self.nodes:
            ref = node.interface_ref
            if ref is None:
                continue
            key = (ref.kind.value, ref.ref_id)
            if key in seen:
                continue
            refs.append(ref)
            seen.add(key)
        return refs

    def summary(self) -> AbilityProtocolSummary:
        return AbilityProtocolSummary(
            protocol_id=self.protocol_id,
            protocol_name=self.protocol_name,
            version=self.version,
            description=self.description,
            disclosure=self.disclosure,
            group_id=self.group_id,
            entry_node=self.entry_node,
            node_count=len(self.nodes),
            interface_refs=self.interface_refs(),
            allow_normal_users=self.allow_normal_users,
            tags=self.tags,
        )


class ProtocolRuntimeGuardConfig(ContractModel):
    max_steps: int = Field(default=64, ge=1, le=4096)
    max_node_visits: int = Field(default=4, ge=1, le=256)
    timeout_seconds: float = Field(default=300.0, gt=0, le=86400)


class ProtocolRuntimeGuardState(ContractModel):
    started_at: datetime = Field(default_factory=utc_now)
    step_count: int = Field(default=0, ge=0)
    node_visits: dict[str, int] = Field(default_factory=dict)

    @field_validator("started_at")
    @classmethod
    def validate_started_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("node_visits")
    @classmethod
    def validate_node_visits(cls, value: dict[str, int]) -> dict[str, int]:
        if any(not key.strip() for key in value):
            raise ValueError("node visit keys cannot be blank")
        if any(count < 0 for count in value.values()):
            raise ValueError("node visit counts cannot be negative")
        return dict(sorted(value.items()))


class ProtocolGuardDecision(ContractModel):
    allowed: bool
    reason_code: str = Field(min_length=1, max_length=128)
    message: str = Field(min_length=1, max_length=2048)
    state: ProtocolRuntimeGuardState


class ProtocolRuntimeStep(ContractModel):
    step_index: int = Field(ge=0)
    node_id: str = Field(min_length=1, max_length=128)
    node_type: ProtocolNodeType
    title: str = Field(min_length=1, max_length=128)
    outcome: ProtocolRuntimeStepOutcome
    reason_code: str = Field(min_length=1, max_length=128)
    message: str = Field(min_length=1, max_length=65536)
    next_node_ids: list[str] = Field(default_factory=list)
    interface_ref: ProtocolInterfaceRef | None = None
    child_receipt: dict[str, Any] | None = None
    recorded_at: datetime = Field(default_factory=utc_now)

    @field_validator("child_receipt")
    @classmethod
    def validate_child_receipt(
        cls,
        value: dict[str, Any] | None,
    ) -> dict[str, Any] | None:
        if value is None:
            return None
        return ensure_json_serializable(value, field_name="child_receipt")

    @field_validator("next_node_ids")
    @classmethod
    def validate_next_node_ids(cls, value: list[str]) -> list[str]:
        if any(not item.strip() for item in value):
            raise ValueError("next_node_ids cannot contain blank values")
        return value

    @field_validator("recorded_at")
    @classmethod
    def validate_recorded_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ProtocolRuntimeResult(ContractModel):
    protocol_id: str = Field(min_length=1, max_length=256)
    protocol_name: str = Field(min_length=1, max_length=128)
    status: ProtocolRuntimeStatus
    reason_code: str = Field(min_length=1, max_length=128)
    message: str = Field(min_length=1, max_length=2048)
    steps: list[ProtocolRuntimeStep] = Field(default_factory=list)
    guard_state: ProtocolRuntimeGuardState
    blocked_node_id: str | None = Field(default=None, max_length=128)
    completed_node_id: str | None = Field(default=None, max_length=128)
    response_attachments: list[AttachmentReference] = Field(default_factory=list)
    invocation_id: InvocationId | None = None
    protocol_version: str | None = Field(default=None, max_length=64)
    caller_binding: dict[str, Any] = Field(default_factory=dict)
    node_receipts: list[dict[str, Any]] = Field(default_factory=list)
    recovery_status: str = Field(default="not_required", max_length=64)
    output: dict[str, Any] = Field(default_factory=dict)

    @field_validator("caller_binding", "node_receipts", "output")
    @classmethod
    def validate_runtime_metadata(cls, value: Any, info: Any) -> Any:
        return ensure_json_serializable(value, field_name=info.field_name)

    @model_validator(mode="after")
    def validate_runtime_result(self) -> "ProtocolRuntimeResult":
        if self.status == ProtocolRuntimeStatus.BLOCKED:
            if self.blocked_node_id is None:
                raise ValueError("blocked runtime results require blocked_node_id")
        if self.status in {
            ProtocolRuntimeStatus.UNCERTAIN,
            ProtocolRuntimeStatus.CANCELLED_PARTIAL,
            ProtocolRuntimeStatus.AWAITING_CHILD,
        }:
            if self.blocked_node_id is None:
                raise ValueError("non-final runtime results require blocked_node_id")
        if self.status == ProtocolRuntimeStatus.COMPLETED:
            if self.completed_node_id is None:
                raise ValueError(
                    "completed runtime results require completed_node_id"
                )
        return self


class ProtocolPackageFile(ContractModel):
    path: str = Field(min_length=1, max_length=512)
    content: str = Field(default="", max_length=262144)

    @field_validator("path")
    @classmethod
    def validate_path(cls, value: str) -> str:
        if value.startswith("/") or "\\" in value or ".." in value.split("/"):
            raise ValueError("protocol package paths must be relative POSIX paths")
        return value


class ProtocolPackageDraft(ContractModel):
    package_id: str = Field(min_length=1, max_length=256)
    protocol_id: str = Field(min_length=1, max_length=256)
    files: list[ProtocolPackageFile] = Field(min_length=1)
    package_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at")
    @classmethod
    def validate_created_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_package(self) -> "ProtocolPackageDraft":
        paths = [item.path for item in self.files]
        if paths != sorted(paths):
            raise ValueError("protocol package files must be path sorted")
        if len(paths) != len(set(paths)):
            raise ValueError("protocol package files must be unique")
        expected = sequence_canonical_hash(
            {
                "package_id": self.package_id,
                "protocol_id": self.protocol_id,
                "files": [
                    item.model_dump(mode="json")
                    for item in self.files
                ],
            }
        )
        if self.package_hash != expected:
            raise ValueError("protocol package hash does not match content")
        return self

    @classmethod
    def create(
        cls,
        *,
        package_id: str,
        protocol_id: str,
        files: list[ProtocolPackageFile],
    ) -> "ProtocolPackageDraft":
        ordered = sorted(files, key=lambda item: item.path)
        return cls(
            package_id=package_id,
            protocol_id=protocol_id,
            files=ordered,
            package_hash=sequence_canonical_hash(
                {
                    "package_id": package_id,
                    "protocol_id": protocol_id,
                    "files": [
                        item.model_dump(mode="json")
                        for item in ordered
                    ],
                }
            ),
        )


class AbilityGroup(ContractModel):
    group_id: str = Field(
        pattern=r"^[a-z][a-z0-9_]*(?:[.-][a-z0-9_]+)*$",
        max_length=128,
    )
    group_name: str = Field(min_length=1, max_length=128)
    description: str = Field(default="", max_length=2048)
    disclosure: ProtocolDisclosure = ProtocolDisclosure.ON_REQUEST
    protocol_ids: list[str] = Field(default_factory=list)
    frontend_fields: dict[str, Any] = Field(default_factory=dict)

    @field_validator("protocol_ids")
    @classmethod
    def validate_protocol_ids(cls, value: list[str]) -> list[str]:
        if len(value) != len(set(value)):
            raise ValueError("group protocol_ids cannot contain duplicates")
        return sorted(value)

    @field_validator("frontend_fields")
    @classmethod
    def validate_frontend_fields(
        cls,
        value: dict[str, Any],
    ) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="frontend_fields")


class AbilityProtocolCatalogSnapshot(ContractModel):
    generation: int = Field(ge=0)
    catalog_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    protocols: list[AbilityProtocolSummary] = Field(default_factory=list)
    groups: list[AbilityGroup] = Field(default_factory=list)
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at")
    @classmethod
    def validate_created_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_catalog(self) -> "AbilityProtocolCatalogSnapshot":
        protocol_ids = [item.protocol_id for item in self.protocols]
        group_ids = [item.group_id for item in self.groups]
        if protocol_ids != sorted(protocol_ids):
            raise ValueError("protocol catalog must use protocol_id order")
        if len(protocol_ids) != len(set(protocol_ids)):
            raise ValueError("protocol catalog contains duplicate IDs")
        if group_ids != sorted(group_ids):
            raise ValueError("protocol groups must use group_id order")
        if len(group_ids) != len(set(group_ids)):
            raise ValueError("protocol catalog contains duplicate groups")
        return self

    @classmethod
    def create(
        cls,
        *,
        generation: int,
        protocols: list[AbilityProtocolSummary],
        groups: list[AbilityGroup],
    ) -> "AbilityProtocolCatalogSnapshot":
        ordered_protocols = sorted(
            protocols,
            key=lambda item: item.protocol_id,
        )
        ordered_groups = sorted(groups, key=lambda item: item.group_id)
        return cls(
            generation=generation,
            catalog_hash=cls.calculate_hash(
                generation=generation,
                protocols=ordered_protocols,
                groups=ordered_groups,
            ),
            protocols=ordered_protocols,
            groups=ordered_groups,
        )

    @staticmethod
    def calculate_hash(
        *,
        generation: int,
        protocols: list[AbilityProtocolSummary],
        groups: list[AbilityGroup],
    ) -> str:
        return sequence_canonical_hash(
            {
                "generation": generation,
                "protocols": [
                    item.model_dump(mode="json") for item in protocols
                ],
                "groups": [
                    item.model_dump(mode="json") for item in groups
                ],
            }
        )
