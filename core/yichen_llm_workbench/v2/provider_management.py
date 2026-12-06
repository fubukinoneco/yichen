"""Current-person V2 provider catalog and credential management authority.

The durable catalog intentionally remains ``v2_control/channels.json``.  The
credential store already owns that file's secret-free projections, so a second
catalog would create an unsafe split authority.  This module adds revisioned
CAS metadata to that same document and only ever exposes credential
projections.
"""

from __future__ import annotations

import hmac
import re
import time
from collections.abc import Callable, Mapping
from enum import StrEnum
from pathlib import Path
from typing import Annotated, Any, Literal, Self, TypeAlias

from pydantic import Field, SecretStr, ValidationError, field_validator, model_validator
from pydantic_core import PydanticCustomError

from ..contracts import (
    SYSTEM_LOCAL_CHANNEL_ID,
    SYSTEM_LOCAL_CHANNEL_PREFIX,
    ChannelConfig,
    ModelSpec,
    Operation,
)
from .config import (
    ROLE_OPERATIONS,
    ConfigError,
    StrictConfigModel,
    WorkbenchV2Settings,
    atomic_write_json,
    path_lock,
    read_json_object,
    validate_json_value,
)
from .control_settings import ControlSettingsError, WorkbenchV2SettingsStore
from .credential_store import (
    CredentialNotConfigured,
    CredentialProjection,
    CredentialStore,
    CredentialStoreError,
    CredentialValueInvalid,
    channel_credential_ref,
)
from .contracts import canonical_sha256
from .provider_routes import (
    ManagedProviderRouteCatalog,
    ManagedProviderRouteCatalogError,
    build_managed_provider_route_catalog,
    managed_model_option_ref,
)


PROVIDER_MANAGEMENT_SCHEMA_VERSION: Literal["2.0"] = "2.0"
PROVIDER_CATALOG_RECEIPT_SCHEMA_VERSION: Literal["1.0"] = "1.0"
PROVIDER_CATALOG_REVISION_KEY = "provider_catalog_revision"
PROVIDER_CATALOG_SHA256_KEY = "provider_catalog_sha256"
PROVIDER_CATALOG_RECEIPTS_KEY = "provider_catalog_apply_receipts"
MAX_PROVIDER_CATALOG_RECEIPTS = 256

_COMMAND_REF_PATTERN = r"^[a-z][a-z0-9-]{0,63}:[0-9a-f]{64}$"
_SHA256_PATTERN = r"^[0-9a-f]{64}$"
_IDENTIFIER_PATTERN = r"^[\x21-\x7e]{1,128}$"


class ProviderManagementError(ConfigError):
    pass


class ProviderCatalogUnavailable(ProviderManagementError):
    """The current durable authority cannot safely serve a management call."""


class ProviderCatalogRevisionConflict(ProviderManagementError):
    def __init__(self, *, expected_revision: int, current_revision: int) -> None:
        self.expected_revision = expected_revision
        self.current_revision = current_revision
        super().__init__("provider catalog revision changed")


class ProviderCatalogIdempotencyConflict(ProviderManagementError):
    pass


class ProviderCatalogCredentialConflict(ProviderManagementError):
    def __init__(
        self,
        message: str = "provider credential state changed",
        *,
        expected_revision: int | None = None,
        current_revision: int | None = None,
    ) -> None:
        self.expected_revision = expected_revision
        self.current_revision = current_revision
        super().__init__(message)


class ProviderCatalogSettingsConflict(ProviderManagementError):
    pass


class ProviderCatalogUnsupportedChannel(ProviderManagementError):
    pass


class ProviderCatalogPartialCommitError(ProviderManagementError):
    """A credential durable write completed but its command receipt did not."""


class ProviderCatalogAuthKindImmutable(ProviderManagementError):
    pass


class ProviderCatalogSystemManaged(ProviderManagementError):
    pass


class ProviderCatalogChannelNotFound(ProviderManagementError):
    pass


class ProviderCatalogReceiptCapacityExhausted(ProviderManagementError):
    pass


class ProviderCatalogCredentialNotSupported(ProviderManagementError):
    pass


class ProviderCatalogCredentialInvalid(ProviderManagementError):
    pass


class ProviderCatalogCredentialRequired(ProviderManagementError):
    pass


class ProviderCatalogModelsRequired(ProviderManagementError):
    pass


_PROVIDER_VALIDATION_CODES = {
    "provider_models_required": "models_required",
    "provider_models_duplicate": "models_duplicate",
    "provider_model_invalid": "model_invalid",
    "provider_base_url_invalid": "base_url_invalid",
    "provider_base_url_insecure": "base_url_insecure",
    "provider_adapter_unsupported": "adapter_unsupported",
    "provider_authentication_invalid": "authentication_invalid",
    "provider_credential_invalid": "credential_invalid",
    "provider_credential_required": "credential_required",
    "provider_channel_invalid": "channel_invalid",
}


def provider_request_error_code(error: BaseException) -> str:
    """Classify schema failures without exposing submitted values or messages."""

    current: BaseException | None = error
    for _ in range(16):
        if current is None:
            break
        if isinstance(current, ValidationError):
            for issue in current.errors(
                include_input=False, include_url=False, include_context=False
            ):
                reason = _PROVIDER_VALIDATION_CODES.get(issue["type"])
                location = issue["loc"]
                if reason is None and current.title == "ProviderCatalogApplyRequest":
                    if location[:3] == ("mutation", "put_channel", "channel"):
                        field = location[3] if len(location) > 3 else None
                        reason = {
                            "models": "model_invalid",
                            "base_url": "base_url_invalid",
                            "adapter": "adapter_unsupported",
                            "auth_kind": "authentication_invalid",
                            "max_concurrent": "concurrency_invalid",
                        }.get(field)
                    elif location[-1:] == ("credential_value",):
                        reason = "credential_invalid"
                if reason is not None:
                    return "llm.workbench.providers." + reason
            break
        current = current.__cause__
    return "llm.workbench.providers.request_invalid"


class ProviderCatalogMutationDisposition(StrEnum):
    APPLIED = "applied"
    NO_CHANGE = "no-change"
    REPLAYED = "replayed"


class ProviderChannelDraft(StrictConfigModel):
    """One secret-free channel definition accepted by the V2 management API."""

    channel_id: str = Field(min_length=1, max_length=128, pattern=_IDENTIFIER_PATTERN)
    provider_id: str = Field(min_length=1, max_length=128, pattern=_IDENTIFIER_PATTERN)
    adapter: str = Field(min_length=1, max_length=64, pattern=r"^[a-z0-9_]+$")
    channel_role: str = "chat"
    system_managed: bool = False
    enabled: bool = False
    native_web_search_enabled: bool = False
    base_url: str = Field(min_length=1, max_length=2_048)
    auth_kind: Literal["none", "bearer"] = "none"
    max_concurrent: int = Field(default=1, ge=1, le=32, strict=True)
    headers: dict[str, str] = Field(default_factory=dict)
    models: tuple[ModelSpec, ...] = Field(default=(), max_length=128)
    options: dict[str, Any] = Field(default_factory=dict)

    @model_validator(mode="after")
    def validate_as_secret_free_channel(self) -> Self:
        # Reuse the established physical-channel validator.  The sentinel never
        # leaves this validation boundary and is not part of any persisted model.
        payload = self.model_dump(mode="json")
        payload["api_key"] = (
            "credential-materialized-by-provider-management"
            if self.auth_kind == "bearer"
            else ""
        )
        try:
            ChannelConfig.model_validate(payload)
        except ValidationError:
            raise
        except ValueError:
            raise PydanticCustomError(
                "provider_channel_invalid", "provider channel definition is invalid"
            ) from None
        return self


