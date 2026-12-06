"""Read-only Workbench route and credential projection of Beichen's catalog."""

from __future__ import annotations

import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from types import MappingProxyType
from typing import ClassVar, Mapping

from pydantic import BaseModel, ConfigDict, Field, SecretStr

from core.llm_core.bundled_local_channel import is_bundled_reviewer
from core.llm_core.channel_registry import (
    channel_credential, channel_safety_projection, credential_projection, supports_registered_channel_role,
    system_managed_channel,
)
from core.llm_core.config_store import ConfigStore
from core.llm_core.context_window_options import CHANNEL_CONTEXT_WINDOW_KEYS, MODEL_CONTEXT_WINDOW_TOKENS
from core.llm_core.contracts import CHANNEL_ROLE_OPERATIONS

from ..capability_truth import adapter_supported_operations
from ..contracts import ChannelConfig, ModelSpec, Operation
from .config import ConfigError, validate_json_value
from .contracts import canonical_sha256
from .credential_store import CredentialNotConfigured, CredentialProjection
from .provider_management import (
    ProviderCatalogSnapshot, ProviderCatalogUnavailable, ProviderChannelDraft, ProviderChannelProjection,
    _make_snapshot, _project_channel,
)
from .shared_channel_state import ChannelAuthorityFence, SharedChannelStateError


@dataclass(frozen=True, slots=True)
class _PublishedChannels:
    snapshot: object
    physical: Mapping[str, ChannelConfig] = field(repr=False)
    grants: Mapping[str, str] = field(repr=False)
    furnace_generation: int | None = field(default=None, repr=False)


class FurnaceChannelSelection(ChannelConfig):
    """Selection data only. The corresponding provider config stays in Furnace."""

    definition_grant: str
    protocol: str
    interactive_context_profiles: dict[str, str] = Field(default_factory=dict, exclude=True, repr=False)
    furnace_selection: ClassVar[bool] = True

    @property
    def credential_ready(self) -> bool:
        return self.enabled


