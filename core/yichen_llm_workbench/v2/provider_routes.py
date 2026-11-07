from __future__ import annotations

import hmac
from collections.abc import Mapping
from typing import Any, Literal, Self

from pydantic import Field, JsonValue, SecretStr, model_validator

from ..contracts import (
    BEARER_REQUIRED_ADAPTERS,
    ChannelConfig,
    ModelSpec,
    Operation,
)
from .contracts import WorkbenchV2Contract, canonical_json_bytes, canonical_sha256
from .credential_store import CREDENTIAL_REF_PATTERN


MANAGED_PROVIDER_ROUTE_CATALOG_SCHEMA_VERSION: Literal["1.0"] = "1.0"
_MODEL_OPTION_REF_PREFIX = "model:managed."


class ManagedProviderRouteCatalogError(RuntimeError):
    pass


class ManagedProviderChannelDefinition(WorkbenchV2Contract):
    """One secret-free channel definition owned by the v2 management plane."""

    schema_version: Literal["1.0"] = MANAGED_PROVIDER_ROUTE_CATALOG_SCHEMA_VERSION
    channel_id: str = Field(min_length=1, max_length=128)
    provider_id: str = Field(min_length=1, max_length=128)
    adapter_id: str = Field(min_length=1, max_length=64)
    system_managed: bool
    enabled: bool
    native_web_search_enabled: bool
    base_url: str = Field(min_length=1, max_length=2048)
    auth_kind: Literal["none", "bearer"]
    max_concurrent: int = Field(ge=1, le=32)
    headers: dict[str, str]
    options: dict[str, JsonValue]
    models: tuple[ModelSpec, ...] = Field(min_length=1, max_length=128)
    credential_ref: str | None = Field(
        default=None,
        pattern=CREDENTIAL_REF_PATTERN,
    )
    credential_present: bool
    credential_generation: int = Field(ge=0)
    definition_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_definition(self) -> Self:
        credential_bound = self.auth_kind == "bearer"
        if credential_bound != (self.credential_ref is not None):
            raise ValueError(
                "managed bearer channels require one canonical credential reference"
            )
        if credential_bound:
            if self.credential_present != (self.credential_generation > 0):
                raise ValueError(
                    "managed credential presence and generation are inconsistent"
                )
        elif self.credential_present or self.credential_generation != 0:
            raise ValueError(
                "credentialless managed channels cannot carry credential state"
            )
        unsigned = self.model_dump(mode="json", exclude={"definition_sha256"})
        if canonical_sha256(unsigned) != self.definition_sha256:
            raise ValueError("managed channel definition digest conflicts")
        return self

    @classmethod
    def create(cls, **values: object) -> Self:
        material = {
            "schema_version": MANAGED_PROVIDER_ROUTE_CATALOG_SCHEMA_VERSION,
            **values,
        }
        digest_material = dict(material)
        models = digest_material.get("models")
        if isinstance(models, tuple):
            digest_material["models"] = [
                model.model_dump(mode="json")
                if isinstance(model, ModelSpec)
                else model
                for model in models
            ]
        return cls(
            **material,
            definition_sha256=canonical_sha256(digest_material),
        )

    def materialize_physical_channel(
        self,
        *,
        credential: SecretStr | None,
    ) -> ChannelConfig:
        """Resolve a short-lived physical channel without changing route identity."""

        secret = "" if credential is None else credential.get_secret_value()
        if self.auth_kind == "bearer":
            if (
                credential is None
                or not self.credential_present
                or not secret
            ):
                raise ManagedProviderRouteCatalogError(
                    "managed provider credential generation is unavailable"
                )
        elif credential is not None or secret:
            raise ManagedProviderRouteCatalogError(
                "credentialless managed route received a secret"
            )
        return ChannelConfig(
            channel_id=self.channel_id,
            provider_id=self.provider_id,
            adapter=self.adapter_id,
            channel_role="chat",
            system_managed=self.system_managed,
            enabled=self.enabled,
            native_web_search_enabled=self.native_web_search_enabled,
            base_url=self.base_url,
            auth_kind=self.auth_kind,
            api_key=secret,
            max_concurrent=self.max_concurrent,
            headers=dict(self.headers),
            models=[model.model_copy(deep=True) for model in self.models],
            options=dict(self.options),
        )