class ProviderChannelProjection(StrictConfigModel):
    channel: ProviderChannelDraft
    credential: CredentialProjection | None = None
    routable: bool
    unavailable_reason: Literal["non-chat-channel-not-supported"] | None = None

    @model_validator(mode="after")
    def validate_projection(self) -> Self:
        if self.channel.auth_kind == "bearer":
            if self.credential is None:
                raise ValueError("bearer provider channel lacks a credential projection")
            if self.credential.credential_ref != channel_credential_ref(
                self.channel.channel_id
            ):
                raise ValueError("provider credential projection is not canonical")
        elif self.credential is not None:
            raise ValueError("credentialless provider channel has a credential projection")
        if self.routable != (self.channel.channel_role == "chat"):
            raise ValueError("provider channel routability is inconsistent")
        if self.routable != (self.unavailable_reason is None):
            raise ValueError("provider channel availability reason is inconsistent")
        return self

    def route_row(self) -> dict[str, Any]:
        row = _canonical_channel_row(self.channel)
        if self.credential is None:
            row.update(
                {
                    "credential_present": False,
                    "credential_generation": 0,
                }
            )
        else:
            row.update(
                {
                    "credential_ref": self.credential.credential_ref,
                    "credential_present": self.credential.credential_present,
                    "credential_generation": self.credential.generation,
                }
            )
        return row


class ProviderCatalogSnapshot(StrictConfigModel):
    schema_version: Literal["2.0"] = PROVIDER_MANAGEMENT_SCHEMA_VERSION
    catalog_revision: int = Field(ge=1, strict=True)
    channels: tuple[ProviderChannelProjection, ...] = Field(max_length=256)
    catalog_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_snapshot(self) -> Self:
        identifiers = tuple(item.channel.channel_id for item in self.channels)
        if identifiers != tuple(sorted(set(identifiers))):
            raise ValueError("provider catalog channel IDs must be sorted and unique")
        if self.catalog_sha256 != _catalog_sha256(self.channels):
            raise ValueError("provider catalog digest does not match its channels")
        return self

    def route_payload(self) -> dict[str, Any]:
        return {
            "schema_version": "2.0",
            "channels": [item.route_row() for item in self.channels],
        }

    @property
    def has_enabled_chat_routes(self) -> bool:
        return any(
            item.routable
            and (item.credential is None or item.credential.credential_present)
            and any(Operation.CHAT in model.operations for model in item.channel.models)
            for item in self.channels
        )

    def route_catalog(self) -> ManagedProviderRouteCatalog:
        try:
            return build_managed_provider_route_catalog(
                self.route_payload(),
                existing_model_option_refs={
                    (item.channel.channel_id, model.model_id): provider_model_option_ref(
                        item.channel.channel_id,
                        model.model_id,
                    )
                    for item in self.channels
                    if item.channel.channel_id == SYSTEM_LOCAL_CHANNEL_ID
                    for model in item.channel.models
                },
            )
        except ManagedProviderRouteCatalogError:
            raise ProviderManagementError(
                "provider catalog has no usable V2 chat routes"
            ) from None


class ProviderCatalogPutChannelMutation(StrictConfigModel):
    mutation_kind: Literal["put_channel"] = "put_channel"
    channel: ProviderChannelDraft
    credential_action: Literal["keep", "set", "clear"] = "keep"
    expected_credential_generation: int | None = Field(default=None, ge=0, strict=True)
    credential_value: SecretStr | None = None

    @model_validator(mode="after")
    def validate_credential_intent(self) -> Self:
        if self.credential_action == "keep":
            if self.credential_value is not None or self.expected_credential_generation is not None:
                raise PydanticCustomError(
                    "provider_credential_invalid", "keep credential intent cannot carry credential fields"
                )
        else:
            if self.channel.auth_kind != "bearer" or self.expected_credential_generation is None:
                raise PydanticCustomError(
                    "provider_credential_invalid", "credential intent requires a bearer channel and generation"
                )
            if self.credential_action == "set":
                if self.credential_value is None or not self.credential_value.get_secret_value():
                    raise PydanticCustomError(
                        "provider_credential_invalid", "provider credential value is invalid"
                    )
            elif self.credential_value is not None:
                raise PydanticCustomError(
                    "provider_credential_invalid", "clear credential intent cannot carry a value"
                )
        return self


class ProviderCatalogSetEnabledMutation(StrictConfigModel):
    mutation_kind: Literal["set_enabled"] = "set_enabled"
    channel_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    enabled: bool


class ProviderCatalogRemoveChannelMutation(StrictConfigModel):
    mutation_kind: Literal["remove_channel"] = "remove_channel"
    channel_id: str = Field(pattern=_IDENTIFIER_PATTERN)


class ProviderCatalogSetCredentialMutation(StrictConfigModel):
    mutation_kind: Literal["set_credential"] = "set_credential"
    channel_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    expected_credential_generation: int = Field(ge=0, strict=True)
    credential_value: SecretStr

    @field_validator("credential_value")
    @classmethod
    def validate_credential_value(cls, value: SecretStr) -> SecretStr:
        # Do not let a structured validation error render the submitted secret.
        if not value.get_secret_value():
            raise PydanticCustomError(
                "provider_credential_invalid", "provider credential value is invalid"
            )
        return value


class ProviderCatalogClearCredentialMutation(StrictConfigModel):
    mutation_kind: Literal["clear_credential"] = "clear_credential"
    channel_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    expected_credential_generation: int = Field(ge=0, strict=True)


ProviderCatalogMutation: TypeAlias = Annotated[
    ProviderCatalogPutChannelMutation
    | ProviderCatalogSetEnabledMutation
    | ProviderCatalogRemoveChannelMutation
    | ProviderCatalogSetCredentialMutation
    | ProviderCatalogClearCredentialMutation,
    Field(discriminator="mutation_kind"),
]


class ProviderCatalogSnapshotRequest(StrictConfigModel):
    schema_version: Literal["2.0"] = PROVIDER_MANAGEMENT_SCHEMA_VERSION
    operation: Literal["llm.management.providers.snapshot"]