class _OwnerModel(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    model_id: str = Field(pattern=r"^[\x21-\x7e]{1,128}$")
    operations: list[str] = Field(min_length=1, max_length=8)
    capabilities: list[str] = Field(max_length=128)
    default_parameters: dict


class _OwnerChannel(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    channel_id: str = Field(pattern=r"^[\x21-\x7e]{1,128}$")
    provider_id: str = Field(pattern=r"^[\x21-\x7e]{1,128}$")
    adapter: str = Field(pattern=r"^[a-z0-9_][a-z0-9_.-]{0,123}$")
    channel_role: str
    enabled: bool
    max_concurrent: int = Field(ge=1, le=32)
    auth_kind: str
    native_web_search_enabled: bool
    system_managed: bool
    credential: dict | None
    protocol: str
    options: dict
    models: list[_OwnerModel] = Field(max_length=128)


class _OwnerCatalog(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    catalog_generation: int = Field(ge=1)
    furnace_generation: int = Field(ge=1)
    channels: list[_OwnerChannel] = Field(max_length=256)
    channel_grants: dict[str, str]


class _FurnaceChannelProjection(ProviderChannelProjection):
    definition_grant: str
    protocol: str

    def route_row(self):
        row = self.channel.model_dump(mode="json")
        for model in row["models"]:
            model["operations"].sort()
            model["capabilities"].sort()
        return {**row, "definition_grant": self.definition_grant, "protocol": self.protocol,
                "credential": None if self.credential is None else self.credential.model_dump(mode="json")}


class _FurnaceChannelDraft(ProviderChannelDraft):
    furnace_selection: ClassVar[bool] = True


class SharedWorkbenchProviderCatalog:
    def __init__(self, root: Path, *, fence=None, channel_permit_root=None, furnace=None) -> None:
        self.root = root
        self.channel_permit_root = channel_permit_root
        self.furnace = furnace
        self.store = None if furnace is not None else ConfigStore(
            root, channels_default_available=True, channel_permit_root=channel_permit_root,
        )
        self.credential_store = self
        self.fence = fence
        self._published = _PublishedChannels(
            _make_snapshot(revision=1, channels=()), MappingProxyType({}), MappingProxyType({}),
        )

    def initialize(self):
        return self.snapshot()

    def snapshot(self):
        return self._published.snapshot

    def furnace_catalog_revision(self) -> tuple[int, int] | None:
        view = self._published
        return None if view.furnace_generation is None else (view.snapshot.catalog_revision, view.furnace_generation)

    def capture(self) -> _PublishedChannels:
        if self.furnace is not None:
            return self._capture_furnace()
        try:
            config = self.store.load_registered_channels()
            rows, physical = [], {}
            for channel in self.store.available_channels(config).channels:
                draft = self._draft(channel)
                if draft is None:
                    continue
                raw = credential_projection(config, channel)
                credential = None if raw is None else CredentialProjection(**raw)
                rows.append(_project_channel(draft, credential))
                secret = channel_credential(channel)
                if secret or channel.auth_kind == "none":
                    physical[channel.channel_id] = ChannelConfig.model_validate(
                        {**draft.model_dump(mode="python"), "api_key": secret},
                    )
            grants = channel_safety_projection(config)["channel_grants"]
            return _PublishedChannels(
                _make_snapshot(revision=config.catalog_revision, channels=tuple(rows)),
                MappingProxyType(physical), MappingProxyType(grants),
            )
        except FileNotFoundError:
            raise ProviderCatalogUnavailable("Beichen has not published a channel catalog") from None
        except (OSError, ValueError) as error:
            raise ProviderCatalogUnavailable("Beichen channel configuration is unavailable") from error

    def _capture_furnace(self):
        from .furnace_client import FurnaceTransportError
        try:
            catalog = _OwnerCatalog.model_validate(self.furnace.catalog())
            rows, selections = [], {}
            for channel in catalog.channels:
                if not channel.enabled or not channel.models:
                    continue
                raw_credential = channel.credential
                credential = None if raw_credential is None else CredentialProjection(**raw_credential)
                if credential is not None and (credential.masked_tail is not None or not credential.credential_present):
                    continue
                if channel.auth_kind not in {"none", "bearer"} or (channel.auth_kind == "bearer") != (credential is not None):
                    raise ValueError("Furnace channel credential projection is invalid")
                models = [ModelSpec(model_id=model.model_id, provider_model=model.model_id,
                                    operations={Operation(item) for item in model.operations},
                                    capabilities=set(model.capabilities) | (
                                        {"vision_input"} if "image_understanding" in model.operations else set())) for model in channel.models]
                values = channel.model_dump(exclude={"credential", "protocol", "models", "options"})
                role = {"stt": "speech_to_text", "tts": "text_to_speech"}.get(channel.channel_role, channel.channel_role)
                values.update(channel_role=role, base_url="furnace://projection", models=models,
                    options={key: value for key, value in channel.options.items()
                             if key in {"api_variant", *CHANNEL_CONTEXT_WINDOW_KEYS, MODEL_CONTEXT_WINDOW_TOKENS,
                                        "interactive_stream", "native_web_search_kind", "verified_context"}})
                profiles = channel.options.get("interactive_context_profiles")
                view = FurnaceChannelSelection.model_construct(**values, definition_grant=catalog.channel_grants[channel.channel_id],
                    protocol=channel.protocol, interactive_context_profiles={model.model_id: profiles[model.model_id]
                        for model in models if isinstance(profiles, dict)
                        and profiles.get(model.model_id) in ("volcengine_coding_chat.v1", "deepseek_official_flash_chat.v1")})
                if view.channel_id in selections:
                    raise ValueError("duplicate Furnace channel projection")
                selections[view.channel_id] = view
                # Management's legacy draft validates executable channel
                # configs. These rows are not configs and cannot be applied.
                # New planning metadata is consumed at admission, not exported
                # through Workbench's legacy managed channel projection.
                draft_options = {k: v for k, v in view.options.items() if k != MODEL_CONTEXT_WINDOW_TOKENS}
                proofs = draft_options.pop("verified_context", None)
                if isinstance(proofs, dict):
                    legacy_proofs = {model_id: proof for model_id, proof in proofs.items()
                        if isinstance(proof, dict) and proof.get("source") in ("local_llama_runtime", "official_openai_snapshot")}
                    if legacy_proofs:
                        draft_options["verified_context"] = legacy_proofs
                draft = _FurnaceChannelDraft.model_construct(**{**values, "models": tuple(models), "options": draft_options})
                rows.append(_FurnaceChannelProjection.model_construct(channel=draft, credential=credential,
                    routable=role == "chat", unavailable_reason=None if role == "chat" else "non-chat-channel-not-supported",
                    definition_grant=view.definition_grant, protocol=view.protocol))
            ordered = tuple(sorted(rows, key=lambda row: row.channel.channel_id))
            snapshot = ProviderCatalogSnapshot.model_construct(catalog_revision=catalog.catalog_generation, channels=ordered,
                catalog_sha256=canonical_sha256({"schema_version": "2.0", "channels": [row.route_row() for row in ordered]}))
            return _PublishedChannels(snapshot,
                                      MappingProxyType(selections), MappingProxyType(catalog.channel_grants), catalog.furnace_generation)
        except (FurnaceTransportError, KeyError, TypeError, ValueError) as error:
            raise ProviderCatalogUnavailable("Furnace model catalog is unavailable") from error

    def publish(self, snapshot: _PublishedChannels) -> None:
        self._published = snapshot

    def candidate_view(self, snapshot: _PublishedChannels):
        candidate = SharedWorkbenchProviderCatalog(self.root, fence=self.fence,
                                                   channel_permit_root=self.channel_permit_root, furnace=self.furnace)
        candidate.publish(snapshot)
        return candidate

    @staticmethod
    def _draft(channel):
        role = channel.channel_role
        if not channel.enabled or not supports_registered_channel_role(channel.adapter, role):
            return None
        registered_operation = CHANNEL_ROLE_OPERATIONS[role]
        operation = Operation.CHAT if role == "vision" else Operation(registered_operation.value)
        if operation not in adapter_supported_operations(channel.adapter):
            return None
        row = channel.model_dump(mode="json", exclude={"api_key", "credential_ref", "activation_explicit"})
        if channel.adapter == "llama_cpp":
            row["system_managed"] = system_managed_channel(channel.channel_id, channel.adapter)
        row["channel_role"] = {"stt": "speech_to_text", "tts": "text_to_speech"}.get(role, role)
        models = []
        for model in row["models"]:
            if registered_operation.value not in model["operations"]:
                continue
            capabilities = set(model["capabilities"])
            if role == "vision":
                capabilities.add("vision_input")
            if is_bundled_reviewer(adapter=channel.adapter, channel_id=channel.channel_id,
                                   provider_id=channel.provider_id, model_id=model["model_id"]):
                capabilities.add("structured_output")
            models.append({**model, "operations": [operation.value], "capabilities": sorted(capabilities)})
        row["models"] = models
        if not row["models"]:
            return None
        try:
            return validate_json_value(ProviderChannelDraft, row)
        except ConfigError:
            # Other adapters and protocols remain valid Beichen registrations;
            # they do not become executable Workbench routes by being visible.
            return None

    def require_published(self, identity: tuple[int, str]):
        current = self.snapshot()
        if (current.catalog_revision, current.catalog_sha256) != identity:
            raise ProviderCatalogUnavailable("Beichen channel configuration changed")
        return current

    def resolve_for_provider(self, reference: str, *, expected_generation: int | None = None) -> SecretStr:
        if self.furnace is not None:
            raise CredentialNotConfigured("Furnace does not export credentials")
        current = self._published
        for row in current.snapshot.channels:
            credential = row.credential
            if credential is None or credential.credential_ref != reference:
                continue
            physical = current.physical.get(row.channel.channel_id)
            if (physical is not None and credential.credential_present
                    and (expected_generation is None or expected_generation == credential.generation)):
                return SecretStr(physical.api_key)
            break
        raise CredentialNotConfigured("Beichen provider credential is unavailable or changed")

    def channel_for_dispatch(self, channel_id: str) -> ChannelConfig | None:
        channel = self._published.physical.get(channel_id)
        return None if channel is None else channel.model_copy(deep=True)

    def physical_channels(self) -> tuple[ChannelConfig, ...]:
        return tuple(channel.model_copy(deep=True) for _, channel in sorted(self._published.physical.items()))

    def grant_for_dispatch(self, channel: ChannelConfig) -> str | None:
        current = self._published
        physical = current.physical.get(channel.channel_id)
        return current.grants.get(channel.channel_id) if physical == channel else None

class SharedWorkbenchChannelCache:
    """One in-memory publish point for model and search configuration."""

    def __init__(self, model_root, search_file, *, channel_permit_root=None, furnace=None):
        from .web_management import SharedWorkbenchWebConfiguration

        self.fence = ChannelAuthorityFence()
        self.providers = SharedWorkbenchProviderCatalog(model_root, fence=self.fence, channel_permit_root=channel_permit_root,
                                                        furnace=furnace)
        self.web = SharedWorkbenchWebConfiguration(search_file, fence=self.fence, channel_permit_root=channel_permit_root)
        self._lock = threading.RLock()
        self._captured_at = None
        self._source_state = None

    def capture(self, *, cancelled=None, timeout_seconds=15.0):
        state = self.fence.wait_ready(timeout_seconds=timeout_seconds, cancelled=cancelled)
        model, web = self.providers.capture(), self.web.capture()
        if (model.snapshot.catalog_revision != state.catalog_revision or model.grants != state.channel_grants
                or web.revision != state.search_revision or self.web.safety_grant(web) != state.search_grant):
            raise SharedChannelStateError("refresh_changed")
        self.fence.require_same_ready(state)
        return state, model, web

    def publish(self, candidate):
        state, model, web = candidate
        with self.fence.adopt_ready(state), self._lock:
            self.providers.publish(model)
            self.web.publish(web)
            self._captured_at = time.time_ns() // 1_000_000
            self._source_state = state

    def status(self) -> dict:
        current = self.fence.current()
        with self._lock:
            source = self._source_state
            return {
                "status": current.status, "catalog_revision": None if source is None else source.catalog_revision,
                "catalog_sha256": None if source is None else self.providers.snapshot().catalog_sha256,
                "search_revision": None if source is None else source.search_revision,
                "refreshed_at_unix_ms": self._captured_at,
                "stale": source is not None and (
                    current.status != "ready" or current.catalog_revision != source.catalog_revision
                    or (self.providers.furnace is not None and current.state_revision != source.state_revision)
                    or current.channel_grants != source.channel_grants or current.search_revision != source.search_revision
                    or current.search_grant != source.search_grant
                ),
            }
