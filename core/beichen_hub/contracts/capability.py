from __future__ import annotations

from .protocol_continuation import ProtocolToolContinuation

import hashlib
import json
import re
from copy import deepcopy
from datetime import datetime
from enum import StrEnum
from pathlib import Path
from typing import Any, Literal

from pydantic import Field, field_validator, model_serializer, model_validator

from core.llm_core import ToolDefinition

from ..tool_failure_diagnostics import D3OmissionReason, MAX_D3_OMISSION_DETAILS
from .common import (
    ContractModel,
    ExecutionId,
    InvocationId,
    LogicalWorkThreadId,
    RunId,
    ToolCallId,
    ensure_json_serializable,
    ensure_utc,
    new_execution_id,
    utc_now,
)
from .content import AttachmentLocatorKind, AttachmentMediaType, AttachmentReference
from .event import ControlMode


BROWSER_CAPTURE_TOOL_ID: Literal["browser.service.browser_capture"] = "browser.service.browser_capture"
COMPUTER_USE_CAPTURE_TOOL_ID: Literal["yichen.computer_use.capture"] = "yichen.computer_use.capture"
COMPUTER_USE_ENTER_TOOL_ID = "yichen.computer_use.enter"
COMPUTER_USE_INPUT_ACTIONS = ("pointer_click", "pointer_move", "scroll", "text_input", "hotkey")
COMPUTER_USE_INPUT_TOOL_IDS = frozenset(f"yichen.computer_use.{action}" for action in COMPUTER_USE_INPUT_ACTIONS)
COMPUTER_USE_MUTATING_TOOL_IDS = COMPUTER_USE_INPUT_TOOL_IDS | {
    COMPUTER_USE_ENTER_TOOL_ID, "yichen.computer_use.request_access", "yichen.computer_use.stop",
}
COMPUTER_USE_VISIBLE_TOOL_IDS = COMPUTER_USE_MUTATING_TOOL_IDS | {
    COMPUTER_USE_CAPTURE_TOOL_ID, "yichen.computer_use.status",
}


def visible_computer_use_target(tool_name: str, arguments: dict[str, Any]) -> str | None:
    if tool_name != "yichen_invoke_tool" or not isinstance(call := arguments.get("call"), dict):
        return None
    target = call.get("tool_id")
    return target if isinstance(target, str) and target in COMPUTER_USE_VISIBLE_TOOL_IDS else None


LOCAL_DOCUMENT_CAPTURE_TOOL_ID: Literal["browser.document.capture"] = "browser.document.capture"
LOCAL_DOCUMENT_TOOL_IDS = frozenset({"browser.document.observe", "browser.document.act", LOCAL_DOCUMENT_CAPTURE_TOOL_ID})
RETIRED_VISION_CAPTURE_ATTACHMENT_MARKER = "yichen_vision_capture"
YichenCaptureToolId = Literal[
    "yichen.agent_control.page_capture",
    "yichen.computer_use.capture",
    "browser.service.browser_capture",
    "browser.document.capture",
]
YICHEN_CAPTURE_ATTACHMENT_MARKERS: dict[YichenCaptureToolId, str] = {
    "yichen.agent_control.page_capture": "yichen_page_capture",
    COMPUTER_USE_CAPTURE_TOOL_ID: "yichen_computer_use_capture",
    BROWSER_CAPTURE_TOOL_ID: "yichen_browser_service",
    LOCAL_DOCUMENT_CAPTURE_TOOL_ID: "yichen_local_document_capture",
}


def matches_yichen_capture_binding(
    tool_id: YichenCaptureToolId,
    capability_id: str | None,
    output: Any,
    attachment_count: int,
    tool_call_id: str,
) -> bool:
    return (
        tool_id in YICHEN_CAPTURE_ATTACHMENT_MARKERS
        and capability_id == "beichen.yichen.invoke_tool"
        and isinstance(output, dict)
        and output.get("status") == "succeeded"
        and output.get("tool_id") == tool_id
        and attachment_count == 1
        and (tool_id not in (BROWSER_CAPTURE_TOOL_ID, LOCAL_DOCUMENT_CAPTURE_TOOL_ID, COMPUTER_USE_CAPTURE_TOOL_ID)
             or output.get("call_id") == tool_call_id)
    )


_HARD_EFFECT_ACTION_REFS = frozenset(
    {
        "group.policy.manage",
        "group.membership.assign",
        "memory.privileged_maintain",
        "connector.manage",
        "restricted_data.access",
        "automation.manage",
        "workspace.write",
        "process.control",
        "external.publish",
        "thread.cross_control",
        "system.maintenance",
        "system.settings",
    }
)
MAX_TYPED_INVOCATION_SCHEMA_BYTES = 256 * 1024
_MAX_INVOCATION_TARGET_SCHEMA_BYTES = MAX_TYPED_INVOCATION_SCHEMA_BYTES
COMPLETE_CAPABILITY_DEFINITION_MAX_BYTES = 128 * 1024
TOOL_RESULT_INLINE_MAX_BYTES = 64 * 1024

# ``communication.proactive_send`` is deliberately not in this set: outbound
# messaging is owned by Beichen and never receives a group-level action ref.


def canonical_json_hash(value: Any) -> str:
    payload = json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(payload).hexdigest()


class CapabilitySideEffect(StrEnum):
    NONE = "none"
    READ = "read"
    WRITE = "write"
    PROCESS = "process"
    EXTERNAL = "external"
    ADMINISTRATIVE = "administrative"


class CapabilityFailurePolicy(StrEnum):
    CONTINUE = "continue"
    STOP = "stop"


class CapabilityExposureMode(StrEnum):
    """How a local capability may enter the model-facing behavior tree."""

    DISCOVERABLE = "discoverable"
    CONTEXTUAL = "contextual"
    RECEIPT_BOUND = "receipt_bound"
    PROTOCOL_ONLY = "protocol_only"
    INTERNAL = "internal"
    COMPAT_ALIAS = "compat_alias"
    UI_ONLY = "ui_only"
    DISABLED = "disabled"


class CapabilityAccessProfile(StrEnum):
    """Admission class; deliberately independent from discovery depth."""

    ORDINARY = "ordinary"
    SENSITIVE_READ = "sensitive_read"
    EFFECTFUL = "effectful"
    GOVERNED = "governed"
    REPAIR_ONLY = "repair_only"