class ProviderCatalogApplyRequest(StrictConfigModel):
    schema_version: Literal["2.0"] = PROVIDER_MANAGEMENT_SCHEMA_VERSION
    operation: Literal["llm.management.providers.apply"]
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    expected_revision: int = Field(ge=1, strict=True)
    mutation: ProviderCatalogMutation

    @field_validator("caller_idempotency_key")
    @classmethod
    def validate_idempotency_key(cls, value: str) -> str:
        if (
            value != value.strip()
            or any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in value)
        ):
            raise ValueError("provider caller idempotency key is invalid")
        return value


class ProviderCatalogApplyReceipt(StrictConfigModel):
    schema_version: Literal["1.0"] = PROVIDER_CATALOG_RECEIPT_SCHEMA_VERSION
    command_ref: str = Field(pattern=_COMMAND_REF_PATTERN)
    request_sha256: str = Field(pattern=_SHA256_PATTERN)
    applied_at_unix_ms: int = Field(ge=0, strict=True)
    mutation_kind: str = Field(min_length=1, max_length=64)
    channel_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    expected_revision: int = Field(ge=1, strict=True)
    previous_revision: int = Field(ge=1, strict=True)
    catalog_revision: int = Field(ge=1, strict=True)
    catalog_sha256: str = Field(pattern=_SHA256_PATTERN)
    credential_generation: int | None = Field(default=None, ge=0, strict=True)
    changed: bool
    receipt_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_receipt(self) -> Self:
        if self.expected_revision != self.previous_revision:
            raise ValueError("provider catalog receipt does not bind its CAS revision")
        expected_result = self.previous_revision + (1 if self.changed else 0)
        if self.catalog_revision != expected_result:
            raise ValueError("provider catalog receipt revision transition is invalid")
        unsigned = self.model_dump(mode="json", exclude={"receipt_sha256"})
        if self.receipt_sha256 != canonical_sha256(unsigned):
            raise ValueError("provider catalog receipt digest does not match")
        return self


class ProviderCatalogApplyResult(StrictConfigModel):
    disposition: ProviderCatalogMutationDisposition
    snapshot: ProviderCatalogSnapshot
    receipt: ProviderCatalogApplyReceipt


class ProviderCatalogRuntimeProjection(StrictConfigModel):
    state: Literal["applied"] = "applied"
    catalog_revision: int = Field(ge=1, strict=True)
    catalog_sha256: str = Field(pattern=_SHA256_PATTERN)


class ProviderCatalogApplyResponse(StrictConfigModel):
    """The management adapter's desired-state plus running-runtime proof."""

    catalog: ProviderCatalogApplyResult
    runtime: ProviderCatalogRuntimeProjection


class _CatalogState(StrictConfigModel):
    snapshot: ProviderCatalogSnapshot
    receipts: tuple[ProviderCatalogApplyReceipt, ...] = Field(
        default=(), max_length=MAX_PROVIDER_CATALOG_RECEIPTS
    )

    @model_validator(mode="after")
    def validate_receipts(self) -> Self:
        refs = tuple(item.command_ref for item in self.receipts)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("provider catalog receipts must be sorted and unique")
        if any(item.catalog_revision > self.snapshot.catalog_revision for item in self.receipts):
            raise ValueError("provider catalog receipt is ahead of the catalog")
        return self


def provider_model_option_ref(channel_id: str, model_id: str) -> str:
    """Stable public model ref that preserves existing local-model references."""

    if channel_id == SYSTEM_LOCAL_CHANNEL_ID:
        return "model:local." + model_id
    return managed_model_option_ref(channel_id, model_id)


def _retired_bundled_chat_model_refs(
    channel: ChannelConfig | ProviderChannelDraft,
) -> frozenset[str]:
    builtin_id = re.escape(SYSTEM_LOCAL_CHANNEL_PREFIX) + r"(?:_(?:[2-9]|[1-9][0-9]+))?"
    if not (
        channel.system_managed
        and (channel.channel_id == SYSTEM_LOCAL_CHANNEL_ID
             or re.fullmatch(builtin_id, channel.channel_id) is not None)
        and channel.provider_id == SYSTEM_LOCAL_CHANNEL_ID
        and channel.adapter == "llama_cpp"
        and channel.base_url == "local://llama.cpp"
        and channel.channel_role == "chat"
        and channel.auth_kind == "none"
    ):
        return frozenset()
    return frozenset(
        provider_model_option_ref(channel.channel_id, model.model_id)
        for model in channel.models
        if model.model_id == "qwen3_5_2b_q8_0"
        and model.provider_model == model.model_id
        and model.operations == {Operation.CHAT}
    )


def provider_catalog_request_sha256(request: ProviderCatalogApplyRequest) -> str:
    """Hash a request without persisting or deriving a credential digest."""

    mutation = request.mutation
    if isinstance(mutation, ProviderCatalogSetCredentialMutation):
        mutation_payload: dict[str, Any] = {
            "mutation_kind": mutation.mutation_kind,
            "channel_id": mutation.channel_id,
            "expected_credential_generation": mutation.expected_credential_generation,
            "credential_value": "<redacted>",
        }
    elif isinstance(mutation, ProviderCatalogPutChannelMutation):
        # Preserve command digests for legacy definition-only put requests.
        mutation_payload = {
            "mutation_kind": mutation.mutation_kind,
            "channel": mutation.channel.model_dump(mode="json"),
        }
        if mutation.credential_action != "keep":
            mutation_payload.update({
                "credential_action": mutation.credential_action,
                "expected_credential_generation": mutation.expected_credential_generation,
            })
            if mutation.credential_action == "set":
                mutation_payload["credential_value"] = "<redacted>"
    else:
        mutation_payload = mutation.model_dump(mode="json")
    return canonical_sha256(
        {
            "operation": request.operation,
            "expected_revision": request.expected_revision,
            "mutation": mutation_payload,
        }
    )


