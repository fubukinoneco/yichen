from __future__ import annotations

import hashlib
import json
import re
import time
import warnings
from collections.abc import Callable, Mapping, Sequence
from enum import StrEnum
from pathlib import Path
from typing import Any, Literal, Self

from pydantic import Field, SecretStr, field_validator, model_validator

from ..contracts import RETIRED_WEB_SEARCH_BACKENDS, WEB_SEARCH_RETIREMENT_NOTICE

from .config import (
    ConfigError,
    StrictConfigModel,
    atomic_write_json,
    path_lock,
    read_json_object,
    validate_json_value,
)


SECRETS_SCHEMA_VERSION: Literal["2.0"] = "2.0"
LEGACY_PLAINTEXT_MIGRATION_REVISION = "legacy-plaintext-credentials.v1"
LEGACY_CATALOG_BOOTSTRAP_REVISION = "legacy-channel-search-seed.v1"
CREDENTIAL_REF_PATTERN = (
    r"^credential\.workbench\.(?:channel|native-search)\.[0-9a-f]{32}$"
)
BAIDU_BAIKE_BACKEND_MARKERS = ("baike", "\u767e\u5ea6\u767e\u79d1")
NO_CREDENTIAL_SEARCH_BACKENDS = {
    "local_no_api",
    "duckduckgo_lightweight",
    "baidu_html",
}


class CredentialStoreError(ConfigError):
    pass


class CredentialValueInvalid(CredentialStoreError):
    pass


class CredentialNotConfigured(CredentialStoreError):
    pass


class CredentialScope(StrEnum):
    CHANNEL = "workbench-channel"
    NATIVE_SEARCH = "workbench-native-search"


class CredentialSource(StrEnum):
    USER = "user"
    LEGACY_MIGRATION = "legacy-migration"


class CredentialMigrationPhase(StrEnum):
    SECRETS_PERSISTED = "secrets-persisted"
    CHANNELS_SCRUBBED = "channels-scrubbed"
    SEARCH_SCRUBBED = "search-scrubbed"
    MIGRATION_COMMITTED = "migration-committed"


class CredentialBootstrapPhase(StrEnum):
    SEED_DECLARED = "seed-declared"
    CHANNELS_COPIED = "channels-copied"
    SEARCH_COPIED = "search-copied"
    SECRETS_PERSISTED = "secrets-persisted"
    CHANNELS_SCRUBBED = "channels-scrubbed"
    SEARCH_SCRUBBED = "search-scrubbed"
    MIGRATION_COMMITTED = "migration-committed"
    BOOTSTRAP_COMMITTED = "bootstrap-committed"


class SecretEntry(StrictConfigModel):
    credential_ref: str = Field(pattern=CREDENTIAL_REF_PATTERN)
    scope: CredentialScope
    generation: int = Field(ge=1, strict=True)
    value: str | None = Field(default=None, min_length=1, max_length=8_192, repr=False)
    source: CredentialSource
    updated_at_unix_ms: int = Field(ge=0, strict=True)

    @field_validator("value")
    @classmethod
    def validate_secret(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if value != value.strip() or any(character.isspace() for character in value):
            raise ValueError("credential values cannot contain whitespace")
        return value

    @model_validator(mode="after")
    def validate_scope_binding(self) -> Self:
        marker = (
            ".channel."
            if self.scope is CredentialScope.CHANNEL
            else ".native-search."
        )
        if marker not in self.credential_ref:
            raise ValueError("credential_ref does not match its Workbench-owned scope")
        return self


class SecretsDocument(StrictConfigModel):
    schema_version: Literal["2.0"] = SECRETS_SCHEMA_VERSION
    revision: int = Field(default=0, ge=0, strict=True)
    entries: tuple[SecretEntry, ...] = Field(default=(), max_length=8_192)
    completed_migrations: tuple[str, ...] = Field(default=(), max_length=128)

    @model_validator(mode="after")
    def validate_document(self) -> Self:
        refs = [entry.credential_ref for entry in self.entries]
        if len(refs) != len(set(refs)):
            raise ValueError("credential_ref must be unique")
        if len(self.completed_migrations) != len(set(self.completed_migrations)):
            raise ValueError("credential migration revisions must be unique")
        return self


class CredentialProjection(StrictConfigModel):
    credential_ref: str = Field(pattern=CREDENTIAL_REF_PATTERN)
    credential_present: bool
    masked_tail: str | None = Field(default=None, max_length=16)
    generation: int = Field(ge=0, strict=True)


class CredentialMigrationResult(StrictConfigModel):
    migration_revision: str
    already_complete: bool
    channels_migrated: int = Field(ge=0, strict=True)
    native_search_migrated: bool
    secrets_revision: int = Field(ge=0, strict=True)


class CredentialBootstrapResult(StrictConfigModel):
    bootstrap_revision: str
    already_complete: bool
    migration_revision: str
    channels_migrated: int = Field(ge=0, strict=True)
    native_search_migrated: bool
    secrets_revision: int = Field(ge=0, strict=True)


class _LegacyCatalogBootstrapDocument(StrictConfigModel):
    schema_version: Literal["1.0"] = "1.0"
    bootstrap_revision: Literal["legacy-channel-search-seed.v1"] = (
        LEGACY_CATALOG_BOOTSTRAP_REVISION
    )
    channels_source_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    search_source_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    completed: bool = False


MigrationPhaseHook = Callable[[CredentialMigrationPhase], None]
BootstrapPhaseHook = Callable[[CredentialBootstrapPhase], None]


def _stable_ref(scope: CredentialScope, binding_id: str) -> str:
    if not isinstance(binding_id, str) or binding_id != binding_id.strip() or not binding_id:
        raise CredentialStoreError("credential binding ID must be non-blank and trimmed")
    if any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in binding_id):
        raise CredentialStoreError("credential binding ID contains control characters")
    digest = hashlib.sha256(binding_id.encode("utf-8")).hexdigest()[:32]
    segment = "channel" if scope is CredentialScope.CHANNEL else "native-search"
    return f"credential.workbench.{segment}.{digest}"