class ManagedProviderModelRoute(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = MANAGED_PROVIDER_ROUTE_CATALOG_SCHEMA_VERSION
    model_option_ref: str = Field(min_length=1, max_length=192)
    channel_definition_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    channel_id: str = Field(min_length=1, max_length=128)
    model_id: str = Field(min_length=1, max_length=128)
    route_seed_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_route_seed(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"route_seed_sha256"})
        if canonical_sha256(unsigned) != self.route_seed_sha256:
            raise ValueError("managed model route seed digest conflicts")
        return self

    @classmethod
    def create(cls, **values: object) -> Self:
        material = {
            "schema_version": MANAGED_PROVIDER_ROUTE_CATALOG_SCHEMA_VERSION,
            **values,
        }
        return cls(**material, route_seed_sha256=canonical_sha256(material))


class ManagedProviderRouteCatalog(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = MANAGED_PROVIDER_ROUTE_CATALOG_SCHEMA_VERSION
    source_catalog_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    channels: tuple[ManagedProviderChannelDefinition, ...]
    routes: tuple[ManagedProviderModelRoute, ...]
    catalog_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_catalog(self) -> Self:
        channel_ids = tuple(item.channel_id for item in self.channels)
        if channel_ids != tuple(sorted(set(channel_ids))):
            raise ValueError("managed provider channels must be sorted and unique")
        route_refs = tuple(item.model_option_ref for item in self.routes)
        if route_refs != tuple(sorted(set(route_refs))):
            raise ValueError("managed provider model refs must be sorted and unique")
        channel_digests = {
            item.channel_id: item.definition_sha256 for item in self.channels
        }
        if any(
            channel_digests.get(route.channel_id)
            != route.channel_definition_sha256
            for route in self.routes
        ):
            raise ValueError("managed provider route names an unknown channel digest")
        unsigned = self.model_dump(mode="json", exclude={"catalog_sha256"})
        if canonical_sha256(unsigned) != self.catalog_sha256:
            raise ValueError("managed provider route catalog digest conflicts")
        return self

    @classmethod
    def create(cls, **values: object) -> Self:
        material = {
            "schema_version": MANAGED_PROVIDER_ROUTE_CATALOG_SCHEMA_VERSION,
            **values,
        }
        digest_material = dict(material)
        for field in ("channels", "routes"):
            items = digest_material.get(field)
            if isinstance(items, tuple):
                digest_material[field] = [
                    item.model_dump(mode="json")
                    if isinstance(item, WorkbenchV2Contract)
                    else item
                    for item in items
                ]
        return cls(
            **material,
            catalog_sha256=canonical_sha256(digest_material),
        )

    def channel(self, channel_id: str) -> ManagedProviderChannelDefinition:
        matches = tuple(item for item in self.channels if item.channel_id == channel_id)
        if len(matches) != 1:
            raise ManagedProviderRouteCatalogError(
                "managed provider route channel is unavailable"
            )
        return matches[0]


def managed_model_option_ref(channel_id: str, model_id: str) -> str:
    return _MODEL_OPTION_REF_PREFIX + canonical_sha256([channel_id, model_id])[:48]


def build_managed_provider_route_catalog(
    payload: Mapping[str, Any],
    *,
    existing_model_option_refs: Mapping[tuple[str, str], str] | None = None,
) -> ManagedProviderRouteCatalog:
    """Parse only CredentialStore's scrubbed v2 catalog into route authority."""

    try:
        canonical_json_bytes(dict(payload))
    except (TypeError, ValueError, UnicodeError) as error:
        raise ManagedProviderRouteCatalogError(
            "managed provider channel catalog is not canonical JSON"
        ) from error
    source = dict(payload)
    if source.get("schema_version") != "2.0":
        raise ManagedProviderRouteCatalogError(
            "managed provider routes require the scrubbed v2 channel catalog"
        )
    rows = source.get("channels")
    if not isinstance(rows, list):
        raise ManagedProviderRouteCatalogError(
            "managed provider channel catalog has no channel rows"
        )
    overrides = dict(existing_model_option_refs or {})
    channels: list[ManagedProviderChannelDefinition] = []
    routes: list[ManagedProviderModelRoute] = []
    for raw in rows:
        if not isinstance(raw, Mapping) or "api_key" in raw:
            raise ManagedProviderRouteCatalogError(
                "managed provider channel row is not secret-free"
            )
        row = dict(raw)
        if row.get("channel_role", "chat") != "chat" or not row.get("models"):
            continue
        credential_ref = row.pop("credential_ref", None)
        credential_present = row.pop("credential_present", False)
        credential_generation = row.pop("credential_generation", 0)
        if type(credential_present) is not bool or type(credential_generation) is not int:
            raise ManagedProviderRouteCatalogError(
                "managed provider credential projection is invalid"
            )
        auth_kind = row.get("auth_kind", "none")
        if auth_kind == "bearer" and not credential_present:
            continue
        # Resolve availability at admission time without rewriting a legacy
        # enabled=false row or relaxing credential/modality requirements.
        row["enabled"] = True
        # Reuse the established channel validator without persisting or hashing
        # a credential.  The sentinel only proves the non-secret row shape.
        row["api_key"] = (
            "credential-materialized-by-provider-host"
            if auth_kind == "bearer"
            else ""
        )
        try:
            validated = ChannelConfig.model_validate(row)
        except ValueError as error:
            raise ManagedProviderRouteCatalogError(
                "managed provider channel definition is invalid"
            ) from error
        if validated.adapter in BEARER_REQUIRED_ADAPTERS and credential_ref is None:
            raise ManagedProviderRouteCatalogError(
                "managed bearer provider channel lacks its credential reference"
            )
        chat_models = tuple(
            model.model_copy(deep=True)
            for model in validated.models
            if Operation.CHAT in model.operations
        )
        if not chat_models:
            continue
        channel = ManagedProviderChannelDefinition.create(
            channel_id=validated.channel_id,
            provider_id=validated.provider_id,
            adapter_id=validated.adapter,
            system_managed=validated.system_managed,
            enabled=validated.enabled,
            native_web_search_enabled=validated.native_web_search_enabled,
            base_url=validated.base_url,
            auth_kind=validated.auth_kind,
            max_concurrent=validated.max_concurrent,
            headers=dict(validated.headers),
            options=dict(validated.options),
            models=chat_models,
            credential_ref=credential_ref,
            credential_present=credential_present,
            credential_generation=credential_generation,
        )
        channels.append(channel)
        for model in chat_models:
            model_ref = overrides.get(
                (channel.channel_id, model.model_id),
                managed_model_option_ref(channel.channel_id, model.model_id),
            )
            routes.append(
                ManagedProviderModelRoute.create(
                    model_option_ref=model_ref,
                    channel_definition_sha256=channel.definition_sha256,
                    channel_id=channel.channel_id,
                    model_id=model.model_id,
                )
            )
    channels.sort(key=lambda item: item.channel_id)
    routes.sort(key=lambda item: item.model_option_ref)
    if not channels or not routes:
        raise ManagedProviderRouteCatalogError(
            "managed provider route catalog has no enabled chat routes"
        )
    if len({item.model_option_ref for item in routes}) != len(routes):
        raise ManagedProviderRouteCatalogError(
            "managed provider model references are ambiguous"
        )
    return ManagedProviderRouteCatalog.create(
        source_catalog_sha256=canonical_sha256(source),
        channels=tuple(channels),
        routes=tuple(routes),
    )


def physical_channel_matches_definition(
    channel: ChannelConfig,
    definition: ManagedProviderChannelDefinition,
    *,
    credential: SecretStr | None,
) -> bool:
    """Constant-time secret-aware equality used only inside the physical host."""

    try:
        expected = definition.materialize_physical_channel(credential=credential)
    except ManagedProviderRouteCatalogError:
        return False
    if channel.model_copy(update={"api_key": ""}) != expected.model_copy(
        update={"api_key": ""}
    ):
        return False
    return hmac.compare_digest(
        channel.api_key.encode("utf-8"),
        expected.api_key.encode("utf-8"),
    )


__all__ = [
    "MANAGED_PROVIDER_ROUTE_CATALOG_SCHEMA_VERSION",
    "ManagedProviderChannelDefinition",
    "ManagedProviderModelRoute",
    "ManagedProviderRouteCatalog",
    "ManagedProviderRouteCatalogError",
    "build_managed_provider_route_catalog",
    "managed_model_option_ref",
    "physical_channel_matches_definition",
]