class ProviderCatalogAuthority:
    """The sole V2 writer for current-person provider definitions and keys.

    The sidecar serializes management writes and publishes the returned catalog
    for new agent admissions before reporting success. This authority does not
    own or stop a runtime; existing agents retain their admitted definitions.
    """

    def __init__(
        self,
        config_dir: str | Path,
        *,
        credential_store: CredentialStore | None = None,
        clock_ms: Callable[[], int] | None = None,
        _allow_unconfigured: bool = False,
    ) -> None:
        self.config_dir = Path(config_dir).resolve()
        store = credential_store or CredentialStore(self.config_dir)
        if type(store) is not CredentialStore or store.config_dir != self.config_dir:
            raise ProviderManagementError(
                "provider management has a foreign credential authority"
            )
        self.credential_store = store
        self.channels_path = store.channels_path
        # CredentialStore uses this same process-local RLock for its projected
        # catalog writes.  Sharing it keeps one total order without depending on
        # CredentialStore private state.
        self._lock = path_lock(store.secrets_path)
        self._clock_ms = clock_ms or (lambda: int(time.time() * 1_000))
        self._allow_unconfigured = _allow_unconfigured

    def initialize(self) -> ProviderCatalogSnapshot:
        with self._lock:
            state, payload, changed = self._load_state_locked(repair=True)
            if changed:
                self._write_payload_locked(payload)
            return state.snapshot

    def snapshot(self) -> ProviderCatalogSnapshot:
        return self.initialize()

    def require_published(self, expected: tuple[int, str]) -> None:
        """Fence admissions from partial saves or external edits without repairing them."""
        with self._lock:
            try:
                payload = read_json_object(self.channels_path)
                describe = self.credential_store._published_channel_projections(payload)
            except (CredentialStoreError, ConfigError):
                raise ProviderCatalogUnavailable("provider catalog is unavailable") from None
            state, needs_repair = _state_from_payload(payload, describe_channel=describe)
            snapshot = state.snapshot
            if needs_repair or (snapshot.catalog_revision, snapshot.catalog_sha256) != expected:
                raise RuntimeError("provider catalog publication is pending")

    def _reconcile_retired_bundled_chat_models(self) -> frozenset[str]:
        """Retire only the former official 2B weight, under the startup owner.

        Settings are cleared first using their existing CAS writer. A failed
        catalog write therefore leaves unselected old rows, never dangling
        defaults. Receipts, credentials and unrelated catalog rows are retained.
        """
        with self._lock:
            state, payload, repaired = self._load_state_locked(repair=True)
            channels = []
            retired_refs = set()
            for item in state.snapshot.channels:
                channel = item.channel
                retired_channel_refs = _retired_bundled_chat_model_refs(channel)
                removed = tuple(
                    model for model in channel.models
                    if provider_model_option_ref(channel.channel_id, model.model_id)
                    in retired_channel_refs
                )
                if not removed:
                    channels.append(item)
                    continue
                retired_refs.update(
                    provider_model_option_ref(channel.channel_id, model.model_id)
                    for model in removed
                )
                retained = tuple(model for model in channel.models if model not in removed)
                if retained:
                    channels.append(_project_channel(
                        channel.model_copy(update={"models": retained}), item.credential,
                    ))
            if not retired_refs:
                if repaired:
                    self._write_payload_locked(payload)
                return frozenset()

            settings = self._load_existing_settings_locked()
            if settings is not None:
                roles = settings.role_default_model_refs.model_dump(mode="json")
                patch = {
                    "default_main_model_ref": (
                        None if settings.default_main_model_ref in retired_refs
                        else settings.default_main_model_ref
                    ),
                    "role_default_model_refs": {
                        role: None if reference in retired_refs else reference
                        for role, reference in roles.items()
                    },
                    "allowed_child_model_refs": [
                        reference for reference in settings.allowed_child_model_refs
                        if reference not in retired_refs
                    ],
                }
                if settings.default_approval_model_ref in retired_refs:
                    patch["default_approval_model_ref"] = None
                WorkbenchV2SettingsStore(self.config_dir).apply_patch(
                    patch, expected_revision=settings.revision,
                )
            candidate = _make_snapshot(
                revision=state.snapshot.catalog_revision + 1, channels=tuple(channels),
            )
            self._validate_candidate_locked(candidate, _allow_unconfigured=True)
            self._write_payload_locked(self._payload_for_state(
                payload, _CatalogState(snapshot=candidate, receipts=state.receipts),
            ))
            return frozenset(retired_refs)

    def preflight_mutation(
        self,
        request: ProviderCatalogApplyRequest,
        *,
        command_ref: str,
        request_sha256: str,
    ) -> tuple[ProviderCatalogSnapshot, ProviderCatalogApplyReceipt | None, bool]:
        """Validate a future mutation without committing catalog or credentials."""

        self._validate_command(command_ref=command_ref, request_sha256=request_sha256)
        if provider_catalog_request_sha256(request) != request_sha256:
            raise ProviderManagementError("provider catalog request digest does not match")
        with self._lock:
            state, _payload, _changed = self._load_state_locked(repair=False)
            receipt = self._find_receipt(state, command_ref)
            if receipt is not None:
                self._validate_receipt_replay(request, receipt, request_sha256)
                return state.snapshot, receipt, True
            self._require_revision(
                request.expected_revision,
                state.snapshot.catalog_revision,
            )
            if len(state.receipts) >= MAX_PROVIDER_CATALOG_RECEIPTS:
                raise ProviderCatalogReceiptCapacityExhausted(
                    "provider catalog receipt retention is full"
                )
            self._preflight_candidate_locked(state.snapshot, request.mutation)
            return state.snapshot, None, False

    def apply_mutation(
        self,
        request: ProviderCatalogApplyRequest,
        *,
        command_ref: str,
        request_sha256: str,
        applied_at_unix_ms: int | None = None,
    ) -> ProviderCatalogApplyResult:
        """Commit one provider mutation for subsequent admission publication.

        The caller is responsible for the runtime's publication fence. This
        method still rechecks CAS and settings compatibility under the shared
        credential/catalog lock before touching durable state.
        """

        self._validate_command(command_ref=command_ref, request_sha256=request_sha256)
        if provider_catalog_request_sha256(request) != request_sha256:
            raise ProviderManagementError("provider catalog request digest does not match")
        timestamp = self._now(applied_at_unix_ms)
        with self._lock:
            state, payload, repaired = self._load_state_locked(repair=True)
            if repaired:
                self._write_payload_locked(payload)
            existing = self._find_receipt(state, command_ref)
            if existing is not None:
                self._validate_receipt_replay(request, existing, request_sha256)
                return ProviderCatalogApplyResult(
                    disposition=ProviderCatalogMutationDisposition.REPLAYED,
                    snapshot=state.snapshot,
                    receipt=existing,
                )
            self._require_revision(
                request.expected_revision,
                state.snapshot.catalog_revision,
            )

            if isinstance(
                request.mutation,
                (ProviderCatalogSetCredentialMutation, ProviderCatalogClearCredentialMutation),
            ):
                return self._apply_credential_locked(
                    state=state,
                    request=request,
                    command_ref=command_ref,
                    request_sha256=request_sha256,
                    timestamp=timestamp,
                )

            channels = self._mutate_channels_locked(
                state.snapshot.channels,
                request.mutation,
            )
            candidate = _make_snapshot(
                revision=(
                    state.snapshot.catalog_revision + 1
                    if channels != state.snapshot.channels
                    else state.snapshot.catalog_revision
                ),
                channels=channels,
            )
            self._validate_candidate_locked(candidate)
            changed = candidate != state.snapshot
            receipt = _make_receipt(
                command_ref=command_ref,
                request_sha256=request_sha256,
                timestamp=timestamp,
                mutation=request.mutation,
                expected_revision=request.expected_revision,
                snapshot=candidate,
                changed=changed,
                credential_generation=(
                    _channel_by_id(candidate.channels, request.mutation.channel.channel_id)
                    .credential.generation
                    if isinstance(request.mutation, ProviderCatalogPutChannelMutation)
                    and request.mutation.credential_action != "keep"
                    else None
                ),
            )
            next_state = _CatalogState(
                snapshot=candidate,
                receipts=_append_receipt(state.receipts, receipt),
            )
            next_payload = self._payload_for_state(payload, next_state)
            if (
                isinstance(request.mutation, ProviderCatalogPutChannelMutation)
                and request.mutation.credential_action != "keep"
            ):
                # Prevalidate the complete catalog and receipt before the secret
                # owner's first write. A failure afterward is never a rollback.
                try:
                    mutation = request.mutation
                    if mutation.credential_action == "set":
                        assert mutation.credential_value is not None
                        self.credential_store.set_channel_secret(
                            mutation.channel.channel_id,
                            mutation.credential_value.get_secret_value(),
                        )
                    else:
                        self.credential_store.clear_channel_secret(mutation.channel.channel_id)
                    self._write_payload_locked(next_payload)
                except Exception as error:
                    raise ProviderCatalogPartialCommitError(
                        "provider channel save has indeterminate durable state"
                    ) from error
            else:
                self._write_payload_locked(next_payload)
            return ProviderCatalogApplyResult(
                disposition=(
                    ProviderCatalogMutationDisposition.APPLIED
                    if changed
                    else ProviderCatalogMutationDisposition.NO_CHANGE
                ),
                snapshot=candidate,
                receipt=receipt,
            )

    def _apply_credential_locked(
        self,
        *,
        state: _CatalogState,
        request: ProviderCatalogApplyRequest,
        command_ref: str,
        request_sha256: str,
        timestamp: int,
    ) -> ProviderCatalogApplyResult:
        mutation = request.mutation
        assert isinstance(
            mutation,
            (ProviderCatalogSetCredentialMutation, ProviderCatalogClearCredentialMutation),
        )
        channel = _channel_by_id(state.snapshot.channels, mutation.channel_id)
        self._require_mutable_channel(channel)
        if channel.channel.auth_kind != "bearer" or channel.credential is None:
            raise ProviderCatalogCredentialNotSupported("provider channel has no credential binding")
        if channel.credential.generation != mutation.expected_credential_generation:
            raise ProviderCatalogCredentialConflict(
                expected_revision=mutation.expected_credential_generation,
                current_revision=channel.credential.generation,
            )
        try:
            if isinstance(mutation, ProviderCatalogSetCredentialMutation):
                projection = self.credential_store.set_channel_secret(
                    mutation.channel_id,
                    mutation.credential_value.get_secret_value(),
                )
            else:
                projection = self.credential_store.clear_channel_secret(mutation.channel_id)
        except CredentialStoreError as error:
            # CredentialStore commits a secret before it synchronizes its
            # secret-free projection.  Its failure boundary is therefore
            # deliberately reported as indeterminate rather than as a clean
            # rejected mutation.
            raise ProviderCatalogPartialCommitError(
                "provider credential update has indeterminate durable state"
            ) from error

        # CredentialStore has already repaired the source row projection.  A
        # changed credential advances the catalog once; an idempotent write
        # deliberately leaves the catalog revision unchanged but still records
        # the command receipt.
        try:
            updated_state, payload, repaired = self._load_state_locked(repair=True)
            changed = updated_state.snapshot != state.snapshot
            if not repaired and changed:
                raise ProviderManagementError(
                    "provider credential update did not advance the catalog state"
                )
            self._validate_candidate_locked(updated_state.snapshot)
            receipt = _make_receipt(
                command_ref=command_ref,
                request_sha256=request_sha256,
                timestamp=timestamp,
                mutation=mutation,
                expected_revision=request.expected_revision,
                snapshot=updated_state.snapshot,
                changed=changed,
                credential_generation=projection.generation,
            )
            next_state = _CatalogState(
                snapshot=updated_state.snapshot,
                receipts=_append_receipt(updated_state.receipts, receipt),
            )
            self._write_payload_locked(self._payload_for_state(payload, next_state))
        except Exception as error:
            raise ProviderCatalogPartialCommitError(
                "provider credential was committed but its catalog receipt is unavailable"
            ) from error
        return ProviderCatalogApplyResult(
            disposition=(
                ProviderCatalogMutationDisposition.APPLIED
                if changed
                else ProviderCatalogMutationDisposition.NO_CHANGE
            ),
            snapshot=updated_state.snapshot,
            receipt=receipt,
        )

    def _mutate_channels_locked(
        self,
        current: tuple[ProviderChannelProjection, ...],
        mutation: ProviderCatalogMutation,
    ) -> tuple[ProviderChannelProjection, ...]:
        if isinstance(mutation, ProviderCatalogPutChannelMutation):
            incoming = mutation.channel
            existing = next(
                (item for item in current if item.channel.channel_id == incoming.channel_id),
                None,
            )
            if existing is not None:
                self._require_mutable_channel(existing)
                if existing.channel.auth_kind != incoming.auth_kind:
                    raise ProviderCatalogAuthKindImmutable(
                        "provider channel authentication kind cannot change in place"
                    )
                credential = existing.credential
            else:
                if incoming.system_managed:
                    raise ProviderCatalogSystemManaged("system-managed provider channels are immutable")
                credential = (
                    self.credential_store.describe_channel(incoming.channel_id)
                    if incoming.auth_kind == "bearer"
                    else None
                )
            if mutation.credential_action != "keep":
                assert credential is not None
                if credential.generation != mutation.expected_credential_generation:
                    raise ProviderCatalogCredentialConflict(
                        expected_revision=mutation.expected_credential_generation,
                        current_revision=credential.generation,
                    )
                try:
                    credential = self.credential_store.preview_channel_secret(
                        incoming.channel_id,
                        mutation.credential_value.get_secret_value()
                        if mutation.credential_value is not None else None,
                    )
                except CredentialValueInvalid as error:
                    raise ProviderCatalogCredentialInvalid(
                        "provider credential value or state is invalid"
                    ) from error
                except CredentialStoreError as error:
                    raise ProviderCatalogUnavailable("provider credential state is unavailable") from error
            candidate = _project_channel(incoming, credential)
            self._validate_enablement(candidate)
            by_id = {item.channel.channel_id: item for item in current}
            by_id[incoming.channel_id] = candidate
            return tuple(sorted(by_id.values(), key=lambda item: item.channel.channel_id))

        if isinstance(mutation, ProviderCatalogSetEnabledMutation):
            existing = _channel_by_id(current, mutation.channel_id)
            self._require_mutable_channel(existing)
            if mutation.enabled and not existing.routable:
                raise ProviderCatalogUnsupportedChannel(
                    "non-chat provider channels are not routable in V2"
                )
            try:
                updated_channel = existing.channel.model_copy(update={"enabled": mutation.enabled})
            except ConfigError as error:
                if provider_request_error_code(error) == "llm.workbench.providers.models_required":
                    raise ProviderCatalogModelsRequired(
                        "enabled channels must define at least one model"
                    ) from error
                raise ProviderManagementError("provider channel state is invalid") from error
            candidate = _project_channel(updated_channel, existing.credential)
            self._validate_enablement(candidate)
            return tuple(
                candidate if item.channel.channel_id == mutation.channel_id else item
                for item in current
            )

        if isinstance(mutation, ProviderCatalogRemoveChannelMutation):
            existing = _channel_by_id(current, mutation.channel_id)
            self._require_mutable_channel(existing)
            return tuple(
                item for item in current if item.channel.channel_id != mutation.channel_id
            )

        raise ProviderManagementError("provider catalog mutation is unsupported")

    def _validate_enablement(self, channel: ProviderChannelProjection) -> None:
        if not channel.channel.enabled:
            return
        if not channel.channel.models:
            raise ProviderCatalogModelsRequired("enabled channels must define at least one model")
        if not channel.routable:
            raise ProviderCatalogUnsupportedChannel(
                "non-chat provider channels are not routable in V2"
            )
        if channel.channel.auth_kind == "bearer" and (
            channel.credential is None or not channel.credential.credential_present
        ):
            raise ProviderCatalogCredentialRequired(
                "enabled bearer provider channel lacks a credential"
            )

    def _preflight_candidate_locked(
        self,
        current: ProviderCatalogSnapshot,
        mutation: ProviderCatalogMutation,
    ) -> None:
        """Validate the requested shape in memory before durable publication.

        Credential updates need an exact private comparison so an idempotent
        retry does not invent a revision transition.  The submitted value is
        never returned or placed in the catalog payload.
        """

        if isinstance(
            mutation,
            (ProviderCatalogSetCredentialMutation, ProviderCatalogClearCredentialMutation),
        ):
            channel = _channel_by_id(current.channels, mutation.channel_id)
            self._require_mutable_channel(channel)
            credential = channel.credential
            if channel.channel.auth_kind != "bearer" or credential is None:
                raise ProviderCatalogCredentialNotSupported("provider channel has no credential binding")
            if credential.generation != mutation.expected_credential_generation:
                raise ProviderCatalogCredentialConflict(
                    expected_revision=mutation.expected_credential_generation,
                    current_revision=credential.generation,
                )
            if isinstance(mutation, ProviderCatalogSetCredentialMutation):
                try:
                    current_secret = self.credential_store.resolve_for_provider(
                        credential.credential_ref,
                        expected_generation=credential.generation,
                    ).get_secret_value()
                except CredentialNotConfigured:
                    current_secret = None
                except CredentialStoreError:
                    raise ProviderCatalogUnavailable(
                        "provider credential state is unavailable"
                    ) from None
                changed = not (
                    current_secret is not None
                    and hmac.compare_digest(
                        current_secret,
                        mutation.credential_value.get_secret_value(),
                    )
                )
                projected_credential = credential.model_copy(
                    update={
                        "credential_present": True,
                        "masked_tail": (
                            credential.masked_tail
                            if not changed
                            else "****"
                        ),
                        "generation": (
                            credential.generation + 1
                            if changed
                            else credential.generation
                        ),
                    }
                )
            else:
                changed = credential.credential_present
                projected_credential = credential.model_copy(
                    update={
                        "credential_present": False,
                        "masked_tail": None,
                        "generation": (
                            credential.generation + 1
                            if changed
                            else credential.generation
                        ),
                    }
                )
            candidate_channels = tuple(
                _project_channel(item.channel, projected_credential)
                if item.channel.channel_id == mutation.channel_id
                else item
                for item in current.channels
            )
        else:
            candidate_channels = self._mutate_channels_locked(current.channels, mutation)

        candidate = _make_snapshot(
            revision=(
                current.catalog_revision + 1
                if candidate_channels != current.channels
                else current.catalog_revision
            ),
            channels=candidate_channels,
        )
        self._validate_candidate_locked(candidate)

    def _validate_candidate_locked(
        self, snapshot: ProviderCatalogSnapshot, *, _allow_unconfigured: bool | None = None,
    ) -> None:
        allow_unconfigured = self._allow_unconfigured if _allow_unconfigured is None else _allow_unconfigured
        route_catalog = (snapshot.route_catalog()
            if snapshot.has_enabled_chat_routes or not allow_unconfigured else None)
        settings = self._load_existing_settings_locked()
        if settings is not None:
            _validate_settings_references(settings, route_catalog, require_main=not allow_unconfigured)

    def _load_existing_settings_locked(self) -> WorkbenchV2Settings | None:
        store = WorkbenchV2SettingsStore(self.config_dir)
        if not store.settings_path.exists():
            return None
        try:
            return store.load()
        except ControlSettingsError:
            raise ProviderCatalogUnavailable(
                "current V2 settings authority is invalid"
            ) from None

    def _load_state_locked(
        self,
        *,
        repair: bool,
    ) -> tuple[_CatalogState, dict[str, Any], bool]:
        try:
            self.credential_store.initialize()
            payload = read_json_object(self.channels_path)
        except (CredentialStoreError, ConfigError):
            raise ProviderCatalogUnavailable("provider catalog is unavailable") from None
        state, needs_metadata_repair = _state_from_payload(
            payload,
            describe_channel=self.credential_store.describe_channel,
        )
        if needs_metadata_repair and not repair:
            raise ProviderManagementError("provider catalog metadata is stale")
        if needs_metadata_repair:
            payload = self._payload_for_state(payload, state)
        return state, payload, needs_metadata_repair

    def _payload_for_state(
        self,
        prior: Mapping[str, Any],
        state: _CatalogState,
    ) -> dict[str, Any]:
        result = dict(prior)
        result["schema_version"] = "2.0"
        result["channels"] = [item.route_row() for item in state.snapshot.channels]
        result[PROVIDER_CATALOG_REVISION_KEY] = state.snapshot.catalog_revision
        result[PROVIDER_CATALOG_SHA256_KEY] = state.snapshot.catalog_sha256
        result[PROVIDER_CATALOG_RECEIPTS_KEY] = [
            item.model_dump(mode="json") for item in state.receipts
        ]
        return result

    def _write_payload_locked(self, payload: Mapping[str, Any]) -> None:
        try:
            atomic_write_json(self.channels_path, payload)
        except ConfigError:
            raise ProviderCatalogUnavailable(
                "provider catalog could not be saved"
            ) from None

    @staticmethod
    def _require_revision(expected_revision: int, current_revision: int) -> None:
        if expected_revision != current_revision:
            raise ProviderCatalogRevisionConflict(
                expected_revision=expected_revision,
                current_revision=current_revision,
            )

    @staticmethod
    def _require_mutable_channel(channel: ProviderChannelProjection) -> None:
        if channel.channel.system_managed:
            raise ProviderCatalogSystemManaged("system-managed provider channels are immutable")

    @staticmethod
    def _find_receipt(
        state: _CatalogState,
        command_ref: str,
    ) -> ProviderCatalogApplyReceipt | None:
        return next(
            (item for item in state.receipts if item.command_ref == command_ref),
            None,
        )

    def _validate_receipt_replay(
        self,
        request: ProviderCatalogApplyRequest,
        receipt: ProviderCatalogApplyReceipt,
        request_sha256: str,
    ) -> None:
        if receipt.request_sha256 != request_sha256:
            raise ProviderCatalogIdempotencyConflict(
                "provider catalog command identity is bound to another request"
            )
        mutation = request.mutation
        if isinstance(mutation, ProviderCatalogPutChannelMutation):
            if mutation.credential_action == "set":
                mutation = ProviderCatalogSetCredentialMutation(
                    channel_id=mutation.channel.channel_id,
                    expected_credential_generation=mutation.expected_credential_generation,
                    credential_value=mutation.credential_value,
                )
            elif mutation.credential_action == "clear":
                mutation = ProviderCatalogClearCredentialMutation(
                    channel_id=mutation.channel.channel_id,
                    expected_credential_generation=mutation.expected_credential_generation,
                )
        if isinstance(mutation, ProviderCatalogSetCredentialMutation):
            if receipt.credential_generation is None:
                raise ProviderCatalogIdempotencyConflict(
                    "provider credential command identity is inconsistent"
                )
            try:
                current = self.credential_store.describe_channel(mutation.channel_id)
                actual = self.credential_store.resolve_for_provider(
                    current.credential_ref,
                    expected_generation=current.generation,
                ).get_secret_value()
            except (CredentialStoreError, CredentialNotConfigured):
                raise ProviderCatalogIdempotencyConflict(
                    "provider credential command cannot be replayed"
                ) from None
            if (
                current.generation != receipt.credential_generation
                or not hmac.compare_digest(
                    actual,
                    mutation.credential_value.get_secret_value(),
                )
            ):
                raise ProviderCatalogIdempotencyConflict(
                    "provider credential command identity is bound to another request"
                )
        elif isinstance(mutation, ProviderCatalogClearCredentialMutation):
            current = self.credential_store.describe_channel(mutation.channel_id)
            if (
                receipt.credential_generation is None
                or current.generation != receipt.credential_generation
                or current.credential_present
            ):
                raise ProviderCatalogIdempotencyConflict(
                    "provider credential command identity is bound to another request"
                )

    @staticmethod
    def _validate_command(*, command_ref: str, request_sha256: str) -> None:
        if re.fullmatch(_COMMAND_REF_PATTERN, command_ref) is None:
            raise ProviderManagementError("provider catalog command reference is invalid")
        if re.fullmatch(_SHA256_PATTERN, request_sha256) is None:
            raise ProviderManagementError("provider catalog request digest is invalid")

    def _now(self, value: int | None) -> int:
        timestamp = self._clock_ms() if value is None else value
        if type(timestamp) is not int or timestamp < 0:
            raise ProviderManagementError("provider catalog command time is invalid")
        return timestamp