def channel_credential_ref(channel_id: str) -> str:
    return _stable_ref(CredentialScope.CHANNEL, channel_id)


def native_search_credential_ref(backend_id: str) -> str:
    return _stable_ref(CredentialScope.NATIVE_SEARCH, backend_id)


class CredentialStore:
    """Single Workbench writer for current-person local plaintext JSON secrets."""

    def __init__(
        self,
        config_dir: str | Path,
        *,
        clock_ms: Callable[[], int] | None = None,
    ) -> None:
        self.config_dir = Path(config_dir).resolve()
        self.secrets_path = self.config_dir / "secrets.json"
        self.channels_path = self.config_dir / "channels.json"
        self.search_path = self.config_dir / "search.json"
        self.bootstrap_path = self.config_dir / "legacy_catalog_bootstrap.json"
        self._clock_ms = clock_ms or (lambda: int(time.time() * 1_000))
        self._lock = path_lock(self.secrets_path)

    def initialize(self) -> SecretsDocument:
        with self._lock:
            bootstrap = self._load_bootstrap_document()
            if bootstrap is not None and not bootstrap.completed:
                raise CredentialStoreError(
                    "Workbench legacy credential bootstrap is incomplete"
                )
            if not self.secrets_path.exists():
                self._write(SecretsDocument())
            document = self._load()
            self._sync_owned_catalog_projections(document)
            if bootstrap is not None:
                self._verify_completed_bootstrap(document)
            return document

    def bootstrap_legacy_catalogs(
        self,
        *,
        channels_payload: Mapping[str, Any],
        search_payload: Mapping[str, Any],
        phase_hook: BootstrapPhaseHook | None = None,
    ) -> CredentialBootstrapResult:
        """Copy the read-only legacy catalogs, then migrate only their v2 copies.

        The durable seed declaration contains digests, never source plaintext.  A
        restart may finish an exact copied seed or either secrets-first scrub
        projection, but refuses an unexplained partial catalog.  A completed seed
        is one-time: later changes to the legacy source cannot replace v2 control.
        """

        hook = phase_hook or (lambda _phase: None)
        with self._lock:
            bootstrap = self._load_bootstrap_document()
            document = self._load()
            if bootstrap is not None and bootstrap.completed:
                self._verify_completed_bootstrap(document)
                channel_plans = _preflight_channels(
                    read_json_object(self.channels_path)
                )
                search_plan = _preflight_search(
                    read_json_object(self.search_path)
                )
                return _bootstrap_result(
                    already_complete=True,
                    channel_plans=channel_plans,
                    search_plan=search_plan,
                    document=document,
                )

            channels_copy = _canonical_mapping_copy(
                channels_payload,
                error_message="legacy Workbench channel seed is invalid",
            )
            search_copy = _canonical_mapping_copy(
                search_payload,
                error_message="legacy Workbench search seed is invalid",
            )
            channel_plans = _preflight_channels(channels_copy)
            search_plan = _preflight_search(search_copy)
            channels_sha256 = _mapping_sha256(channels_copy)
            search_sha256 = _mapping_sha256(search_copy)

            if bootstrap is not None and (
                bootstrap.channels_source_sha256 != channels_sha256
                or bootstrap.search_source_sha256 != search_sha256
            ):
                raise CredentialStoreError(
                    "Workbench legacy credential bootstrap source changed mid-seed"
                )

            _verify_recoverable_seed_catalogs(
                channels_path=self.channels_path,
                search_path=self.search_path,
                channels_source=channels_copy,
                search_source=search_copy,
                channel_plans=channel_plans,
                search_plan=search_plan,
                document=document,
            )

            if bootstrap is None:
                bootstrap = _LegacyCatalogBootstrapDocument(
                    channels_source_sha256=channels_sha256,
                    search_source_sha256=search_sha256,
                    completed=False,
                )
                self._write_bootstrap_document(bootstrap)
            hook(CredentialBootstrapPhase.SEED_DECLARED)

            if not self.channels_path.exists():
                atomic_write_json(self.channels_path, channels_copy)
            hook(CredentialBootstrapPhase.CHANNELS_COPIED)

            if not self.search_path.exists():
                atomic_write_json(self.search_path, search_copy)
            hook(CredentialBootstrapPhase.SEARCH_COPIED)

            migration = self.migrate_legacy_plaintext(
                phase_hook=lambda phase: hook(CredentialBootstrapPhase(phase.value))
            )
            document = self._load()
            self._verify_completed_bootstrap(document)
            committed = bootstrap.model_copy(update={"completed": True})
            self._write_bootstrap_document(committed)
            hook(CredentialBootstrapPhase.BOOTSTRAP_COMMITTED)
            return CredentialBootstrapResult(
                bootstrap_revision=LEGACY_CATALOG_BOOTSTRAP_REVISION,
                already_complete=False,
                migration_revision=migration.migration_revision,
                channels_migrated=migration.channels_migrated,
                native_search_migrated=migration.native_search_migrated,
                secrets_revision=migration.secrets_revision,
            )

    def set_channel_secret(self, channel_id: str, value: str) -> CredentialProjection:
        return self._set(
            channel_credential_ref(channel_id),
            CredentialScope.CHANNEL,
            value,
        )

    def preview_channel_secret(
        self, channel_id: str, value: str | None,
    ) -> CredentialProjection:
        """Validate and project a coordinated channel save without writing secrets."""
        if value is not None:
            _validate_secret_value(value)
        credential_ref = channel_credential_ref(channel_id)
        with self._lock:
            existing = _entry_by_ref(self._load(), credential_ref)
            if existing is not None and existing.value == value:
                return _projection(credential_ref, existing)
            entry = SecretEntry(
                credential_ref=credential_ref,
                scope=CredentialScope.CHANNEL,
                generation=1 if existing is None else existing.generation + 1,
                value=value,
                source=CredentialSource.USER,
                updated_at_unix_ms=self._clock_ms(),
            )
            return _projection(credential_ref, entry)

    def set_native_search_secret(
        self,
        backend_id: str,
        value: str,
    ) -> CredentialProjection:
        if backend_id in RETIRED_WEB_SEARCH_BACKENDS:
            raise CredentialStoreError("the selected Workbench search backend is retired")
        if backend_id in NO_CREDENTIAL_SEARCH_BACKENDS:
            raise CredentialStoreError(
                "the selected Workbench search backend has no credential binding"
            )
        if _is_baidu_baike_backend(backend_id):
            raise CredentialStoreError(
                "Baidu Baike business credentials are outside Workbench authority"
            )
        return self._set(
            native_search_credential_ref(backend_id),
            CredentialScope.NATIVE_SEARCH,
            value,
        )

    def clear_channel_secret(self, channel_id: str) -> CredentialProjection:
        return self._clear(
            channel_credential_ref(channel_id),
            CredentialScope.CHANNEL,
        )

    def clear_native_search_secret(self, backend_id: str) -> CredentialProjection:
        if backend_id in NO_CREDENTIAL_SEARCH_BACKENDS:
            raise CredentialStoreError(
                "the selected Workbench search backend has no credential binding"
            )
        if _is_baidu_baike_backend(backend_id):
            raise CredentialStoreError(
                "Baidu Baike business credentials are outside Workbench authority"
            )
        return self._clear(
            native_search_credential_ref(backend_id),
            CredentialScope.NATIVE_SEARCH,
        )

    def describe_channel(self, channel_id: str) -> CredentialProjection:
        return self.describe_ref(channel_credential_ref(channel_id))

    def describe_native_search(self, backend_id: str) -> CredentialProjection:
        return self.describe_ref(native_search_credential_ref(backend_id))

    def describe_ref(self, credential_ref: str) -> CredentialProjection:
        _validate_owned_ref(credential_ref)
        with self._lock:
            document = self._load()
            entry = _entry_by_ref(document, credential_ref)
            return _projection(credential_ref, entry)

    def _published_channel_projections(
        self, channels: Mapping[str, Any],
    ) -> Callable[[str], CredentialProjection]:
        """Read one credential document without running initialization or repairs."""
        with self._lock:
            if not self.secrets_path.is_file():
                raise CredentialStoreError("Workbench secrets store is unavailable")
            bootstrap = self._load_bootstrap_document()
            if bootstrap is not None and not bootstrap.completed:
                raise CredentialStoreError("Workbench legacy credential bootstrap is incomplete")
            document = self._load()
            if bootstrap is not None:
                self._verify_completed_bootstrap(document, channels_payload=channels)
            projections = {entry.credential_ref: _projection(entry.credential_ref, entry)
                           for entry in document.entries if entry.scope is CredentialScope.CHANNEL}

        def describe(channel_id: str) -> CredentialProjection:
            reference = channel_credential_ref(channel_id)
            return projections.get(reference) or _projection(reference, None)

        return describe

    def resolve_for_provider(
        self,
        credential_ref: str,
        *,
        expected_generation: int | None = None,
    ) -> SecretStr:
        """Private provider path; ordinary projections never return this value."""

        _validate_owned_ref(credential_ref)
        with self._lock:
            entry = _entry_by_ref(self._load(), credential_ref)
            if entry is None or entry.value is None:
                raise CredentialNotConfigured("Workbench credential is not configured")
            if (
                expected_generation is not None
                and entry.generation != expected_generation
            ):
                raise CredentialNotConfigured("Workbench credential generation is stale")
            return SecretStr(entry.value)

    def migrate_legacy_plaintext(
        self,
        *,
        phase_hook: MigrationPhaseHook | None = None,
    ) -> CredentialMigrationResult:
        hook = phase_hook or (lambda _phase: None)
        with self._lock:
            if self.channels_path.name != "channels.json" or self.search_path.name != "search.json":
                raise CredentialStoreError("legacy migration accepts only Workbench catalogs")
            channels_payload = read_json_object(self.channels_path)
            search_payload = read_json_object(self.search_path)
            channel_plans = _preflight_channels(channels_payload)
            search_plan = _preflight_search(search_payload)

            document = self._load()
            if LEGACY_PLAINTEXT_MIGRATION_REVISION in document.completed_migrations:
                _verify_sanitized_catalogs(
                    channels_payload,
                    search_payload,
                    document,
                )
                return CredentialMigrationResult(
                    migration_revision=LEGACY_PLAINTEXT_MIGRATION_REVISION,
                    already_complete=True,
                    channels_migrated=sum(plan.requires_credential for plan in channel_plans),
                    native_search_migrated=search_plan.requires_credential,
                    secrets_revision=document.revision,
                )

            document = self._persist_legacy_secrets(
                document,
                channel_plans,
                search_plan,
            )
            hook(CredentialMigrationPhase.SECRETS_PERSISTED)

            channels_scrubbed = _scrub_channels(
                channels_payload,
                channel_plans,
                document,
            )
            atomic_write_json(self.channels_path, channels_scrubbed)
            hook(CredentialMigrationPhase.CHANNELS_SCRUBBED)

            search_scrubbed = _scrub_search(search_payload, search_plan, document)
            atomic_write_json(self.search_path, search_scrubbed)
            hook(CredentialMigrationPhase.SEARCH_SCRUBBED)

            _verify_sanitized_catalogs(
                read_json_object(self.channels_path),
                read_json_object(self.search_path),
                document,
            )
            committed = validate_json_value(
                SecretsDocument,
                {
                    **document.model_dump(mode="json"),
                    "revision": document.revision + 1,
                    "completed_migrations": [
                        *document.completed_migrations,
                        LEGACY_PLAINTEXT_MIGRATION_REVISION,
                    ],
                },
            )
            self._write(committed)
            hook(CredentialMigrationPhase.MIGRATION_COMMITTED)
            return CredentialMigrationResult(
                migration_revision=LEGACY_PLAINTEXT_MIGRATION_REVISION,
                already_complete=False,
                channels_migrated=sum(plan.requires_credential for plan in channel_plans),
                native_search_migrated=search_plan.requires_credential,
                secrets_revision=committed.revision,
            )

    def _set(
        self,
        credential_ref: str,
        scope: CredentialScope,
        value: str,
    ) -> CredentialProjection:
        _validate_secret_value(value)
        with self._lock:
            document = self._load()
            existing = _entry_by_ref(document, credential_ref)
            if existing is not None and existing.value == value:
                self._sync_owned_catalog_projections(document)
                return _projection(credential_ref, existing)
            generation = 1 if existing is None else existing.generation + 1
            entry = SecretEntry(
                credential_ref=credential_ref,
                scope=scope,
                generation=generation,
                value=value,
                source=CredentialSource.USER,
                updated_at_unix_ms=self._clock_ms(),
            )
            updated = _replace_entry(document, entry)
            self._write(updated)
            self._sync_owned_catalog_projections(updated)
            return _projection(credential_ref, entry)

    def _clear(
        self,
        credential_ref: str,
        scope: CredentialScope,
    ) -> CredentialProjection:
        with self._lock:
            document = self._load()
            existing = _entry_by_ref(document, credential_ref)
            if existing is not None and existing.value is None:
                self._sync_owned_catalog_projections(document)
                return _projection(credential_ref, existing)
            generation = 1 if existing is None else existing.generation + 1
            entry = SecretEntry(
                credential_ref=credential_ref,
                scope=scope,
                generation=generation,
                value=None,
                source=CredentialSource.USER,
                updated_at_unix_ms=self._clock_ms(),
            )
            updated = _replace_entry(document, entry)
            self._write(updated)
            self._sync_owned_catalog_projections(updated)
            return _projection(credential_ref, entry)

    def _persist_legacy_secrets(
        self,
        document: SecretsDocument,
        channel_plans: Sequence[_LegacyCredentialPlan],
        search_plan: _LegacyCredentialPlan,
    ) -> SecretsDocument:
        entries = list(document.entries)
        changed = False
        for plan in (*channel_plans, search_plan):
            if plan.plaintext is None:
                continue
            existing = next(
                (entry for entry in entries if entry.credential_ref == plan.credential_ref),
                None,
            )
            if existing is not None and existing.source is CredentialSource.USER:
                continue
            if existing is not None and existing.value == plan.plaintext:
                continue
            generation = 1 if existing is None else existing.generation + 1
            migrated = SecretEntry(
                credential_ref=plan.credential_ref,
                scope=plan.scope,
                generation=generation,
                value=plan.plaintext,
                source=CredentialSource.LEGACY_MIGRATION,
                updated_at_unix_ms=self._clock_ms(),
            )
            entries = [
                entry
                for entry in entries
                if entry.credential_ref != plan.credential_ref
            ]
            entries.append(migrated)
            changed = True

        if not changed and self.secrets_path.exists():
            return document
        updated = validate_json_value(
            SecretsDocument,
            {
                **document.model_dump(mode="json"),
                "revision": document.revision + (1 if changed else 0),
                "entries": [entry.model_dump(mode="json") for entry in entries],
            },
        )
        self._write(updated)
        return updated

    def _load(self) -> SecretsDocument:
        if not self.secrets_path.exists():
            return SecretsDocument()
        try:
            return SecretsDocument.model_validate_json(
                self.secrets_path.read_text(encoding="utf-8")
            )
        except (OSError, ValueError) as error:
            del error
            raise CredentialStoreError("Workbench secrets store is invalid") from None

    def _write(self, document: SecretsDocument) -> None:
        atomic_write_json(self.secrets_path, document.model_dump(mode="json"))

    def _load_bootstrap_document(self) -> _LegacyCatalogBootstrapDocument | None:
        if not self.bootstrap_path.exists():
            return None
        try:
            return _LegacyCatalogBootstrapDocument.model_validate_json(
                self.bootstrap_path.read_text(encoding="utf-8")
            )
        except (OSError, ValueError) as error:
            del error
            raise CredentialStoreError(
                "Workbench legacy credential bootstrap state is invalid"
            ) from None

    def _write_bootstrap_document(
        self,
        document: _LegacyCatalogBootstrapDocument,
    ) -> None:
        atomic_write_json(
            self.bootstrap_path,
            document.model_dump(mode="json"),
        )

    def _verify_completed_bootstrap(
        self, document: SecretsDocument, *, channels_payload: Mapping[str, Any] | None = None,
    ) -> None:
        if LEGACY_PLAINTEXT_MIGRATION_REVISION not in document.completed_migrations:
            raise CredentialStoreError(
                "Workbench legacy credential bootstrap is not durably migrated"
            )
        if not self.channels_path.exists() or not self.search_path.exists():
            raise CredentialStoreError(
                "Workbench legacy credential bootstrap catalogs are incomplete"
            )
        _verify_sanitized_catalogs(
            read_json_object(self.channels_path) if channels_payload is None else channels_payload,
            read_json_object(self.search_path),
            document,
        )

    def _sync_owned_catalog_projections(self, document: SecretsDocument) -> None:
        """Repair v2 channel/search projections after a committed secret mutation.

        `secrets.json` is the authority and is always committed first. A crash before
        either catalog write therefore leaves a recoverable stale projection; the
        next initialization or idempotent mutation advances it without rewriting the
        secret generation. A catalog that claims a newer generation fails closed.
        """

        if self.channels_path.exists():
            channels = read_json_object(self.channels_path)
            if channels.get("schema_version") == "2.0":
                synchronized = _synchronize_channel_projections(channels, document)
                if synchronized != channels:
                    atomic_write_json(self.channels_path, synchronized)

        if self.search_path.exists():
            search = read_json_object(self.search_path)
            if search.get("schema_version") == "2.0":
                synchronized = _synchronize_search_projection(search, document)
                if synchronized != search:
                    atomic_write_json(self.search_path, synchronized)


