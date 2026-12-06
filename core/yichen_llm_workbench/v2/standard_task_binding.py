"""Passive producer evidence supplied only by the authenticated native adapter."""
from __future__ import annotations

from typing import Literal

from pydantic import Field, model_validator

from .contracts import WorkbenchV2Contract
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN


class StandardTaskCatalogBinding(WorkbenchV2Contract):
    generation: int = Field(ge=1)
    catalog_hash: str = Field(pattern=SHA256_PATTERN)


class StandardTaskProducerBinding(WorkbenchV2Contract):
    schema_version: Literal[1] = 1
    provider_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    type_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    type_version: int = Field(ge=1, le=65535)
    owner_adapter: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    principal_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    workspace_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    source_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    component_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    component_version: str = Field(min_length=1, max_length=64, pattern=REFERENCE_PATTERN)
    instance_id: str = Field(min_length=1, max_length=128, pattern=REFERENCE_PATTERN)
    catalog: StandardTaskCatalogBinding

    @model_validator(mode="after")
    def validate_producer(self):
        if (self.provider_id != self.component_id
                or not self.type_id.startswith(self.component_id + ".")):
            raise ValueError("task producer evidence does not match the declaring component")
        return self