def _state_from_payload(
    payload: Mapping[str, Any],
    *,
    describe_channel: Callable[[str], CredentialProjection],
) -> tuple[_CatalogState, bool]:
    if payload.get("schema_version") != "2.0":
        raise ProviderManagementError("provider catalog is not a V2 secret-free catalog")
    rows = payload.get("channels")
    if not isinstance(rows, list):
        raise ProviderManagementError("provider catalog has no channel rows")
    channels = tuple(
        sorted(
            (
                _projection_from_row(row, describe_channel=describe_channel)
                for row in rows
            ),
            key=lambda item: item.channel.channel_id,
        )
    )
    if len({item.channel.channel_id for item in channels}) != len(channels):
        raise ProviderManagementError("provider catalog has duplicate channel IDs")
    actual_sha256 = _catalog_sha256(channels)
    raw_revision = payload.get(PROVIDER_CATALOG_REVISION_KEY)
    raw_sha256 = payload.get(PROVIDER_CATALOG_SHA256_KEY)
    raw_receipts = payload.get(PROVIDER_CATALOG_RECEIPTS_KEY, [])
    if not isinstance(raw_receipts, list):
        raise ProviderManagementError("provider catalog receipts are invalid")
    try:
        receipts = tuple(
            validate_json_value(ProviderCatalogApplyReceipt, item)
            for item in raw_receipts
        )
    except (ConfigError, TypeError):
        raise ProviderManagementError("provider catalog receipts are invalid") from None
    refs = tuple(item.command_ref for item in receipts)
    if refs != tuple(sorted(set(refs))):
        raise ProviderManagementError("provider catalog receipt ordering is invalid")
    if raw_revision is None and raw_sha256 is None:
        revision = 1
        needs_repair = True
    elif (
        type(raw_revision) is not int
        or raw_revision < 1
        or not isinstance(raw_sha256, str)
        or re.fullmatch(_SHA256_PATTERN, raw_sha256) is None
    ):
        raise ProviderManagementError("provider catalog metadata is invalid")
    elif raw_sha256 != actual_sha256:
        revision = raw_revision + 1
        needs_repair = True
    else:
        revision = raw_revision
        needs_repair = False
    snapshot = _make_snapshot(revision=revision, channels=channels)
    try:
        state = _CatalogState(snapshot=snapshot, receipts=receipts)
    except ValueError:
        raise ProviderManagementError("provider catalog receipt state is invalid") from None
    return state, needs_repair