class CapabilityTargetKind(StrEnum):
    TOOL = "tool"
    ABILITY_PROTOCOL = "ability_protocol"


class CapabilityInvocationTarget(ContractModel):
    """Frozen trusted-host target behind one generalized capability call."""

    tool_id: str = Field(min_length=3, max_length=128)
    definition_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    catalog_generation: int = Field(ge=0)
    catalog_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    input_schema: dict[str, Any]

    @field_validator("input_schema")
    @classmethod
    def validate_input_schema(cls, value: dict[str, Any]) -> dict[str, Any]:
        ensure_json_serializable(value, field_name="input_schema")
        if value.get("type") != "object":
            raise ValueError("invocation target must use an object input schema")
        if (
            len(
                json.dumps(
                    value,
                    ensure_ascii=False,
                    sort_keys=True,
                    separators=(",", ":"),
                ).encode("utf-8")
            )
            > _MAX_INVOCATION_TARGET_SCHEMA_BYTES
        ):
            raise ValueError("invocation target input schema exceeds its byte bound")
        return value


def typed_invocation_parameters(
    targets: tuple[CapabilityInvocationTarget, ...] | list[CapabilityInvocationTarget],
) -> dict[str, Any]:
    """Build a discriminated provider schema without decoupled ID/argument unions."""

    branches = [
        {
            "type": "object",
            "properties": {
                "tool_id": {"type": "string", "enum": [target.tool_id]},
                "arguments": target.input_schema,
            },
            "required": ["tool_id", "arguments"],
            "additionalProperties": False,
        }
        for target in targets
    ]
    return {
        "type": "object",
        "properties": {
            "call": {
                "anyOf": branches,
            }
        },
        "required": ["call"],
        "additionalProperties": False,
    }


class CapabilityInvocationProjection(ContractModel):
    """Exact provider tool projection frozen into a D3 invocation grant."""

    targets: tuple[CapabilityInvocationTarget, ...] = Field(min_length=1, max_length=8)
    provider_tool: ToolDefinition

    @model_validator(mode="after")
    def validate_projection(self) -> "CapabilityInvocationProjection":
        tool_ids = [target.tool_id for target in self.targets]
        if tool_ids != sorted(tool_ids) or len(tool_ids) != len(set(tool_ids)):
            raise ValueError("invocation targets must use unique tool_id order")
        catalogs = {
            (target.catalog_generation, target.catalog_hash) for target in self.targets
        }
        if len(catalogs) != 1:
            raise ValueError("invocation targets must share one host catalog")
        if self.provider_tool.parameters != typed_invocation_parameters(self.targets):
            raise ValueError("provider tool does not match its invocation targets")
        return self


class ProtocolVersionPin(ContractModel):
    """Immutable protocol content, separate from an adapter or registry generation."""

    ref_id: str = Field(min_length=1, max_length=256)
    version: str = Field(min_length=1, max_length=64)
    definition_hash: str = Field(pattern=r"^[0-9a-f]{64}$")

    @field_validator("ref_id", "version")
    @classmethod
    def exact_text(cls, value: str) -> str:
        if value != value.strip() or any(ord(char) < 32 for char in value):
            raise ValueError("Protocol pins require exact public identifiers")
        return value


class CapabilityProtocolInvocationTarget(ContractModel):
    """One disclosed protocol bound to its exact, scoped D2 authority."""

    protocol_id: str = Field(
        pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$", max_length=256
    )
    definition_receipt_id: str = Field(pattern=r"^capd2_[0-9a-f]{32}$")
    # Legacy grants remain readable, but an unpinned target cannot be promoted or run.
    protocol_pin: ProtocolVersionPin | None = None

    @model_validator(mode="after")
    def validate_protocol_pin(self) -> "CapabilityProtocolInvocationTarget":
        if self.protocol_pin is not None and self.protocol_pin.ref_id != self.protocol_id:
            raise ValueError("the protocol target and content pin must identify the same protocol")
        return self


def protocol_invocation_parameters(
    input_schema: dict[str, Any],
    targets: tuple[CapabilityProtocolInvocationTarget, ...]
    | list[CapabilityProtocolInvocationTarget],
) -> dict[str, Any]:
    """Narrow the canonical adapter without inventing protocol input fields."""

    schema = deepcopy(input_schema)
    properties = schema.get("properties")
    if (
        schema.get("type") != "object"
        or not isinstance(properties, dict)
        or not isinstance(properties.get("protocol_id"), dict)
        or properties["protocol_id"].get("type") != "string"
        or "protocol_id" not in schema.get("required", [])
    ):
        raise ValueError("protocol invocation requires the canonical adapter schema")
    ids = [target.protocol_id for target in targets]
    allowed = properties["protocol_id"].get("enum")
    if isinstance(allowed, list) and any(protocol_id not in allowed for protocol_id in ids):
        raise ValueError("protocol projection cannot broaden its adapter enum")
    properties["protocol_id"]["enum"] = ids
    return schema


class CapabilityProtocolInvocationProjection(ContractModel):
    """Finite protocol targets frozen into one shared adapter's D3 grant."""

    protocol_targets: tuple[CapabilityProtocolInvocationTarget, ...] = Field(
        min_length=1, max_length=8
    )
    base_input_schema: dict[str, Any]
    provider_tool: ToolDefinition

    @model_validator(mode="after")
    def validate_projection(self) -> "CapabilityProtocolInvocationProjection":
        ids = [target.protocol_id for target in self.protocol_targets]
        receipt_ids = [target.definition_receipt_id for target in self.protocol_targets]
        if ids != sorted(ids) or len(ids) != len(set(ids)):
            raise ValueError("protocol targets must use unique protocol_id order")
        if len(receipt_ids) != len(set(receipt_ids)):
            raise ValueError("protocol targets must bind distinct D2 receipts")
        if self.provider_tool.parameters != protocol_invocation_parameters(
            self.base_input_schema, self.protocol_targets
        ):
            raise ValueError("provider tool does not match its protocol targets")
        return self


CapabilityGrantProjection = (
    CapabilityInvocationProjection | CapabilityProtocolInvocationProjection
)


