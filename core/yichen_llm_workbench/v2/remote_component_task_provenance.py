"""Passive member provenance in the original Host-owned task admission record."""
from __future__ import annotations

from typing import Literal

from pydantic import Field, field_validator

from .contracts import WorkbenchV2Contract
from .identity_contracts import REFERENCE_PATTERN


class RemoteComponentTaskProvenance(WorkbenchV2Contract):
    schema_version: Literal[1] = 1
    kind: Literal["server_member_component"] = "server_member_component"
    workspace_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    member_id: str = Field(min_length=32, max_length=32, pattern=r"^[0-9a-f]{32}$")
    component_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    originating_instance_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)

    @field_validator("member_id")
    @classmethod
    def real_member_id(cls, value):
        if value == "0" * 32:
            raise ValueError("member ID must be the existing nonzero server member ID")
        return value