def _projection_from_row(
    raw: object,
    *,
    describe_channel: Callable[[str], CredentialProjection],
) -> ProviderChannelProjection:
    if not isinstance(raw, Mapping) or "api_key" in raw:
        raise ProviderManagementError("provider catalog row is not secret-free")
    draft_payload = {
        key: value
        for key, value in raw.items()
        if key not in {"credential_ref", "credential_present", "credential_generation"}
    }
    try:
        draft = validate_json_value(ProviderChannelDraft, draft_payload)
    except ConfigError:
        raise ProviderManagementError("provider catalog row is invalid") from None
    present = raw.get("credential_present")
    generation = raw.get("credential_generation")
    if type(present) is not bool or type(generation) is not int or generation < 0:
        raise ProviderManagementError("provider catalog credential projection is invalid")
    if draft.auth_kind == "bearer":
        projection = describe_channel(draft.channel_id)
        if (
            raw.get("credential_ref") != projection.credential_ref
            or present != projection.credential_present
            or generation != projection.generation
        ):
            raise ProviderManagementError("provider catalog credential projection drifted")
    else:
        if raw.get("credential_ref") is not None or present or generation != 0:
            raise ProviderManagementError("credentialless provider channel has credential state")
        projection = None
    return _project_channel(draft, projection)