def build_protocol_invocation_projection(
    *,
    definition: CapabilityDefinition,
    targets: tuple[CapabilityProtocolInvocationTarget, ...]
    | list[CapabilityProtocolInvocationTarget],
    schema_budget: int = MAX_TYPED_INVOCATION_SCHEMA_BYTES,
) -> CapabilityProtocolInvocationProjection | None:
    if any(target.protocol_pin is None for target in targets):
        return None
    provider_tool = definition.to_tool_definition().model_copy(
        update={
            "parameters": protocol_invocation_parameters(definition.input_schema, targets)
        }
    )
    if provider_tool_schema_bytes(provider_tool) > schema_budget:
        return None
    return CapabilityProtocolInvocationProjection(
        protocol_targets=tuple(targets),
        base_input_schema=deepcopy(definition.input_schema),
        provider_tool=provider_tool,
    )


def build_typed_invocation_projection(
    *,
    definition: CapabilityDefinition,
    targets: tuple[CapabilityInvocationTarget, ...] | list[CapabilityInvocationTarget],
    schema_budget: int = MAX_TYPED_INVOCATION_SCHEMA_BYTES,
) -> CapabilityInvocationProjection | None:
    """Use one typed provider shape and byte budget for disclosure and freezing."""

    provider_tool = definition.to_tool_definition().model_copy(
        update={"parameters": typed_invocation_parameters(targets)}
    )
    if provider_tool_schema_bytes(provider_tool) > schema_budget:
        return None
    return CapabilityInvocationProjection(
        targets=tuple(targets), provider_tool=provider_tool
    )