class _LegacyCredentialPlan(StrictConfigModel):
    binding_id: str
    credential_ref: str = Field(pattern=CREDENTIAL_REF_PATTERN)
    scope: CredentialScope
    plaintext: str | None = Field(default=None, repr=False)
    requires_credential: bool


def _canonical_mapping_copy(
    payload: Mapping[str, Any],
    *,
    error_message: str,
) -> dict[str, Any]:
    if not isinstance(payload, Mapping):
        raise CredentialStoreError(error_message)
    try:
        encoded = json.dumps(
            dict(payload),
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        )
        copied = json.loads(encoded)
    except (TypeError, ValueError, UnicodeError):
        raise CredentialStoreError(error_message) from None
    if not isinstance(copied, dict):
        raise CredentialStoreError(error_message)
    return copied


def _mapping_sha256(payload: Mapping[str, Any]) -> str:
    try:
        encoded = json.dumps(
            dict(payload),
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
    except (TypeError, ValueError, UnicodeError):
        raise CredentialStoreError("Workbench credential seed is invalid") from None
    return hashlib.sha256(encoded).hexdigest()


def _bootstrap_result(
    *,
    already_complete: bool,
    channel_plans: Sequence[_LegacyCredentialPlan],
    search_plan: _LegacyCredentialPlan,
    document: SecretsDocument,
) -> CredentialBootstrapResult:
    return CredentialBootstrapResult(
        bootstrap_revision=LEGACY_CATALOG_BOOTSTRAP_REVISION,
        already_complete=already_complete,
        migration_revision=LEGACY_PLAINTEXT_MIGRATION_REVISION,
        channels_migrated=sum(plan.requires_credential for plan in channel_plans),
        native_search_migrated=search_plan.requires_credential,
        secrets_revision=document.revision,
    )


def _preflight_channels(payload: Mapping[str, Any]) -> tuple[_LegacyCredentialPlan, ...]:
    channels = payload.get("channels")
    if not isinstance(channels, list):
        raise CredentialStoreError("Workbench channel catalog has no channels list")
    plans: list[_LegacyCredentialPlan] = []
    seen_ids: set[str] = set()
    for channel in channels:
        if not isinstance(channel, Mapping):
            raise CredentialStoreError("Workbench channel catalog contains an invalid row")
        channel_id = channel.get("channel_id")
        if not isinstance(channel_id, str) or not channel_id:
            raise CredentialStoreError("Workbench channel catalog contains an invalid ID")
        if channel_id in seen_ids:
            raise CredentialStoreError("Workbench channel catalog contains duplicate IDs")
        seen_ids.add(channel_id)
        _reject_unowned_secret_fields(channel, allowed_root_api_key=True)
        plaintext = _legacy_plaintext(channel)
        credential_ref = channel_credential_ref(channel_id)
        existing_ref = channel.get("credential_ref")
        if existing_ref is not None and existing_ref != credential_ref:
            raise CredentialStoreError("Workbench channel credential_ref is not canonical")
        auth_kind = channel.get("auth_kind")
        requires = bool(plaintext) or existing_ref is not None or auth_kind not in {
            None,
            "none",
        }
        plans.append(
            _LegacyCredentialPlan(
                binding_id=channel_id,
                credential_ref=credential_ref,
                scope=CredentialScope.CHANNEL,
                plaintext=plaintext,
                requires_credential=requires,
            )
        )
    return tuple(plans)


def _preflight_search(payload: Mapping[str, Any]) -> _LegacyCredentialPlan:
    _reject_unowned_secret_fields(payload, allowed_root_api_key=True)
    backend = payload.get("backend")
    if not isinstance(backend, str) or not backend:
        raise CredentialStoreError("Workbench native search backend is invalid")
    plaintext = _legacy_plaintext(payload)
    credential_ref = native_search_credential_ref(backend)
    existing_ref = payload.get("credential_ref")
    if existing_ref is not None and existing_ref != credential_ref:
        raise CredentialStoreError("Workbench search credential_ref is not canonical")
    if _is_baidu_baike_backend(backend) and (
        plaintext or existing_ref is not None
    ):
        raise CredentialStoreError(
            "Baidu Baike business credentials are outside Workbench authority"
        )
    if backend in NO_CREDENTIAL_SEARCH_BACKENDS and (
        plaintext is not None or existing_ref is not None
    ):
        raise CredentialStoreError(
            "the selected Workbench search backend has no credential binding"
        )
    requires = backend not in NO_CREDENTIAL_SEARCH_BACKENDS
    return _LegacyCredentialPlan(
        binding_id=backend,
        credential_ref=credential_ref,
        scope=CredentialScope.NATIVE_SEARCH,
        plaintext=plaintext,
        requires_credential=requires,
    )


def _legacy_plaintext(payload: Mapping[str, Any]) -> str | None:
    value = payload.get("api_key")
    if value in {None, ""}:
        return None
    if not isinstance(value, str):
        raise CredentialStoreError("legacy Workbench credential has an invalid type")
    _validate_secret_value(value)
    return value


def _validate_secret_value(value: Any) -> None:
    # Validate before constructing a Pydantic model. ValidationError renders
    # rejected input values, which is not an acceptable diagnostic path for keys.
    if (
        not isinstance(value, str)
        or not 1 <= len(value) <= 8_192
        or value != value.strip()
        or any(character.isspace() for character in value)
    ):
        raise CredentialValueInvalid("Workbench credential value is invalid")


def _reject_unowned_secret_fields(
    value: Mapping[str, Any],
    *,
    allowed_root_api_key: bool,
) -> None:
    forbidden_parts = {
        "authorization",
        "cookie",
        "database",
        "dsn",
        "key",
        "mcp",
        "password",
        "secret",
        "token",
    }
    allowed_names = {
        "auth_kind",
        "credential_generation",
        "credential_present",
        "credential_ref",
    }

    def walk(current: Any, *, depth: int) -> None:
        if isinstance(current, Mapping):
            for key, nested in current.items():
                normalized = re.sub(r"[^a-z0-9]+", "_", str(key).casefold()).strip("_")
                parts = set(normalized.split("_"))
                if normalized in allowed_names:
                    pass
                elif normalized == "api_key" and depth == 0 and allowed_root_api_key:
                    pass
                elif parts & forbidden_parts:
                    raise CredentialStoreError(
                        "catalog contains a secret owned outside Workbench credential authority"
                    )
                walk(nested, depth=depth + 1)
        elif isinstance(current, list):
            for nested in current:
                walk(nested, depth=depth + 1)

    walk(value, depth=0)


def _scrub_channels(
    payload: Mapping[str, Any],
    plans: Sequence[_LegacyCredentialPlan],
    document: SecretsDocument,
) -> dict[str, Any]:
    channels = payload.get("channels")
    assert isinstance(channels, list)
    by_id = {plan.binding_id: plan for plan in plans}
    scrubbed: list[dict[str, Any]] = []
    for raw in channels:
        assert isinstance(raw, Mapping)
        channel = dict(raw)
        channel.pop("api_key", None)
        plan = by_id[str(channel["channel_id"])]
        if plan.requires_credential:
            projection = _projection(
                plan.credential_ref,
                _entry_by_ref(document, plan.credential_ref),
            )
            channel.update(
                {
                    "credential_ref": projection.credential_ref,
                    "credential_present": projection.credential_present,
                    "credential_generation": projection.generation,
                }
            )
        else:
            channel.pop("credential_ref", None)
            channel["credential_present"] = False
            channel["credential_generation"] = 0
        scrubbed.append(channel)
    result = dict(payload)
    result["schema_version"] = "2.0"
    result["channels"] = scrubbed
    return result


def _scrub_search(
    payload: Mapping[str, Any],
    plan: _LegacyCredentialPlan,
    document: SecretsDocument,
) -> dict[str, Any]:
    result = dict(payload)
    result.pop("api_key", None)
    result["schema_version"] = "2.0"
    if plan.requires_credential:
        projection = _projection(
            plan.credential_ref,
            _entry_by_ref(document, plan.credential_ref),
        )
        result.update(
            {
                "credential_ref": projection.credential_ref,
                "credential_present": projection.credential_present,
                "credential_generation": projection.generation,
            }
        )
    else:
        result.pop("credential_ref", None)
        result["credential_present"] = False
        result["credential_generation"] = 0
    if result.get("backend") in RETIRED_WEB_SEARCH_BACKENDS:
        result = _retire_search_projection(result)
    return result


def _verify_recoverable_seed_catalogs(
    *,
    channels_path: Path,
    search_path: Path,
    channels_source: Mapping[str, Any],
    search_source: Mapping[str, Any],
    channel_plans: Sequence[_LegacyCredentialPlan],
    search_plan: _LegacyCredentialPlan,
    document: SecretsDocument,
) -> None:
    source_secrets_are_durable = _seed_secrets_are_durable(
        (*channel_plans, search_plan),
        document,
    )
    expected_channels = _scrub_channels(
        channels_source,
        channel_plans,
        document,
    )
    expected_search = _scrub_search(
        search_source,
        search_plan,
        document,
    )
    for path, source, scrubbed in (
        (channels_path, channels_source, expected_channels),
        (search_path, search_source, expected_search),
    ):
        if not path.exists():
            continue
        existing = read_json_object(path)
        existing_sha256 = _mapping_sha256(existing)
        if existing_sha256 == _mapping_sha256(source):
            continue
        if (
            source_secrets_are_durable
            and existing_sha256 == _mapping_sha256(scrubbed)
        ):
            continue
        raise CredentialStoreError(
            "Workbench legacy credential bootstrap has an unexplained partial seed"
        )


def _seed_secrets_are_durable(
    plans: Sequence[_LegacyCredentialPlan],
    document: SecretsDocument,
) -> bool:
    for plan in plans:
        if plan.plaintext is None:
            continue
        entry = _entry_by_ref(document, plan.credential_ref)
        if entry is None:
            return False
        if entry.source is CredentialSource.USER:
            continue
        if entry.value != plan.plaintext:
            return False
    return True


def _synchronize_channel_projections(
    payload: Mapping[str, Any],
    document: SecretsDocument,
) -> dict[str, Any]:
    _reject_unowned_secret_fields(payload, allowed_root_api_key=False)
    rows = payload.get("channels")
    if not isinstance(rows, list):
        raise CredentialStoreError("Workbench v2 channel catalog has no channels list")

    synchronized: list[dict[str, Any]] = []
    seen_ids: set[str] = set()
    for raw in rows:
        if not isinstance(raw, Mapping):
            raise CredentialStoreError("Workbench v2 channel catalog has an invalid row")
        channel_id = raw.get("channel_id")
        if not isinstance(channel_id, str) or not channel_id:
            raise CredentialStoreError("Workbench v2 channel catalog has an invalid ID")
        if channel_id in seen_ids:
            raise CredentialStoreError("Workbench v2 channel catalog has duplicate IDs")
        seen_ids.add(channel_id)
        credential_ref = channel_credential_ref(channel_id)
        entry = _entry_by_ref(document, credential_ref)
        synchronized.append(
            _synchronize_projection_fields(raw, credential_ref, entry)
        )

    result = dict(payload)
    result["channels"] = synchronized
    return result


def _synchronize_search_projection(
    payload: Mapping[str, Any],
    document: SecretsDocument,
) -> dict[str, Any]:
    _reject_unowned_secret_fields(payload, allowed_root_api_key=False)
    backend = payload.get("backend")
    if not isinstance(backend, str) or not backend:
        raise CredentialStoreError("Workbench v2 native search backend is invalid")
    credential_ref = native_search_credential_ref(backend)
    entry = _entry_by_ref(document, credential_ref)
    if backend in NO_CREDENTIAL_SEARCH_BACKENDS and (
        entry is not None or payload.get("credential_ref") is not None
    ):
        raise CredentialStoreError(
            "the selected Workbench search backend has no credential binding"
        )
    if _is_baidu_baike_backend(backend) and (
        entry is not None or payload.get("credential_ref") is not None
    ):
        raise CredentialStoreError(
            "Baidu Baike business credentials are outside Workbench authority"
        )
    synchronized = _synchronize_projection_fields(payload, credential_ref, entry)
    if backend in RETIRED_WEB_SEARCH_BACKENDS:
        return _retire_search_projection(synchronized)
    return synchronized


def _retire_search_projection(payload: Mapping[str, Any]) -> dict[str, Any]:
    result = dict(payload)
    result["backend"] = "local_no_api"
    result.pop("credential_ref", None)
    result["credential_present"] = False
    result["credential_generation"] = 0
    warnings.warn(WEB_SEARCH_RETIREMENT_NOTICE, RuntimeWarning, stacklevel=2)
    return result


def _synchronize_projection_fields(
    value: Mapping[str, Any],
    canonical_ref: str,
    entry: SecretEntry | None,
) -> dict[str, Any]:
    present = value.get("credential_present")
    generation = value.get("credential_generation")
    if type(present) is not bool or type(generation) is not int or generation < 0:
        raise CredentialStoreError("Workbench v2 credential projection is invalid")

    existing_ref = value.get("credential_ref")
    if existing_ref is not None:
        if _validate_owned_ref(existing_ref) != canonical_ref:
            raise CredentialStoreError("Workbench v2 credential_ref is not canonical")

    durable_generation = 0 if entry is None else entry.generation
    if generation > durable_generation:
        raise CredentialStoreError(
            "credential catalog generation is newer than the durable secret authority"
        )
    if entry is None and (present or generation != 0):
        raise CredentialStoreError(
            "credential catalog presence is not backed by the durable secret authority"
        )

    result = dict(value)
    if entry is not None:
        result.update(
            {
                "credential_ref": canonical_ref,
                "credential_present": entry.value is not None,
                "credential_generation": entry.generation,
            }
        )
    elif existing_ref is not None:
        result.update(
            {
                "credential_present": False,
                "credential_generation": 0,
            }
        )
    else:
        result.pop("credential_ref", None)
        result["credential_present"] = False
        result["credential_generation"] = 0
    return result


def _verify_sanitized_catalogs(
    channels: Mapping[str, Any],
    search: Mapping[str, Any],
    document: SecretsDocument,
) -> None:
    if channels.get("schema_version") != "2.0" or search.get("schema_version") != "2.0":
        raise CredentialStoreError("credential migration catalogs are not v2")
    _reject_unowned_secret_fields(channels, allowed_root_api_key=False)
    _reject_unowned_secret_fields(search, allowed_root_api_key=False)

    rows = channels.get("channels")
    if not isinstance(rows, list):
        raise CredentialStoreError("credential migration channel catalog is invalid")
    for row in rows:
        if not isinstance(row, Mapping):
            raise CredentialStoreError("credential migration channel row is invalid")
        _verify_catalog_credential_projection(row, document)
    _verify_catalog_credential_projection(search, document)


def _verify_catalog_credential_projection(
    value: Mapping[str, Any],
    document: SecretsDocument,
) -> None:
    reference = value.get("credential_ref")
    present = value.get("credential_present")
    generation = value.get("credential_generation")
    if type(present) is not bool or type(generation) is not int or generation < 0:
        raise CredentialStoreError("credential catalog projection is invalid")
    if reference is None:
        if present or generation != 0:
            raise CredentialStoreError("credential catalog projection has no binding")
        return

    reference = _validate_owned_ref(reference)
    entry = _entry_by_ref(document, reference)
    if generation == 0:
        if present:
            raise CredentialStoreError("credential presence has no durable generation")
        return
    if entry is None or entry.generation < generation:
        raise CredentialStoreError(
            "credential catalog was scrubbed before its secret state was durable"
        )
    if present and entry.value is None:
        raise CredentialStoreError("credential catalog presence is not durable")


def _replace_entry(document: SecretsDocument, entry: SecretEntry) -> SecretsDocument:
    entries = [
        candidate
        for candidate in document.entries
        if candidate.credential_ref != entry.credential_ref
    ]
    entries.append(entry)
    entries.sort(key=lambda candidate: candidate.credential_ref)
    return validate_json_value(
        SecretsDocument,
        {
            **document.model_dump(mode="json"),
            "revision": document.revision + 1,
            "entries": [candidate.model_dump(mode="json") for candidate in entries],
        },
    )


def _entry_by_ref(
    document: SecretsDocument,
    credential_ref: str,
) -> SecretEntry | None:
    return next(
        (
            entry
            for entry in document.entries
            if entry.credential_ref == credential_ref
        ),
        None,
    )


def _projection(
    credential_ref: str,
    entry: SecretEntry | None,
) -> CredentialProjection:
    if entry is None:
        return CredentialProjection(
            credential_ref=credential_ref,
            credential_present=False,
            masked_tail=None,
            generation=0,
        )
    tail = None
    if entry.value is not None:
        tail = "****" if len(entry.value) < 4 else f"****{entry.value[-4:]}"
    return CredentialProjection(
        credential_ref=credential_ref,
        credential_present=entry.value is not None,
        masked_tail=tail,
        generation=entry.generation,
    )


def _validate_owned_ref(credential_ref: Any) -> str:
    if not isinstance(credential_ref, str) or re.fullmatch(
        CREDENTIAL_REF_PATTERN,
        credential_ref,
    ) is None:
        raise CredentialStoreError(
            "credential reference is outside Workbench channel/search authority"
        )
    return credential_ref


def _is_baidu_baike_backend(backend_id: str) -> bool:
    if not isinstance(backend_id, str):
        return False
    folded = backend_id.casefold()
    return any(marker in folded for marker in BAIDU_BAIKE_BACKEND_MARKERS)


__all__ = [
    "CredentialValueInvalid",
    "BootstrapPhaseHook",
    "CREDENTIAL_REF_PATTERN",
    "LEGACY_CATALOG_BOOTSTRAP_REVISION",
    "LEGACY_PLAINTEXT_MIGRATION_REVISION",
    "CredentialBootstrapPhase",
    "CredentialBootstrapResult",
    "CredentialMigrationPhase",
    "CredentialMigrationResult",
    "CredentialNotConfigured",
    "CredentialProjection",
    "CredentialScope",
    "CredentialStore",
    "CredentialStoreError",
    "channel_credential_ref",
    "native_search_credential_ref",
]