def _project_channel(
    channel: ProviderChannelDraft,
    credential: CredentialProjection | None,
) -> ProviderChannelProjection:
    return ProviderChannelProjection(
        channel=channel,
        credential=credential,
        routable=channel.channel_role == "chat",
        unavailable_reason=(
            None if channel.channel_role == "chat" else "non-chat-channel-not-supported"
        ),
    )


def _canonical_channel_row(channel: ProviderChannelDraft) -> dict[str, Any]:
    payload = channel.model_dump(mode="json")
    payload["api_key"] = (
        "credential-materialized-by-provider-management"
        if channel.auth_kind == "bearer"
        else ""
    )
    try:
        validated = ChannelConfig.model_validate(payload)
    except ValueError:
        raise ProviderManagementError("provider channel definition is invalid") from None
    row = validated.model_dump(mode="json", exclude={"api_key"})
    models = row.get("models")
    if isinstance(models, list):
        for model in models:
            if isinstance(model, dict):
                for key in ("operations", "capabilities"):
                    values = model.get(key)
                    if isinstance(values, list):
                        model[key] = sorted(values)
    return row


def _catalog_sha256(channels: tuple[ProviderChannelProjection, ...]) -> str:
    return canonical_sha256(
        {
            "schema_version": "2.0",
            "channels": [item.route_row() for item in channels],
        }
    )