def provider_tool_schema_bytes(tool: ToolDefinition) -> int:
    return len(
        json.dumps(
            tool.model_dump(mode="json"),
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
    )


class CapabilityDisclosureLevel(StrEnum):
    D0 = "d0"
    D1 = "d1"
    D2 = "d2"
    D3 = "d3"


class CapabilityPackage(ContractModel):
    """A logical package node in the capability registry.

    Packages carry only identity and description: member tools and child
    packages are resolved on demand by ``beichen_explore_package``, so the
    default prompt exposure stays compact and supports multi-level trees.
    """

    package_id: str = Field(
        min_length=1,
        max_length=128,
        pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$",
    )
    display_name: str = Field(min_length=1, max_length=128)
    description: str = Field(min_length=1, max_length=2048)
    parent_package_id: str | None = Field(default=None, max_length=128)


class CapabilityDirectoryTool(ContractModel):
    """One display placement of a stable ordinary-tool identity, not a tool definition."""

    capability_id: str = Field(pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$")
    package_id: str | None = Field(default=None, max_length=128)
    behavior_path: tuple[str, ...] = Field(default=(), max_length=17)

    @field_validator("behavior_path")
    @classmethod
    def validate_directory_path(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        cleaned = tuple(item.strip() for item in value)
        if any(not item or len(item) > 128 for item in cleaned):
            raise ValueError("Directory path segments must be 1-128 characters")
        return cleaned


class CapabilityDirectorySnapshot(ContractModel):
    revision: int = Field(ge=0)
    directory_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    packages: list[CapabilityPackage] = Field(default_factory=list, max_length=1024)
    tools: list[CapabilityDirectoryTool] = Field(default_factory=list, max_length=4096)

    def filtered(self, capabilities: list["CapabilityDefinition"]) -> "CapabilityDirectorySnapshot":
        eligible = {
            item.capability_id for item in capabilities
            if item.enabled and item.llm_callable and not item.foundational
            and item.exposure_mode == CapabilityExposureMode.DISCOVERABLE
        }
        tools = [item for item in self.tools if item.capability_id in eligible]
        by_id = {item.package_id: item for item in self.packages}
        used: set[str] = set()
        for tool in tools:
            cursor = tool.package_id
            while cursor is not None and cursor not in used:
                used.add(cursor)
                cursor = by_id[cursor].parent_package_id
        return self.create(revision=self.revision, packages=[item for item in self.packages if item.package_id in used],
                           tools=tools)

    @classmethod
    def create(cls, *, revision: int, packages: list[CapabilityPackage],
               tools: list[CapabilityDirectoryTool]) -> "CapabilityDirectorySnapshot":
        return cls(revision=revision, packages=packages, tools=tools, directory_hash=canonical_json_hash({
            "revision": revision, "packages": [item.model_dump(mode="json") for item in packages],
            "tools": [item.model_dump(mode="json") for item in tools],
        }))

    @model_validator(mode="after")
    def validate_directory(self) -> "CapabilityDirectorySnapshot":
        by_id = {item.package_id: item for item in self.packages}
        if len(by_id) != len(self.packages) or len({item.capability_id for item in self.tools}) != len(self.tools):
            raise ValueError("Directory package and tool references must be unique")
        for package in self.packages:
            seen: set[str] = set()
            cursor: str | None = package.package_id
            while cursor is not None:
                if cursor not in by_id or cursor in seen or len(seen) >= 16:
                    raise ValueError("Directory parents must be known, acyclic and bounded")
                seen.add(cursor)
                cursor = by_id[cursor].parent_package_id
        if any(item.package_id is not None and item.package_id not in by_id for item in self.tools):
            raise ValueError("Directory tool package is unknown")
        expected = canonical_json_hash({
            "revision": self.revision, "packages": [item.model_dump(mode="json") for item in self.packages],
            "tools": [item.model_dump(mode="json") for item in self.tools],
        })
        if expected != self.directory_hash:
            raise ValueError("Directory projection hash differs from its references")
        return self


class CapabilityDefinition(ContractModel):
    capability_id: str = Field(pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$")
    llm_name: str = Field(
        min_length=1,
        max_length=64,
        pattern=r"^[A-Za-z_][A-Za-z0-9_-]*$",
    )
    description: str = Field(min_length=1, max_length=4096)
    package_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=128,
    )
    exposure_mode: CapabilityExposureMode = CapabilityExposureMode.DISCOVERABLE
    access_profile: CapabilityAccessProfile = CapabilityAccessProfile.ORDINARY
    behavior_path: tuple[str, ...] = ()
    canonical_action_ref: str | None = Field(
        default=None,
        min_length=3,
        max_length=128,
        pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$",
    )
    prerequisite_kind: str | None = Field(default=None, min_length=1, max_length=64)
    input_schema: dict[str, Any] = Field(
        default_factory=lambda: {
            "type": "object",
            "properties": {},
            "additionalProperties": False,
        }
    )
    output_schema: dict[str, Any] | None = None
    strict: bool = True
    enabled: bool = True
    llm_callable: bool = True
    foundational: bool = False
    side_effect: CapabilitySideEffect = CapabilitySideEffect.NONE
    failure_policy: CapabilityFailurePolicy = CapabilityFailurePolicy.CONTINUE
    timeout_seconds: float | None = Field(default=None, gt=0)
    allowed_control_modes: tuple[ControlMode, ...] = (
        ControlMode.WORKSPACE,
        ControlMode.PROJECT,
    )

    @field_validator("input_schema", "output_schema")
    @classmethod
    def validate_schema_payload(
        cls,
        value: dict[str, Any] | None,
        info: Any,
    ) -> dict[str, Any] | None:
        if value is None:
            return None
        ensure_json_serializable(value, field_name=info.field_name)
        if value.get("type") != "object":
            raise ValueError(f"{info.field_name} must use an object schema")
        return value

    @field_validator("allowed_control_modes")
    @classmethod
    def validate_allowed_control_modes(
        cls,
        value: tuple[ControlMode, ...],
    ) -> tuple[ControlMode, ...]:
        if not value:
            raise ValueError("allowed_control_modes cannot be empty")
        if len(value) != len(set(value)):
            raise ValueError("allowed_control_modes cannot contain duplicates")
        order = {
            ControlMode.WORKSPACE: 0,
            ControlMode.PROJECT: 1,
            ControlMode.FULL_SYSTEM: 2,
        }
        return tuple(sorted(value, key=order.__getitem__))

    @field_validator("behavior_path")
    @classmethod
    def validate_behavior_path(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        cleaned = tuple(item.strip() for item in value)
        if len(cleaned) > 4:
            raise ValueError("behavior_path cannot exceed L1-L4")
        if any(not item or len(item) > 128 for item in cleaned):
            raise ValueError("behavior_path segments must be 1-128 characters")
        return cleaned

    @model_validator(mode="after")
    def validate_exposure_contract(self) -> "CapabilityDefinition":
        hidden = {
            CapabilityExposureMode.INTERNAL,
            CapabilityExposureMode.PROTOCOL_ONLY,
            CapabilityExposureMode.UI_ONLY,
            CapabilityExposureMode.DISABLED,
        }
        if self.exposure_mode == CapabilityExposureMode.COMPAT_ALIAS:
            if self.canonical_action_ref is None:
                raise ValueError("compat alias requires canonical_action_ref")
            if self.behavior_path:
                raise ValueError("compat alias cannot own a behavior_path")
        elif (
            self.canonical_action_ref is not None
            and self.canonical_action_ref not in _HARD_EFFECT_ACTION_REFS
        ):
            raise ValueError(
                "ordinary canonical_action_ref must name a hard-effect action"
            )
        if self.exposure_mode in hidden and self.behavior_path:
            raise ValueError("hidden capability cannot own a behavior_path")
        if self.exposure_mode in hidden | {CapabilityExposureMode.COMPAT_ALIAS}:
            if self.foundational:
                raise ValueError("hidden capability cannot be foundational")
        if (
            self.foundational
            and self.exposure_mode != CapabilityExposureMode.DISCOVERABLE
        ):
            raise ValueError("foundational capability must be discoverable")
        if self.exposure_mode == CapabilityExposureMode.DISABLED and (
            self.enabled or self.llm_callable
        ):
            raise ValueError("disabled capability cannot be enabled or LLM-callable")
        if self.exposure_mode == CapabilityExposureMode.RECEIPT_BOUND:
            if self.prerequisite_kind is None:
                raise ValueError("receipt-bound capability requires prerequisite_kind")
        elif self.prerequisite_kind is not None:
            raise ValueError(
                "prerequisite_kind is valid only for receipt-bound capabilities"
            )
        return self

    @property
    def definition_hash(self) -> str:
        return canonical_json_hash(self.model_dump(mode="json"))

    def to_tool_definition(self) -> ToolDefinition:
        return ToolDefinition(
            name=self.llm_name,
            description=self.description,
            parameters=self.input_schema,
            strict=self.strict,
        )


class CapabilityCatalogSnapshot(ContractModel):
    generation: int = Field(ge=0)
    catalog_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    provider_tools_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    work_mode_id: int = Field(ge=1)
    control_mode: ControlMode
    capabilities: list[CapabilityDefinition] = Field(default_factory=list)
    tools: list[ToolDefinition] = Field(default_factory=list)
    provider_capability_ids: list[str] = Field(default_factory=list)
    packages: list[CapabilityPackage] = Field(default_factory=list)
    disclosure_directory: CapabilityDirectorySnapshot | None = None
    # Explanation only. Neither the execution catalog hash nor the schema hash
    # uses these observations; the original provider and grant checks still apply.
    d3_omissions: dict[str, D3OmissionReason] = Field(
        default_factory=dict, max_length=MAX_D3_OMISSION_DETAILS,
    )
    created_at: datetime = Field(default_factory=utc_now)

    @model_serializer(mode="wrap")
    def serialize_optional_d3_omissions(self, handler: Any) -> dict[str, Any]:
        value = handler(self)
        if not self.d3_omissions:
            value.pop("d3_omissions", None)
        return value

    @field_validator("created_at")
    @classmethod
    def validate_created_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_catalog(self) -> "CapabilityCatalogSnapshot":
        ids = [item.capability_id for item in self.capabilities]
        names = [item.llm_name for item in self.capabilities]
        if ids != sorted(ids):
            raise ValueError("capability catalog must use capability_id order")
        if len(ids) != len(set(ids)):
            raise ValueError("capability catalog contains duplicate IDs")
        if len(names) != len(set(names)):
            raise ValueError("capability catalog contains duplicate LLM names")
        provider_ids = self.provider_capability_ids
        if provider_ids != sorted(provider_ids):
            raise ValueError("provider capability IDs must use capability_id order")
        if len(provider_ids) != len(set(provider_ids)):
            raise ValueError("provider capability IDs contain duplicates")
        by_id = {item.capability_id: item for item in self.capabilities}
        if any(item not in by_id for item in provider_ids):
            raise ValueError("provider capability IDs must belong to this catalog")
        provider_names = [by_id[item].llm_name for item in provider_ids]
        if [tool.name for tool in self.tools] != provider_names:
            raise ValueError("tool definitions must match provider capability IDs")
        if any(
            len(capability_id) > 128 or capability_id not in by_id
            or capability_id in provider_ids or by_id[capability_id].foundational
            or not by_id[capability_id].enabled or not by_id[capability_id].llm_callable
            or (
                by_id[capability_id].exposure_mode not in {
                    CapabilityExposureMode.DISCOVERABLE,
                    CapabilityExposureMode.CONTEXTUAL,
                    CapabilityExposureMode.RECEIPT_BOUND,
                }
                and capability_id != "beichen.sequence.run_protocol"
            )
            for capability_id in self.d3_omissions
        ):
            raise ValueError("D3 omission details must belong to unprovided catalog capabilities")
        package_ids = [item.package_id for item in self.packages]
        if package_ids != sorted(package_ids):
            raise ValueError("capability packages must use package_id order")
        if len(package_ids) != len(set(package_ids)):
            raise ValueError("capability packages contain duplicate IDs")
        declared = set(package_ids)
        for package in self.packages:
            if (
                package.parent_package_id is not None
                and package.parent_package_id not in declared
            ):
                raise ValueError("capability package parent is unknown")
        if self.disclosure_directory is not None:
            eligible = {item.capability_id for item in self.capabilities
                        if item.enabled and item.llm_callable and not item.foundational
                        and item.exposure_mode == CapabilityExposureMode.DISCOVERABLE}
            if any(item.capability_id not in eligible for item in self.disclosure_directory.tools):
                raise ValueError("disclosure references must belong to visible ordinary catalog tools")
        return self

    @property
    def disclosure_packages(self) -> list[CapabilityPackage]:
        return self.disclosure_directory.packages if self.disclosure_directory is not None else self.packages

    @property
    def disclosure_capabilities(self) -> list[CapabilityDefinition]:
        if self.disclosure_directory is None:
            return self.capabilities
        by_id = {item.capability_id: item for item in self.capabilities}
        # D0 and non-directory projections retain their established placement/order.
        unplaced = [item for item in self.capabilities
                    if item.foundational or item.exposure_mode != CapabilityExposureMode.DISCOVERABLE]
        return [*unplaced, *[by_id[item.capability_id] for item in self.disclosure_directory.tools
                            if item.capability_id in by_id]]

    def disclosure_package_id(self, definition: CapabilityDefinition) -> str | None:
        if self.disclosure_directory is not None:
            placement = next((item for item in self.disclosure_directory.tools
                              if item.capability_id == definition.capability_id), None)
            if placement is not None:
                return placement.package_id
        return definition.package_id

    def disclosure_behavior_path(self, definition: CapabilityDefinition) -> tuple[str, ...]:
        if self.disclosure_directory is not None:
            placement = next((item for item in self.disclosure_directory.tools
                              if item.capability_id == definition.capability_id), None)
            if placement is not None:
                return placement.behavior_path
        return definition.behavior_path

    @classmethod
    def create(
        cls,
        *,
        generation: int,
        work_mode_id: int,
        control_mode: ControlMode,
        capabilities: list[CapabilityDefinition],
        packages: list[CapabilityPackage] | None = None,
        provider_capability_ids: list[str] | tuple[str, ...] | None = None,
        disclosure_directory: CapabilityDirectorySnapshot | None = None,
        d3_omissions: dict[str, D3OmissionReason] | None = None,
    ) -> "CapabilityCatalogSnapshot":
        ordered = sorted(
            capabilities,
            key=lambda item: item.capability_id,
        )
        available_ids = {item.capability_id for item in ordered}
        selected_ids = sorted(
            available_ids
            if provider_capability_ids is None
            else set(provider_capability_ids)
        )
        if any(item not in available_ids for item in selected_ids):
            raise ValueError("provider capability IDs must belong to capabilities")
        by_id = {item.capability_id: item for item in ordered}
        tools = [by_id[item].to_tool_definition() for item in selected_ids]
        ordered_packages = sorted(
            packages or [],
            key=lambda item: item.package_id,
        )
        return cls(
            generation=generation,
            catalog_hash=cls.calculate_hash(
                generation=generation,
                work_mode_id=work_mode_id,
                control_mode=control_mode,
                capabilities=ordered,
                packages=ordered_packages,
            ),
            provider_tools_hash=cls.calculate_provider_tools_hash(
                provider_capability_ids=selected_ids,
                tools=tools,
            ),
            work_mode_id=work_mode_id,
            control_mode=control_mode,
            capabilities=ordered,
            tools=tools,
            provider_capability_ids=selected_ids,
            packages=ordered_packages,
            # Display organization is deliberately outside execution catalog authority.
            disclosure_directory=(disclosure_directory.filtered(ordered)
                                  if disclosure_directory is not None else None),
            d3_omissions=d3_omissions or {},
        )

    def with_provider_tool_projection(
        self,
        *,
        capability_id: str,
        tool: ToolDefinition,
    ) -> "CapabilityCatalogSnapshot":
        """Replace one provider projection without changing catalog authority."""

        if capability_id not in self.provider_capability_ids:
            raise ValueError("projected capability is not provider-visible")
        by_id = {item.capability_id: item for item in self.capabilities}
        definition = by_id[capability_id]
        if tool.name != definition.llm_name:
            raise ValueError("projected tool name does not match capability")
        by_name = {item.name: item for item in self.tools}
        by_name[tool.name] = tool
        tools = [by_name[by_id[item].llm_name] for item in self.provider_capability_ids]
        return self.model_copy(
            update={
                "tools": tools,
                "provider_tools_hash": self.calculate_provider_tools_hash(
                    provider_capability_ids=self.provider_capability_ids,
                    tools=tools,
                ),
            }
        )

    @staticmethod
    def calculate_hash(
        *,
        generation: int,
        work_mode_id: int,
        control_mode: ControlMode,
        capabilities: list[CapabilityDefinition],
        packages: list[CapabilityPackage],
    ) -> str:
        return canonical_json_hash(
            {
                "generation": generation,
                "work_mode_id": work_mode_id,
                "control_mode": control_mode.value,
                "capabilities": [item.model_dump(mode="json") for item in capabilities],
                "packages": [item.model_dump(mode="json") for item in packages],
            }
        )

    @staticmethod
    def calculate_provider_tools_hash(
        *,
        provider_capability_ids: list[str],
        tools: list[ToolDefinition],
    ) -> str:
        return canonical_json_hash(
            {
                "provider_capability_ids": provider_capability_ids,
                "tools": [item.model_dump(mode="json") for item in tools],
            }
        )


class CapabilityBehaviorCard(ContractModel):
    """Bounded D1 projection. It intentionally contains no JSON Schema."""

    target_kind: CapabilityTargetKind
    target_id: str = Field(min_length=3, max_length=128)
    display_name: str = Field(min_length=1, max_length=128)
    description: str = Field(min_length=1, max_length=512)
    behavior_path: tuple[str, ...] = ()
    side_effect: CapabilitySideEffect
    availability: str = Field(default="available", pattern=r"^(available|stale)$")
    definition_hash: str = Field(pattern=r"^[0-9a-f]{64}$")


class CapabilityDefinitionReceipt(ContractModel):
    """D2 receipt binding one target to the requesting context."""

    receipt_id: str = Field(pattern=r"^capd2_[0-9a-f]{32}$")
    target_kind: CapabilityTargetKind
    target_id: str = Field(min_length=3, max_length=128)
    llm_name: str | None = Field(default=None, min_length=1, max_length=64)
    definition_hash: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    invocation_target: CapabilityInvocationTarget | None = None
    protocol_pin: ProtocolVersionPin | None = None
    catalog_generation: int = Field(ge=0)
    catalog_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    work_mode_id: int = Field(ge=1)
    control_mode: ControlMode
    origin_run_id: RunId
    origin_invocation_id: InvocationId
    logical_work_thread_id: LogicalWorkThreadId | None = None
    logical_work_thread_generation: int | None = Field(default=None, ge=1)
    issued_at: datetime = Field(default_factory=utc_now)
    expires_at: datetime

    @field_validator("issued_at", "expires_at")
    @classmethod
    def validate_receipt_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_receipt(self) -> "CapabilityDefinitionReceipt":
        if (self.logical_work_thread_id is None) != (
            self.logical_work_thread_generation is None
        ):
            raise ValueError("logical work thread receipt binding is incomplete")
        if self.expires_at <= self.issued_at:
            raise ValueError("definition receipt must expire after issuance")
        if self.target_kind == CapabilityTargetKind.TOOL:
            if self.llm_name is None:
                raise ValueError("tool definition receipt requires llm_name")
            if self.definition_hash is None:
                raise ValueError("tool definition receipt requires definition_hash")
        if (
            self.invocation_target is not None
            and self.target_kind != CapabilityTargetKind.TOOL
        ):
            raise ValueError("only tool receipts can carry an invocation target")
        if self.protocol_pin is not None and (
            self.target_kind != CapabilityTargetKind.ABILITY_PROTOCOL
            or self.protocol_pin.ref_id != self.target_id
        ):
            raise ValueError("only a matching ability receipt can carry a protocol content pin")
        if (
            self.target_kind == CapabilityTargetKind.ABILITY_PROTOCOL
            and self.llm_name is not None
        ):
            raise ValueError("ability protocol receipt cannot carry llm_name")
        if (
            self.target_kind == CapabilityTargetKind.ABILITY_PROTOCOL
            and self.definition_hash is not None
        ):
            raise ValueError("ability protocol receipt cannot carry definition_hash")
        return self


class CapabilityInvocationGrant(ContractModel):
    """D3 provider-schema grant with bounded uses inside one invocation."""

    grant_id: str = Field(pattern=r"^capd3_[0-9a-f]{32}$")
    definition_receipt_id: str = Field(pattern=r"^capd2_[0-9a-f]{32}$")
    capability_id: str = Field(pattern=r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$")
    llm_name: str = Field(min_length=1, max_length=64)
    definition_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    invocation_projection: CapabilityGrantProjection | None = None
    catalog_generation: int = Field(ge=0)
    catalog_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    work_mode_id: int = Field(ge=1)
    control_mode: ControlMode
    run_id: RunId
    invocation_id: InvocationId
    logical_work_thread_id: LogicalWorkThreadId | None = None
    logical_work_thread_generation: int | None = Field(default=None, ge=1)
    provider_id: str = Field(min_length=1, max_length=128)
    model_id: str = Field(min_length=1, max_length=256)
    model_generation: int = Field(ge=0)
    configuration_revision: int = Field(ge=0)
    issued_at: datetime = Field(default_factory=utc_now)
    expires_at: datetime
    max_uses: int = Field(default=1, ge=1, le=16)
    used_count: int = Field(default=0, ge=0)

    @field_validator("issued_at", "expires_at")
    @classmethod
    def validate_grant_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_grant(self) -> "CapabilityInvocationGrant":
        if (self.logical_work_thread_id is None) != (
            self.logical_work_thread_generation is None
        ):
            raise ValueError("logical work thread grant binding is incomplete")
        if self.expires_at <= self.issued_at:
            raise ValueError("invocation grant must expire after issuance")
        if self.used_count > self.max_uses:
            raise ValueError("invocation grant use count exceeds its bound")
        if (
            self.invocation_projection is not None
            and self.invocation_projection.provider_tool.name != self.llm_name
        ):
            raise ValueError("invocation projection tool name does not match grant")
        if isinstance(self.invocation_projection, CapabilityProtocolInvocationProjection):
            if self.capability_id != "beichen.sequence.run_protocol":
                raise ValueError("protocol projection requires its canonical adapter")
            if self.definition_receipt_id not in {
                target.definition_receipt_id
                for target in self.invocation_projection.protocol_targets
            }:
                raise ValueError("protocol grant must bind one of its disclosed receipts")
        return self


class CapabilityPolicyOutcome(StrEnum):
    ALLOW = "allow"
    DENY = "deny"
    REQUIRE_CONFIRMATION = "require_confirmation"


TERMINAL_HOST_CAPABILITY = "engineering.terminal.run"
TERMINAL_SANDBOX_CAPABILITY = "engineering.terminal.run_sandboxed"
TERMINAL_CAPABILITIES = frozenset({TERMINAL_HOST_CAPABILITY, TERMINAL_SANDBOX_CAPABILITY})
HOST_COMMAND_CAPABILITIES = frozenset({"engineering.command.run", "engineering.test.run"})


class HostCommandPlan(ContractModel):
    """Host-resolved Windows process plan; the model cannot supply the executable."""

    execution: Literal["unsandboxed", "sandboxed"] = "unsandboxed"
    profile: str = Field(min_length=1)
    cwd: str = Field(min_length=1)
    argv: tuple[tuple[str, ...], ...] = Field(min_length=1)
    stop_on_failure: bool
    runtime_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    approval_scope: Literal["same_terminal_idle_300_seconds"] | None = None
    sandbox_access: Literal["read", "write"] | None = None

    @property
    def digest(self) -> str:
        return canonical_json_hash(self.model_dump(mode="json", exclude_none=True))


class CapabilityPolicyDecision(ContractModel):
    outcome: CapabilityPolicyOutcome
    code: str | None = None
    message: str | None = None
    confirmation_subject: str | None = None
    host_command_plan: HostCommandPlan | None = None

    @model_validator(mode="after")
    def validate_decision(self) -> "CapabilityPolicyDecision":
        if self.outcome == CapabilityPolicyOutcome.ALLOW:
            if any(
                value is not None
                for value in (
                    self.code,
                    self.message,
                    self.confirmation_subject,
                )
            ):
                raise ValueError("allow decision cannot include denial details")
        elif not self.code or not self.message:
            raise ValueError("non-allow decision requires code and message")
        if (
            self.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
            and not self.confirmation_subject
        ):
            raise ValueError("confirmation decision requires confirmation_subject")
        if (
            self.outcome != CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
            and (self.confirmation_subject is not None or self.host_command_plan is not None)
        ):
            raise ValueError("confirmation details are valid only for confirmation")
        return self


class ToolExecutionStatus(StrEnum):
    SUCCEEDED = "succeeded"
    FAILED = "failed"
    DENIED = "denied"
    CONFIRMATION_REQUIRED = "confirmation_required"
    TIMED_OUT = "timed_out"
    CANCELLED = "cancelled"
    SKIPPED = "skipped"
    UNCERTAIN = "uncertain"


class ToolExecutionRequest(ContractModel):
    execution_id: ExecutionId = Field(default_factory=new_execution_id)
    run_id: RunId
    invocation_id: InvocationId
    tool_call_id: ToolCallId
    provider_call_id: str | None = None
    item_index: int = Field(ge=0)
    capability_id: str | None = None
    llm_name: str = Field(min_length=1)
    side_effect: CapabilitySideEffect | None = None
    arguments: dict[str, Any] = Field(default_factory=dict)
    arguments_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    catalog_generation: int = Field(ge=0)
    catalog_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    runtime_generation: int = Field(default=0, ge=0)

    def is_host_command(self) -> bool:
        # Includes private terminal plans that share native approval plumbing,
        # but not the native host process launcher.
        return (self.capability_id in TERMINAL_CAPABILITIES
                or (self.capability_id in HOST_COMMAND_CAPABILITIES and self.arguments.get("execution") == "unsandboxed"))

    @field_validator("arguments")
    @classmethod
    def validate_arguments(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="arguments")

    def idempotency_fingerprint(self) -> str:
        return canonical_json_hash(
            {
                "capability_id": self.capability_id,
                "llm_name": self.llm_name,
                "side_effect": (
                    self.side_effect.value if self.side_effect is not None else None
                ),
                "arguments_hash": self.arguments_hash,
                "catalog_generation": self.catalog_generation,
                "catalog_hash": self.catalog_hash,
            }
        )


FRAME_ATTACHMENT_CAPABILITY = "beichen.multimedia.extract_frames"
HISTORY_ATTACHMENT_CAPABILITY = "beichen.history.read_attachment"
NOTE_PAGE_CAPABILITY = "beichen.notes.read_page"
NOTE_PAGE_IMAGE_DIGEST = "note_page_sha256"
HISTORY_ORIGINAL_PROVIDER = "beichen.history.original"
HISTORY_ORIGINAL_DIGEST = "history_original_sha256"
TOOL_MODEL_ATTACHMENT_MARKER = "beichen_tool_model_attachment"
MAX_TOOL_MODEL_ATTACHMENTS = 8
MAX_TOOL_MODEL_ATTACHMENT_BYTES = 16 * 1024 * 1024
MAX_TOOL_MODEL_BATCH_BYTES = 32 * 1024 * 1024


class ToolModelAttachment(ContractModel):
    """One host-authorized image for the current model continuation."""

    attachment: AttachmentReference
    description: str = Field(min_length=1, max_length=256)
    expires_at_unix_ms: int = Field(strict=True, gt=0)

    @model_validator(mode="after")
    def validate_image(self) -> "ToolModelAttachment":
        attachment = self.attachment
        locator = attachment.locators[0]
        history = locator.kind == AttachmentLocatorKind.PROVIDER and locator.provider == HISTORY_ORIGINAL_PROVIDER
        if (
            attachment.media_type != AttachmentMediaType.IMAGE
            or not 0 < (attachment.size_bytes or 0) <= MAX_TOOL_MODEL_ATTACHMENT_BYTES
            or len(attachment.locators) != 1
            or not locator.temporary
            or (history and (attachment.mime_type not in {"image/png", "image/jpeg"}
                             or re.fullmatch(r"[0-9a-f]{64}", str(attachment.metadata.get(HISTORY_ORIGINAL_DIGEST, ""))) is None
                             or re.fullmatch(r"(?:evt|resp)_[0-9a-f]{32}", locator.value) is None))
            or (not history and (attachment.mime_type != "image/png"
                                 or locator.kind != AttachmentLocatorKind.LOCAL_PATH
                                 or not Path(locator.value).is_absolute()))
        ):
            raise ValueError("model attachments require a bounded, admitted image source")
        return self


def validate_tool_model_attachments(attachments: tuple[ToolModelAttachment, ...]) -> None:
    if (
        not isinstance(attachments, tuple)
        or len(attachments) > MAX_TOOL_MODEL_ATTACHMENTS
        or any(not isinstance(item, ToolModelAttachment) for item in attachments)
        or len({item.attachment.attachment_id for item in attachments}) != len(attachments)
        or sum(item.attachment.size_bytes or 0 for item in attachments) > MAX_TOOL_MODEL_BATCH_BYTES
    ):
        raise ValueError("model attachment batch exceeds its limits or repeats an image")


def can_supply_model_attachments(
    capability_id: str | None, output: Any, attachments: tuple[ToolModelAttachment, ...],
) -> bool:
    if not isinstance(output, dict):
        return False
    if capability_id == HISTORY_ATTACHMENT_CAPABILITY and len(attachments) == 1:
        original = attachments[0].attachment
        locator = original.locators[0]
        return (locator.provider == HISTORY_ORIGINAL_PROVIDER and output.get("status") == "selected_original"
                and output.get("source_id") == locator.value and output.get("attachment_id") == original.attachment_id)
    if capability_id == NOTE_PAGE_CAPABILITY and len(attachments) == 1:
        page = attachments[0].attachment
        digest = output.get("sha256")
        return (page.locators[0].kind == AttachmentLocatorKind.LOCAL_PATH and page.mime_type == "image/png"
                and output.get("status") == "page_rendered" and output.get("attachment_id") == page.attachment_id
                and output.get("size_bytes") == page.size_bytes and isinstance(digest, str)
                and re.fullmatch(r"[0-9a-f]{64}", digest) is not None
                and digest == page.metadata.get(NOTE_PAGE_IMAGE_DIGEST))
    return (
        capability_id == FRAME_ATTACHMENT_CAPABILITY
        and output.get("status") in ("ready", "partial")
        and isinstance(output.get("frames"), list)
        and len(output["frames"]) == len(attachments)
        and all(item.attachment.locators[0].kind == AttachmentLocatorKind.LOCAL_PATH for item in attachments)
    )


class ToolExecutionResult(ContractModel):
    execution_id: ExecutionId
    run_id: RunId
    invocation_id: InvocationId
    tool_call_id: ToolCallId
    provider_call_id: str | None = None
    item_index: int = Field(ge=0)
    capability_id: str | None = None
    llm_name: str = Field(min_length=1)
    status: ToolExecutionStatus
    output: Any = None
    response_attachments: list[AttachmentReference] = Field(default_factory=list)
    model_attachments: tuple[ToolModelAttachment, ...] = Field(
        default_factory=tuple, max_length=MAX_TOOL_MODEL_ATTACHMENTS
    )
    # Assigned by the trusted host gateway handler, never inferred from tool JSON.
    capture_tool_id: YichenCaptureToolId | None = None
    protocol_continuation: ProtocolToolContinuation | None = None
    error_code: str | None = None
    error_message: str | None = None
    confirmation_subject: str | None = None
    terminal_response_text: str | None = Field(default=None, max_length=2_048)
    result_bytes: int | None = Field(default=None, ge=0)
    catalog_generation: int = Field(ge=0)
    catalog_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    started_at: datetime
    finished_at: datetime

    @model_validator(mode="before")
    @classmethod
    def retire_legacy_vision_delivery(cls, value: Any) -> Any:
        if isinstance(value, dict) and value.get("capture_tool_id") == "yichen.vision_control.capture":
            # Decode the old execution receipt as audit data only; never redeliver its image.
            return {**value, "capture_tool_id": None, "response_attachments": []}
        return value

    @field_validator("started_at", "finished_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("output")
    @classmethod
    def validate_output(cls, value: Any) -> Any:
        return ensure_json_serializable(value, field_name="output")

    @model_serializer(mode="wrap")
    def serialize_optional_model_attachments(self, handler: Any) -> dict[str, Any]:
        value = handler(self)
        if not self.model_attachments:
            value.pop("model_attachments", None)
        return value

    @model_validator(mode="after")
    def validate_result(self) -> "ToolExecutionResult":
        if self.finished_at < self.started_at:
            raise ValueError("finished_at cannot be earlier than started_at")
        if self.status == ToolExecutionStatus.SUCCEEDED:
            if self.error_code or self.error_message:
                raise ValueError("successful result cannot include an error")
        elif not self.error_code or not self.error_message:
            raise ValueError("non-success result requires an error")
        if self.model_attachments:
            validate_tool_model_attachments(self.model_attachments)
            if (
                self.status != ToolExecutionStatus.SUCCEEDED
                or self.response_attachments
                or not can_supply_model_attachments(self.capability_id, self.output, self.model_attachments)
            ):
                raise ValueError("model attachments require a successful trusted frame result")
        if self.protocol_continuation is not None and (
            self.status != ToolExecutionStatus.SUCCEEDED
            or self.protocol_continuation.run_id != self.run_id
            or not isinstance(self.output, dict)
            or self.output.get("status") != "awaiting_child"
            or self.output.get("protocol_invocation_id")
            != self.protocol_continuation.protocol_invocation_id
            or "output" in self.output
        ):
            raise ValueError("protocol continuation requires an actual admission, not a business result")
        if self.capture_tool_id is not None and (
            self.status != ToolExecutionStatus.SUCCEEDED
            or not matches_yichen_capture_binding(
                self.capture_tool_id, self.capability_id, self.output,
                len(self.response_attachments), self.tool_call_id,
            )
        ):
            raise ValueError("capture tool binding requires one successful host capture")
        if self.terminal_response_text is not None:
            if (
                self.status != ToolExecutionStatus.SUCCEEDED
                or self.terminal_response_text != self.terminal_response_text.strip()
                or not self.terminal_response_text
                or any(
                    ord(character) < 32 and character not in "\n\t"
                    for character in self.terminal_response_text
                )
            ):
                raise ValueError(
                    "terminal_response_text requires one successful bounded result"
                )
        if (
            self.status == ToolExecutionStatus.CONFIRMATION_REQUIRED
            and not self.confirmation_subject
        ):
            raise ValueError("confirmation result requires confirmation_subject")
        if (
            self.status != ToolExecutionStatus.CONFIRMATION_REQUIRED
            and self.confirmation_subject is not None
        ):
            raise ValueError("confirmation_subject is valid only for confirmation")
        return self


class ToolExecutionBatchResult(ContractModel):
    results: list[ToolExecutionResult] = Field(default_factory=list)
    stopped: bool = False
    stop_code: str | None = None

    @model_validator(mode="after")
    def validate_stop(self) -> "ToolExecutionBatchResult":
        if self.stopped != (self.stop_code is not None):
            raise ValueError("stopped and stop_code must be set together")
        return self
