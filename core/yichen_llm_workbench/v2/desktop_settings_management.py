from __future__ import annotations

from typing import Annotated, Literal, TypeAlias

from pydantic import Field, field_validator

from ..contracts import WebSearchBackend, WebSearchSafeSearch, WebSearchTimeRange
from .config import StrictConfigModel
from .web_management import (
    FrozenWebManagementSnapshot,
    WebManagementAuthority,
    WebPolicySettings,
)


DESKTOP_MANAGED_CATALOG_SNAPSHOT_OPERATION = "llm.management.catalog.snapshot"
DESKTOP_WEB_SNAPSHOT_OPERATION = "llm.management.web.snapshot"
DESKTOP_WEB_APPLY_OPERATION = "llm.management.web.apply"


class DesktopManagedCatalogSnapshotRequest(StrictConfigModel):
    schema_version: Literal["2.0"]
    operation: Literal["llm.management.catalog.snapshot"]


class DesktopWebManagementSnapshotRequest(StrictConfigModel):
    schema_version: Literal["1.0"]
    operation: Literal["llm.management.web.snapshot"]


class DesktopWebPolicyMutation(StrictConfigModel):
    mutation_kind: Literal["replace_policy"] = "replace_policy"
    backend: WebSearchBackend
    default_limit: int = Field(ge=1, le=20, strict=True)
    default_region: str = Field(min_length=2, max_length=17)
    default_safesearch: WebSearchSafeSearch
    default_time_range: WebSearchTimeRange | None = None
    request_timeout_seconds: float = Field(ge=2.0, le=60.0)

    @field_validator("backend", mode="before")
    @classmethod
    def validate_backend(cls, value: object) -> WebSearchBackend:
        return value if isinstance(value, WebSearchBackend) else WebSearchBackend(value)

    @field_validator("default_safesearch", mode="before")
    @classmethod
    def validate_safesearch(cls, value: object) -> WebSearchSafeSearch:
        return (
            value
            if isinstance(value, WebSearchSafeSearch)
            else WebSearchSafeSearch(value)
        )

    @field_validator("default_time_range", mode="before")
    @classmethod
    def validate_time_range(cls, value: object) -> WebSearchTimeRange | None:
        if value is None or isinstance(value, WebSearchTimeRange):
            return value
        return WebSearchTimeRange(value)

    @property
    def policy(self) -> WebPolicySettings:
        return WebPolicySettings(
            backend=self.backend,
            default_limit=self.default_limit,
            default_region=self.default_region,
            default_safesearch=self.default_safesearch,
            default_time_range=self.default_time_range,
            request_timeout_seconds=self.request_timeout_seconds,
        )


class DesktopWebCredentialSetMutation(StrictConfigModel):
    mutation_kind: Literal["set_credential"] = "set_credential"
    expected_credential_generation: int = Field(ge=0, strict=True)
    credential_value: str = Field(min_length=1, max_length=8_192, repr=False)

    @field_validator("credential_value")
    @classmethod
    def validate_credential(cls, value: str) -> str:
        if value != value.strip() or any(character.isspace() for character in value):
            raise ValueError("credential values cannot contain whitespace")
        return value


class DesktopWebCredentialClearMutation(StrictConfigModel):
    mutation_kind: Literal["clear_credential"] = "clear_credential"
    expected_credential_generation: int = Field(ge=0, strict=True)


DesktopWebManagementMutation: TypeAlias = Annotated[
    DesktopWebPolicyMutation
    | DesktopWebCredentialSetMutation
    | DesktopWebCredentialClearMutation,
    Field(discriminator="mutation_kind"),
]


class DesktopWebManagementApplyRequest(StrictConfigModel):
    schema_version: Literal["1.0"]
    operation: Literal["llm.management.web.apply"]
    expected_revision: int = Field(ge=1, strict=True)
    mutation: DesktopWebManagementMutation


def apply_web_management_mutation(
    authority: WebManagementAuthority,
    request: DesktopWebManagementApplyRequest,
) -> tuple[Literal["applied", "no-change"], FrozenWebManagementSnapshot]:
    before = authority.freeze_snapshot()
    if isinstance(request.mutation, DesktopWebPolicyMutation):
        after = authority.replace_policy(
            request.mutation.policy,
            expected_revision=request.expected_revision,
        )
    elif isinstance(request.mutation, DesktopWebCredentialSetMutation):
        after = authority.rotate_credential(
            request.mutation.credential_value,
            expected_revision=request.expected_revision,
            expected_generation=request.mutation.expected_credential_generation,
        )
    else:
        after = authority.clear_credential(
            expected_revision=request.expected_revision,
            expected_generation=request.mutation.expected_credential_generation,
        )
    return ("no-change" if after == before else "applied"), after


__all__ = [
    "DESKTOP_MANAGED_CATALOG_SNAPSHOT_OPERATION",
    "DESKTOP_WEB_APPLY_OPERATION",
    "DESKTOP_WEB_SNAPSHOT_OPERATION",
    "DesktopManagedCatalogSnapshotRequest",
    "DesktopWebManagementApplyRequest",
    "DesktopWebManagementSnapshotRequest",
    "apply_web_management_mutation",
]