def _make_snapshot(
    *,
    revision: int,
    channels: tuple[ProviderChannelProjection, ...],
) -> ProviderCatalogSnapshot:
    ordered = tuple(sorted(channels, key=lambda item: item.channel.channel_id))
    try:
        return ProviderCatalogSnapshot(
            catalog_revision=revision,
            channels=ordered,
            catalog_sha256=_catalog_sha256(ordered),
        )
    except ValueError:
        raise ProviderManagementError("provider catalog snapshot is invalid") from None


def _channel_by_id(
    channels: tuple[ProviderChannelProjection, ...],
    channel_id: str,
) -> ProviderChannelProjection:
    channel = next(
        (item for item in channels if item.channel.channel_id == channel_id),
        None,
    )
    if channel is None:
        raise ProviderCatalogChannelNotFound("provider channel does not exist")
    return channel


def _validate_settings_references(
    settings: WorkbenchV2Settings,
    route_catalog: ManagedProviderRouteCatalog | None,
    *,
    require_main: bool = True,
) -> None:
    models = {
        provider_model_option_ref(channel.channel_id, model.model_id): model
        for channel in (() if route_catalog is None else route_catalog.channels)
        for model in channel.models
    }

    def require(reference: str, *, role: str) -> None:
        model = models.get(reference)
        if model is None:
            raise ProviderCatalogSettingsConflict(
                "provider change would remove a configured V2 model reference"
            )
        required_operation = ROLE_OPERATIONS.get(role)
        if required_operation is None or Operation(required_operation) not in model.operations:
            raise ProviderCatalogSettingsConflict(
                "provider change would invalidate a configured V2 model role"
            )
        if role == "vision" and "vision_input" not in model.capabilities:
            raise ProviderCatalogSettingsConflict(
                "provider change would invalidate a configured V2 vision model"
            )

    if require_main and settings.default_main_model_ref is None:
        raise ProviderCatalogSettingsConflict("current V2 default MainAgent model is missing")
    if settings.default_main_model_ref is not None:
        require(settings.default_main_model_ref, role="chat")
    for role, reference in settings.role_default_model_refs.as_mapping().items():
        if reference is not None:
            require(reference, role=role)
    for reference in settings.allowed_child_model_refs:
        require(reference, role="chat")


def _make_receipt(
    *,
    command_ref: str,
    request_sha256: str,
    timestamp: int,
    mutation: ProviderCatalogMutation,
    expected_revision: int,
    snapshot: ProviderCatalogSnapshot,
    changed: bool,
    credential_generation: int | None,
) -> ProviderCatalogApplyReceipt:
    channel_id = (
        mutation.channel.channel_id
        if isinstance(mutation, ProviderCatalogPutChannelMutation)
        else mutation.channel_id
    )
    payload = {
        "schema_version": PROVIDER_CATALOG_RECEIPT_SCHEMA_VERSION,
        "command_ref": command_ref,
        "request_sha256": request_sha256,
        "applied_at_unix_ms": timestamp,
        "mutation_kind": mutation.mutation_kind,
        "channel_id": channel_id,
        "expected_revision": expected_revision,
        "previous_revision": expected_revision,
        "catalog_revision": snapshot.catalog_revision,
        "catalog_sha256": snapshot.catalog_sha256,
        "credential_generation": credential_generation,
        "changed": changed,
    }
    payload["receipt_sha256"] = canonical_sha256(payload)
    try:
        return validate_json_value(ProviderCatalogApplyReceipt, payload)
    except ConfigError:
        raise ProviderManagementError("provider catalog receipt is invalid") from None


def _append_receipt(
    receipts: tuple[ProviderCatalogApplyReceipt, ...],
    receipt: ProviderCatalogApplyReceipt,
) -> tuple[ProviderCatalogApplyReceipt, ...]:
    """Keep persisted idempotency receipts canonical for arbitrary command IDs."""

    if len(receipts) >= MAX_PROVIDER_CATALOG_RECEIPTS:
        raise ProviderCatalogReceiptCapacityExhausted("provider catalog receipt retention is full")
    return tuple(sorted((*receipts, receipt), key=lambda item: item.command_ref))


__all__ = [
    "MAX_PROVIDER_CATALOG_RECEIPTS",
    "PROVIDER_CATALOG_RECEIPT_SCHEMA_VERSION",
    "PROVIDER_CATALOG_RECEIPTS_KEY",
    "PROVIDER_CATALOG_REVISION_KEY",
    "PROVIDER_CATALOG_SHA256_KEY",
    "PROVIDER_MANAGEMENT_SCHEMA_VERSION",
    "ProviderCatalogApplyReceipt",
    "ProviderCatalogApplyResponse",
    "ProviderCatalogApplyRequest",
    "ProviderCatalogApplyResult",
    "ProviderCatalogAuthority",
    "ProviderCatalogAuthKindImmutable",
    "ProviderCatalogChannelNotFound",
    "ProviderCatalogCredentialInvalid",
    "ProviderCatalogCredentialNotSupported",
    "ProviderCatalogCredentialRequired",
    "ProviderCatalogUnavailable",
    "ProviderCatalogClearCredentialMutation",
    "ProviderCatalogCredentialConflict",
    "ProviderCatalogIdempotencyConflict",
    "ProviderCatalogMutation",
    "ProviderCatalogMutationDisposition",
    "ProviderCatalogModelsRequired",
    "ProviderCatalogPartialCommitError",
    "ProviderCatalogPutChannelMutation",
    "ProviderCatalogRemoveChannelMutation",
    "ProviderCatalogRevisionConflict",
    "ProviderCatalogReceiptCapacityExhausted",
    "ProviderCatalogSetCredentialMutation",
    "ProviderCatalogSetEnabledMutation",
    "ProviderCatalogSettingsConflict",
    "ProviderCatalogSnapshot",
    "ProviderCatalogSnapshotRequest",
    "ProviderCatalogSystemManaged",
    "ProviderCatalogUnsupportedChannel",
    "ProviderCatalogRuntimeProjection",
    "ProviderChannelDraft",
    "ProviderChannelProjection",
    "ProviderManagementError",
    "provider_catalog_request_sha256",
    "provider_model_option_ref",
    "provider_request_error_code",
]
