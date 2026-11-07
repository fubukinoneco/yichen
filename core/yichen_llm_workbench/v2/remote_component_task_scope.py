"""Finite private native member scope mapped into the original task grant.

The native caller has already checked member use, the current exact instance and
the declared tool slice. These values are not accepted from component tool args.
Provenance and catalog evidence remain passive; neither authenticates a caller.
"""
from __future__ import annotations

import hashlib
from typing import Literal

from pydantic import Field, field_validator, model_validator

from .contracts import OwnerRef, TaskOriginEnvelope, TaskOriginKind, WorkbenchV2Contract, canonical_sha256
from .identity_contracts import REFERENCE_PATTERN
from .remote_component_task_provenance import RemoteComponentTaskProvenance
from .standard_port_contracts import StandardTaskCallerGrant
from .standard_task_binding import StandardTaskProducerBinding


REMOTE_COMPONENT_TASK_PORT_NAME = "remote-component-task-registration"
REMOTE_COMPONENT_TASK_PORT_REF = "port:llm-workbench-remote-component-v2"


class RemoteComponentTaskScope(WorkbenchV2Contract):
    scope_kind: Literal["remote_component_member.v1"]
    person_id: str = Field(min_length=1, max_length=256)
    native_principal_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    workspace_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    member_workspace_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    member_id: str = Field(min_length=32, max_length=32, pattern=r"^[0-9a-f]{32}$")
    component_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    instance_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    producer_binding: StandardTaskProducerBinding

    @field_validator("person_id")
    @classmethod
    def bounded_host_person(cls, value: str) -> str:
        if len(value.encode("utf-8")) > 256 or any(ord(c) < 32 or ord(c) == 127 for c in value):
            raise ValueError("remote task Host person is invalid")
        return value

    @model_validator(mode="after")
    def original_native_binding(self):
        producer = self.producer_binding
        if (producer.principal_id != self.native_principal_id
                or producer.workspace_id != self.workspace_id
                or producer.source_id != self.workspace_id
                or producer.component_id != self.component_id
                or producer.instance_id != self.instance_id
                or producer.owner_adapter != "workbench.component.v2"):
            raise ValueError("remote task binding differs from its native Host source")
        if self.member_id == "0" * 32:
            raise ValueError("remote task requires an existing server member ID")
        return self


def remote_component_task_grant(scope: object, *, authentication_context_ref: str) -> StandardTaskCallerGrant:
    validated = RemoteComponentTaskScope.model_validate(scope, strict=False)
    # Preserve the original native component OwnerRef formula exactly.
    person = validated.person_id.encode("utf-8")
    owner_id = "person:" + hashlib.sha256(len(person).to_bytes(8, "big") + person).hexdigest()
    caller_ref = "caller:component:" + canonical_sha256({
        "kind": "remote-component-member-task-scope.v1",
        "source_id": validated.workspace_id,
        "workspace_id": validated.member_workspace_id,
        "member_id": validated.member_id,
        "component_id": validated.component_id,
    })
    return StandardTaskCallerGrant(
        origin=TaskOriginEnvelope(
            envelope_kind="trusted_task_origin", origin_kind=TaskOriginKind.COMPONENT,
            owner=OwnerRef(owner_namespace="desktop.component", owner_id=owner_id),
            caller_ref=caller_ref, authenticated=True,
            authentication_context_ref=authentication_context_ref,
            beichen_consultation_allowed=False,
        ),
        allowed_task_port_refs=(REMOTE_COMPONENT_TASK_PORT_REF,),
        producer_binding=validated.producer_binding,
        remote_provenance=RemoteComponentTaskProvenance(
            workspace_id=validated.member_workspace_id, member_id=validated.member_id,
            component_id=validated.component_id, originating_instance_id=validated.instance_id,
        ),
    )
